use crabby_parse::{
    Detection, Flavor, QualityModel, Source, parse_episode_title, parse_movie_title, parse_quality,
    parse_release_group,
};

use crate::matches::{Match, Matches};
use crate::video::{Kind, Video};

const SPACED_CHARACTERS: &str = "-:().";
const REMOVED_CHARACTER: char = '\'';
const KEPT_IN_TOKENS: char = '+';
const SHORTEST_RESOLUTION_DIGITS: usize = 3;
const LONGEST_RESOLUTION_DIGITS: usize = 4;
const YEAR_DIGITS: usize = 4;
const FIRST_YEAR: u32 = 1900;
const LAST_YEAR: u32 = 2099;
const BRACKET_OPEN: char = '[';
const BRACKET_CLOSE: char = ']';
const RELEASE_LINE: char = '\n';
const WORD_JOINER: char = '_';
const EQUIVALENT_RELEASE_GROUPS: [&[&str]; 4] = [
    &["FRAMESTOR", "W4NK3R", "BHDSTUDIO"],
    &["LOL", "DIMENSION"],
    &["ASAP", "IMMERSE", "FLEET"],
    &["AVS", "SVA"],
];
const SOURCE_MARKERS: [&str; 14] = [
    "bluray", "blu", "bdrip", "brrip", "bdremux", "remux", "web", "webrip", "webdl", "hdtv",
    "dvdrip", "dvd", "hdrip", "uhd",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceGroup {
    Tv,
    DiskHd,
    DiskSd,
    Web,
    Camera,
    Telesync,
    Telecine,
    Workprint,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VideoCodec {
    H264,
    H265,
    Av1,
    Vp9,
    Xvid,
    Divx,
    Mpeg2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AudioCodec {
    DolbyDigital,
    DolbyDigitalPlus,
    TrueHd,
    Atmos,
    Dts,
    DtsHd,
    DtsX,
    Aac,
    Flac,
    Opus,
    Mp3,
    Pcm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StreamingService {
    Amazon,
    Netflix,
    Disney,
    HboMax,
    Hbo,
    AppleTv,
    Hulu,
    Peacock,
    Paramount,
    Itunes,
    Crunchyroll,
    Funimation,
    Hidive,
    Stan,
    Showtime,
    Crave,
    Iplayer,
    Adn,
    Vrv,
    Max,
    NowTv,
    Roku,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Edition {
    DirectorsCut,
    Extended,
    Unrated,
    Uncut,
    Theatrical,
    Remastered,
    Criterion,
    Imax,
    Special,
    Collector,
    Ultimate,
    Limited,
    Alternative,
    Fan,
}

const VIDEO_CODECS: [(&[&str], VideoCodec); 14] = [
    (&["x264"], VideoCodec::H264),
    (&["h264"], VideoCodec::H264),
    (&["avc"], VideoCodec::H264),
    (&["h", "264"], VideoCodec::H264),
    (&["x265"], VideoCodec::H265),
    (&["h265"], VideoCodec::H265),
    (&["hevc"], VideoCodec::H265),
    (&["h", "265"], VideoCodec::H265),
    (&["av1"], VideoCodec::Av1),
    (&["vp9"], VideoCodec::Vp9),
    (&["xvid"], VideoCodec::Xvid),
    (&["divx"], VideoCodec::Divx),
    (&["mpeg2"], VideoCodec::Mpeg2),
    (&["mpeg", "2"], VideoCodec::Mpeg2),
];

const AUDIO_CODECS: [(&[&str], AudioCodec); 18] = [
    (&["dts", "hd"], AudioCodec::DtsHd),
    (&["dtshd"], AudioCodec::DtsHd),
    (&["dts", "x"], AudioCodec::DtsX),
    (&["e", "ac", "3"], AudioCodec::DolbyDigitalPlus),
    (&["eac3"], AudioCodec::DolbyDigitalPlus),
    (&["ddp"], AudioCodec::DolbyDigitalPlus),
    (&["dd+"], AudioCodec::DolbyDigitalPlus),
    (&["ac3"], AudioCodec::DolbyDigital),
    (&["dd"], AudioCodec::DolbyDigital),
    (&["truehd"], AudioCodec::TrueHd),
    (&["atmos"], AudioCodec::Atmos),
    (&["dts"], AudioCodec::Dts),
    (&["aac"], AudioCodec::Aac),
    (&["flac"], AudioCodec::Flac),
    (&["opus"], AudioCodec::Opus),
    (&["mp3"], AudioCodec::Mp3),
    (&["lpcm"], AudioCodec::Pcm),
    (&["pcm"], AudioCodec::Pcm),
];

const STREAMING_SERVICES: [(&str, bool, StreamingService); 25] = [
    ("AMZN", false, StreamingService::Amazon),
    ("NF", true, StreamingService::Netflix),
    ("NFLX", false, StreamingService::Netflix),
    ("DSNP", false, StreamingService::Disney),
    ("DSNY", false, StreamingService::Disney),
    ("HMAX", false, StreamingService::HboMax),
    ("HBO", true, StreamingService::Hbo),
    ("ATVP", false, StreamingService::AppleTv),
    ("HULU", true, StreamingService::Hulu),
    ("PCOK", false, StreamingService::Peacock),
    ("PMTP", false, StreamingService::Paramount),
    ("iT", true, StreamingService::Itunes),
    ("CR", true, StreamingService::Crunchyroll),
    ("FUNI", false, StreamingService::Funimation),
    ("HIDI", false, StreamingService::Hidive),
    ("HIDIVE", false, StreamingService::Hidive),
    ("STAN", true, StreamingService::Stan),
    ("SHO", true, StreamingService::Showtime),
    ("CRAV", false, StreamingService::Crave),
    ("iP", true, StreamingService::Iplayer),
    ("ADN", true, StreamingService::Adn),
    ("VRV", true, StreamingService::Vrv),
    ("MAX", true, StreamingService::Max),
    ("ROKU", true, StreamingService::Roku),
    ("NOW", true, StreamingService::NowTv),
];

const EDITIONS: [(&[&str], Edition); 19] = [
    (&["directors", "cut"], Edition::DirectorsCut),
    (&["director", "s", "cut"], Edition::DirectorsCut),
    (&["extended"], Edition::Extended),
    (&["unrated"], Edition::Unrated),
    (&["uncut"], Edition::Uncut),
    (&["theatrical"], Edition::Theatrical),
    (&["remastered"], Edition::Remastered),
    (&["criterion"], Edition::Criterion),
    (&["imax"], Edition::Imax),
    (&["special", "edition"], Edition::Special),
    (&["collectors"], Edition::Collector),
    (&["collector"], Edition::Collector),
    (&["ultimate"], Edition::Ultimate),
    (&["limited"], Edition::Limited),
    (&["alternative", "cut"], Edition::Alternative),
    (&["alternate", "cut"], Edition::Alternative),
    (&["fan", "edit"], Edition::Fan),
    (&["fanedit"], Edition::Fan),
    (&["dircut"], Edition::DirectorsCut),
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Release {
    pub titles: Vec<String>,
    pub year: Option<u32>,
    pub seasons: Vec<u32>,
    pub episodes: Vec<u32>,
    pub episode_title: Option<String>,
    pub release_group: Option<String>,
    pub source: Option<SourceGroup>,
    pub resolution: Option<u32>,
    pub video_codec: Option<VideoCodec>,
    pub audio_codec: Option<AudioCodec>,
    pub streaming_service: Option<StreamingService>,
    pub edition: Option<Edition>,
}

fn source_group(source: Source) -> Option<SourceGroup> {
    match source {
        Source::Television => Some(SourceGroup::Tv),
        Source::WebDl | Source::WebRip => Some(SourceGroup::Web),
        Source::Bluray => Some(SourceGroup::DiskHd),
        Source::Dvd => Some(SourceGroup::DiskSd),
        Source::Cam => Some(SourceGroup::Camera),
        Source::Telesync => Some(SourceGroup::Telesync),
        Source::Telecine => Some(SourceGroup::Telecine),
        Source::Workprint => Some(SourceGroup::Workprint),
        Source::Unknown => None,
    }
}

fn quality(release: &mut Release, model: &QualityModel) {
    if model.source_from == Detection::Name {
        release.source = source_group(model.definition.source);
    }
    if model.resolution_from == Detection::Name && model.definition.resolution > 0 {
        release.resolution = Some(model.definition.resolution);
    }
}

fn positive(values: &[i32]) -> Vec<u32> {
    values
        .iter()
        .filter_map(|value| u32::try_from(*value).ok())
        .collect()
}

fn from_movie(name: &str) -> Option<Release> {
    let parsed = parse_movie_title(name, false)?;
    let mut release = Release {
        titles: parsed.titles.clone(),
        year: (parsed.year > 0).then_some(parsed.year),
        release_group: parsed.release_group.clone(),
        ..Release::default()
    };
    quality(&mut release, &parsed.quality);
    Some(release)
}

fn from_episode(name: &str) -> Option<Release> {
    let parsed = parse_episode_title(name)?;
    let title = if parsed.title_info.title_without_year.is_empty() {
        parsed.series_title.clone()
    } else {
        parsed.title_info.title_without_year.clone()
    };
    let mut episodes = positive(&parsed.episodes);
    let mut seasons = positive(&parsed.seasons);
    if episodes.is_empty() {
        episodes = positive(&parsed.absolute_episodes);
        if !episodes.is_empty() {
            seasons.clear();
        }
    }
    let mut release = Release {
        titles: if title.is_empty() {
            Vec::new()
        } else {
            vec![title]
        },
        year: u32::try_from(parsed.title_info.year)
            .ok()
            .filter(|year| *year > 0),
        seasons,
        episodes,
        release_group: parsed.release_group.clone(),
        ..Release::default()
    };
    quality(&mut release, &parsed.quality);
    Some(release)
}

fn tokens(name: &str) -> Vec<&str> {
    name.split(|letter: char| !letter.is_alphanumeric() && letter != KEPT_IN_TOKENS)
        .filter(|token| !token.is_empty())
        .collect()
}

fn digits_between(token: &str, shortest: usize, longest: usize) -> bool {
    (shortest..=longest).contains(&token.len()) && token.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_year(token: &str) -> bool {
    digits_between(token, YEAR_DIGITS, YEAR_DIGITS)
        && token
            .parse::<u32>()
            .is_ok_and(|year| (FIRST_YEAR..=LAST_YEAR).contains(&year))
}

fn is_episode_marker(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    let numbered = |rest: &str, separator: char| {
        rest.split_once(separator).is_some_and(|(season, episode)| {
            !season.is_empty()
                && !episode.is_empty()
                && season.bytes().all(|byte| byte.is_ascii_digit())
                && episode
                    .split(separator)
                    .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        })
    };
    lower
        .strip_prefix('s')
        .is_some_and(|rest| numbered(rest, 'e'))
        || numbered(&lower, 'x')
}

fn is_resolution(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    lower.strip_suffix(['p', 'i']).is_some_and(|digits| {
        digits_between(
            digits,
            SHORTEST_RESOLUTION_DIGITS,
            LONGEST_RESOLUTION_DIGITS,
        )
    })
}

const TITLE_SEPARATORS: [char; 3] = ['.', '_', ' '];

fn is_marker(token: &str) -> bool {
    is_year(token)
        || is_episode_marker(token)
        || is_resolution(token)
        || SOURCE_MARKERS
            .iter()
            .any(|marker| token.eq_ignore_ascii_case(marker))
}

fn release_start(tokens: &[&str]) -> Option<usize> {
    tokens
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, token)| is_marker(token))
        .map(|(index, _)| index)
}

fn title_end(all: &[&str], title: &[&str]) -> Option<usize> {
    if title.is_empty() {
        return None;
    }
    all.windows(title.len())
        .position(|window| {
            window
                .iter()
                .zip(title)
                .all(|(token, word)| token.eq_ignore_ascii_case(word))
        })
        .map(|position| position + title.len())
}

fn fallback_title(name: &str) -> String {
    let words: Vec<&str> = name
        .split(TITLE_SEPARATORS)
        .filter(|word| !word.is_empty())
        .collect();
    let end = words
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, word)| tokens(word).first().is_some_and(|token| is_marker(token)))
        .map_or(words.len(), |(index, _)| index);
    words[..end].join(" ")
}

fn trailing_digits_removed(token: &str) -> &str {
    token.trim_end_matches(|letter: char| letter.is_ascii_digit())
}

fn starts_with_pattern(tokens: &[&str], pattern: &[&str], loose_first: bool) -> bool {
    tokens.len() >= pattern.len()
        && tokens
            .iter()
            .zip(pattern)
            .enumerate()
            .all(|(index, (token, wanted))| {
                token.eq_ignore_ascii_case(wanted)
                    || (loose_first
                        && index == 0
                        && pattern.len() == 1
                        && trailing_digits_removed(token).eq_ignore_ascii_case(wanted))
            })
}

fn first_of<T: Copy>(tokens: &[&str], table: &[(&[&str], T)], loose_first: bool) -> Option<T> {
    (0..tokens.len()).find_map(|start| {
        table
            .iter()
            .find(|(pattern, _)| starts_with_pattern(&tokens[start..], pattern, loose_first))
            .map(|(_, value)| *value)
    })
}

fn streaming_service(tokens: &[&str]) -> Option<StreamingService> {
    tokens.iter().find_map(|token| {
        STREAMING_SERVICES
            .iter()
            .find(|(code, exact, _)| {
                if *exact {
                    token == code
                } else {
                    token.eq_ignore_ascii_case(code)
                }
            })
            .map(|(_, _, service)| *service)
    })
}

impl Release {
    pub fn guess(name: &str, kind: Kind) -> Self {
        let flavor = match kind {
            Kind::Movie => Flavor::Movie,
            Kind::Episode => Flavor::Series,
        };
        let parsed = match kind {
            Kind::Movie => from_movie(name),
            Kind::Episode => from_episode(name).or_else(|| from_movie(name)),
        };
        let all = tokens(name);
        let start = release_start(&all).unwrap_or_else(|| {
            parsed
                .as_ref()
                .and_then(|parsed| parsed.titles.first())
                .map_or(all.len(), |title| {
                    let words = tokens(title);
                    title_end(&all, &words).unwrap_or_else(|| words.len().min(all.len()))
                })
        });
        let mut release = parsed.unwrap_or_else(|| {
            let mut fallback = Release {
                titles: Some(fallback_title(name))
                    .filter(|title| !title.is_empty())
                    .into_iter()
                    .collect(),
                ..Release::default()
            };
            quality(&mut fallback, &parse_quality(flavor, name));
            fallback
        });
        if release.release_group.is_none() {
            release.release_group = parse_release_group(flavor, name);
        }
        let tail = &all[start..];
        release.video_codec = first_of(tail, &VIDEO_CODECS, false);
        release.audio_codec = first_of(tail, &AUDIO_CODECS, true);
        release.streaming_service = streaming_service(tail);
        release.edition = first_of(tail, &EDITIONS, false);
        release
    }
}

pub fn sanitize(text: &str) -> String {
    let spaced: String = text
        .chars()
        .filter(|letter| *letter != REMOVED_CHARACTER)
        .map(|letter| {
            if SPACED_CHARACTERS.contains(letter) {
                ' '
            } else {
                letter
            }
        })
        .collect();
    spaced
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub fn sanitize_release_group(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find(BRACKET_OPEN) {
        kept.push_str(&rest[..open]);
        let after = &rest[open + BRACKET_OPEN.len_utf8()..];
        match after.find(BRACKET_CLOSE) {
            Some(close)
                if close > 0
                    && after[..close].chars().all(|letter| {
                        letter.is_alphanumeric() || matches!(letter, '_' | '|' | '.')
                    }) =>
            {
                rest = &after[close + BRACKET_CLOSE.len_utf8()..];
            }
            _ => {
                kept.push(BRACKET_OPEN);
                rest = after;
            }
        }
    }
    kept.push_str(rest);
    kept.trim().to_uppercase()
}

fn equivalent_release_groups(group: &str) -> Vec<String> {
    EQUIVALENT_RELEASE_GROUPS
        .iter()
        .find(|groups| groups.contains(&group))
        .map_or_else(
            || vec![group.to_owned()],
            |groups| groups.iter().map(|known| (*known).to_owned()).collect(),
        )
}

fn same<T: PartialEq>(video: Option<T>, guess: Option<T>) -> bool {
    matches!((video, guess), (Some(video), Some(guess)) if video == guess)
}

fn optional<T: PartialEq>(video: Option<T>, guess: Option<T>) -> bool {
    match (video, guess) {
        (Some(video), Some(guess)) => video == guess,
        (None, None) => true,
        _ => false,
    }
}

pub fn guess_matches(video: &Video, guess: &Release, partial: bool) -> Matches {
    let mut matches = Matches::EMPTY;
    let wanted = &video.release;
    match video.kind {
        Kind::Episode => {
            let names: Vec<String> = std::iter::once(&video.series)
                .chain(&video.alternative_titles)
                .map(|name| sanitize(name))
                .collect();
            if !video.series.is_empty()
                && guess
                    .titles
                    .iter()
                    .any(|title| names.contains(&sanitize(title)))
            {
                matches.insert(Match::Series);
            }
            if !video.title.is_empty()
                && guess
                    .episode_title
                    .as_deref()
                    .is_some_and(|title| sanitize(title) == sanitize(&video.title))
            {
                matches.insert(Match::Title);
            }
            if let Some(season) = video.season.filter(|season| *season > 0)
                && guess.seasons == [season]
            {
                matches.insert(Match::Season);
            }
            if let Some(episode) = video.episode.filter(|episode| *episode > 0)
                && guess.episodes.iter().min() == Some(&episode)
            {
                matches.insert(Match::Episode);
            }
            if video.year.is_some() && guess.year == video.year {
                matches.insert(Match::Year);
            }
            if !partial && video.original_series && guess.year.is_none() {
                matches.insert(Match::Year);
            }
        }
        Kind::Movie => {
            if video.year.is_some() && guess.year == video.year {
                matches.insert(Match::Year);
            }
            let names: Vec<String> = std::iter::once(&video.title)
                .chain(&video.alternative_titles)
                .map(|name| sanitize(name))
                .collect();
            if !video.title.is_empty()
                && guess
                    .titles
                    .iter()
                    .any(|title| names.contains(&sanitize(title)))
            {
                matches.insert(Match::Title);
            }
        }
    }
    if let (Some(group), Some(own)) = (&guess.release_group, &wanted.release_group) {
        let equivalents = equivalent_release_groups(&sanitize_release_group(own));
        if equivalents.contains(&sanitize_release_group(group)) {
            matches.insert(Match::ReleaseGroup);
        }
    }
    if guess.source.is_some() {
        if same(wanted.source, guess.source) {
            matches.insert(Match::Source);
        }
        if !matches.contains(Match::Source) {
            matches.remove(Match::ReleaseGroup);
        }
    }
    let equal = [
        (
            Match::VideoCodec,
            same(wanted.video_codec, guess.video_codec),
        ),
        (
            Match::AudioCodec,
            same(wanted.audio_codec, guess.audio_codec),
        ),
        (Match::Edition, optional(wanted.edition, guess.edition)),
        (
            Match::StreamingService,
            optional(wanted.streaming_service, guess.streaming_service),
        ),
        (Match::Resolution, same(wanted.resolution, guess.resolution)),
    ];
    for (found, matched) in equal {
        if matched {
            matches.insert(found);
        }
    }
    matches
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Guessed {
    line: String,
    release: Release,
}

impl Guessed {
    pub const fn release(&self) -> &Release {
        &self.release
    }
}

pub fn guessed_names(names: &[String], kind: Kind) -> Vec<Guessed> {
    names
        .iter()
        .map(|name| Guessed {
            line: String::new(),
            release: Release::guess(name, kind),
        })
        .collect()
}

pub fn guessed_lines(releases: &[String], kind: Kind) -> Vec<Guessed> {
    releases
        .iter()
        .flat_map(|release| release.split(RELEASE_LINE))
        .map(|line| {
            let line = sanitize_release_group(line.trim());
            let release = Release::guess(&line, kind);
            Guessed { line, release }
        })
        .collect()
}

pub fn guessed_matches(video: &Video, guessed: &[Guessed], partial: bool) -> Matches {
    guessed
        .iter()
        .map(|guessed| guess_matches(video, &guessed.release, partial))
        .fold(Matches::EMPTY, Matches::union)
}

pub fn release_matches(video: &Video, names: &[String], partial: bool) -> Matches {
    guessed_matches(video, &guessed_names(names, video.kind), partial)
}

fn is_word(letter: Option<char>) -> bool {
    letter.is_some_and(|letter| letter.is_alphanumeric() || letter == WORD_JOINER)
}

fn is_boundary(text: &str, at: usize) -> bool {
    is_word(text[..at].chars().next_back()) != is_word(text[at..].chars().next())
}

fn has_word(text: &str, word: &str) -> bool {
    !word.is_empty()
        && text.char_indices().any(|(start, _)| {
            text[start..].starts_with(word)
                && is_boundary(text, start)
                && is_boundary(text, start + word.len())
        })
}

pub fn group_inside(video: &Video, releases: &[String]) -> bool {
    let Some(own) = video
        .release
        .release_group
        .as_deref()
        .map(sanitize_release_group)
        .filter(|own| !own.is_empty())
    else {
        return false;
    };
    let groups = equivalent_release_groups(&own);
    releases.iter().any(|release| {
        let sanitized = sanitize_release_group(release);
        groups
            .iter()
            .any(|group| sanitized.contains(group.as_str()))
    })
}

pub fn updated_guessed_matches(video: &Video, guessed: &[Guessed]) -> Matches {
    let own = video
        .release
        .release_group
        .as_deref()
        .map(sanitize_release_group)
        .unwrap_or_default();
    let mut matches = guessed_matches(video, guessed, false);
    if !matches.contains(Match::ReleaseGroup)
        && guessed.iter().any(|guessed| has_word(&guessed.line, &own))
    {
        matches.insert(Match::ReleaseGroup);
    }
    matches
}

#[cfg(test)]
mod tests {
    use super::*;

    fn updated_matches(video: &Video, releases: &[String]) -> Matches {
        updated_guessed_matches(video, &guessed_lines(releases, video.kind))
    }

    #[test]
    fn a_release_group_inside_a_release_name_is_found() {
        let video = episode_video("Sintel.Stories.S01E01.1080p.WEB-DL.x264-GROUP");
        assert!(group_inside(&video, &["720p.HDTV-GROUPIE".to_owned()]));
        assert!(!group_inside(&video, &["720p.HDTV-OTHER".to_owned()]));
        assert!(!group_inside(&video, &[]));
        let ungrouped = episode_video("Sintel.Stories.S01E01.1080p");
        assert!(!group_inside(&ungrouped, &["GROUP".to_owned()]));
    }

    #[test]
    fn update_matches_finds_the_release_group_as_a_whole_word() {
        let video = episode_video("Sintel.Stories.S01E01.1080p.WEB-DL.x264-GROUP");
        let joined = ["Sintel.Stories.S01E01.720p.HDTV.x264-GROUP, \
            Sintel.Stories.S01E01.1080p.BluRay.x264-OTHER"
            .to_owned()];
        assert!(updated_matches(&video, &joined).contains(Match::ReleaseGroup));
        assert!(!release_matches(&video, &joined, false).contains(Match::ReleaseGroup));
        let inside = ["Sintel.Stories.S01E01.720p.HDTV.x264-GROUPIE".to_owned()];
        assert!(!updated_matches(&video, &inside).contains(Match::ReleaseGroup));
        let lines = ["Sintel.Stories.S01E01.720p.HDTV.x264-OTHER\n\
            [eztv] Sintel.Stories.S01E01.1080p.WEB-DL.x264-GROUP"
            .to_owned()];
        let found = updated_matches(&video, &lines);
        assert!(found.contains(Match::ReleaseGroup));
        assert!(found.contains(Match::Resolution));
        assert!(has_word("A-GROUP", "GROUP"));
        assert!(has_word("GROUP", "GROUP"));
        assert!(!has_word("A_GROUP", "GROUP"));
        assert!(!has_word("GROUP", ""));
        assert!(has_word("XA-A-A", "A-A"));
    }

    fn episode_video(name: &str) -> Video {
        Video {
            kind: Kind::Episode,
            series: "Sintel Stories".to_owned(),
            title: "Arrival".to_owned(),
            season: Some(1),
            episode: Some(1),
            year: Some(2015),
            release: Release::guess(name, Kind::Episode),
            original_series: true,
            ..Video::default()
        }
    }

    fn movie_video(name: &str) -> Video {
        Video {
            kind: Kind::Movie,
            title: "Big Buck Bunny".to_owned(),
            year: Some(2008),
            release: Release::guess(name, Kind::Movie),
            ..Video::default()
        }
    }

    #[test]
    fn sanitize_follows_subliminal() {
        assert_eq!(
            sanitize("Agent's Tears (of) S.T.E.E.L. - Pilot"),
            "agents tears of s t e e l pilot"
        );
        assert_eq!(sanitize("  Mr.   Bunny "), "mr bunny");
    }

    #[test]
    fn sanitize_release_group_removes_bracketed_parts() {
        assert_eq!(sanitize_release_group("ntb[rarbg]"), "NTB");
        assert_eq!(sanitize_release_group(" Flux "), "FLUX");
        assert_eq!(sanitize_release_group("a[b c]"), "A[B C]");
    }

    #[test]
    fn an_episode_release_name_gives_the_guessit_fields() {
        let release = Release::guess(
            "Sintel.Stories.S01E01.Arrival.1080p.AMZN.WEB-DL.DDP5.1.H.264-NTb",
            Kind::Episode,
        );
        assert_eq!(release.titles, ["Sintel Stories"]);
        assert_eq!(release.seasons, [1]);
        assert_eq!(release.episodes, [1]);
        assert_eq!(release.release_group.as_deref(), Some("NTb"));
        assert_eq!(release.source, Some(SourceGroup::Web));
        assert_eq!(release.resolution, Some(1080));
        assert_eq!(release.video_codec, Some(VideoCodec::H264));
        assert_eq!(release.audio_codec, Some(AudioCodec::DolbyDigitalPlus));
        assert_eq!(release.streaming_service, Some(StreamingService::Amazon));
        assert_eq!(release.edition, None);
    }

    #[test]
    fn a_movie_release_name_gives_the_guessit_fields() {
        let release = Release::guess(
            "Big.Buck.Bunny.2008.Directors.Cut.2160p.UHD.BluRay.x265.TrueHD.Atmos.7.1-GROUP",
            Kind::Movie,
        );
        assert_eq!(
            release.titles.first().map(String::as_str),
            Some("Big Buck Bunny")
        );
        assert_eq!(release.year, Some(2008));
        assert_eq!(release.source, Some(SourceGroup::DiskHd));
        assert_eq!(release.resolution, Some(2160));
        assert_eq!(release.video_codec, Some(VideoCodec::H265));
        assert_eq!(release.audio_codec, Some(AudioCodec::TrueHd));
        assert_eq!(release.edition, Some(Edition::DirectorsCut));
    }

    #[test]
    fn title_words_are_not_release_tokens() {
        let release = Release::guess("Max.and.Stan.2019.1080p.WEB.h264-GROUP", Kind::Movie);
        assert_eq!(release.streaming_service, None);
        assert_eq!(release.video_codec, Some(VideoCodec::H264));
    }

    #[test]
    fn a_movie_name_without_a_year_keeps_its_title_and_quality() {
        let release = Release::guess("Big.Buck.Bunny.1080p.BluRay.x264-GROUP", Kind::Movie);
        assert_eq!(release.titles, ["Big Buck Bunny"]);
        assert_eq!(release.year, None);
        assert_eq!(release.source, Some(SourceGroup::DiskHd));
        assert_eq!(release.resolution, Some(1080));
        assert_eq!(release.release_group.as_deref(), Some("GROUP"));
        let video = movie_video("Big.Buck.Bunny.2008.1080p.BluRay.x264-GROUP");
        let matches = guess_matches(&video, &release, false);
        assert!(matches.contains(Match::Title));
        assert!(matches.contains(Match::Source));
        assert!(matches.contains(Match::ReleaseGroup));
    }

    #[test]
    fn a_yearless_title_keeps_its_apostrophe_for_sanitizing() {
        let release = Release::guess("Sintel's.Dragon.1080p.BluRay.x264-GROUP", Kind::Movie);
        let title = release.titles.first().expect("a title");
        assert_eq!(sanitize(title), "sintels dragon");
    }

    #[test]
    fn a_name_without_markers_still_reads_its_tags_after_the_title() {
        let release = Release::guess("[Group] Sintel Stories - 05 [x264 AAC]", Kind::Episode);
        assert_eq!(release.video_codec, Some(VideoCodec::H264));
        assert_eq!(release.audio_codec, Some(AudioCodec::Aac));
    }

    #[test]
    fn a_leading_group_does_not_move_the_tags_into_the_title() {
        let release = Release::guess("[Sub Group] Sintel Extended - 05", Kind::Episode);
        assert_eq!(release.edition, None);
    }

    #[test]
    fn a_name_without_release_words_has_no_tags() {
        let release = Release::guess("The Ultimate Gift", Kind::Movie);
        assert_eq!(release.edition, None);
        assert_eq!(release.titles, ["The Ultimate Gift"]);
    }

    #[test]
    fn a_camera_source_removes_the_release_group() {
        let video = movie_video("Big.Buck.Bunny.2008.1080p.BluRay.x264-GROUP");
        let camera = Release::guess("Big.Buck.Bunny.2008.CAM.x264-GROUP", Kind::Movie);
        assert_eq!(camera.source, Some(SourceGroup::Camera));
        let matches = guess_matches(&video, &camera, false);
        assert!(!matches.contains(Match::ReleaseGroup));
        assert!(!matches.contains(Match::Source));
    }

    #[test]
    fn a_resolution_alone_is_no_source() {
        let release = Release::guess("Big.Buck.Bunny.2008.1080p.x264-GROUP", Kind::Movie);
        assert_eq!(release.source, None);
        assert_eq!(release.resolution, Some(1080));
    }

    #[test]
    fn the_same_episode_release_matches_like_bazarr() {
        let name = "Sintel.Stories.S01E01.1080p.AMZN.WEB-DL.DDP5.1.H.264-NTb";
        let video = episode_video(name);
        let matches = guess_matches(&video, &Release::guess(name, Kind::Episode), false);
        assert_eq!(
            matches,
            Matches::of(&[
                Match::Series,
                Match::Season,
                Match::Episode,
                Match::Year,
                Match::ReleaseGroup,
                Match::Source,
                Match::VideoCodec,
                Match::AudioCodec,
                Match::StreamingService,
                Match::Edition,
                Match::Resolution,
            ])
        );
    }

    #[test]
    fn a_release_group_without_the_same_source_does_not_match() {
        let video = episode_video("Sintel.Stories.S01E01.1080p.WEB-DL.H.264-NTb");
        let guess = Release::guess("Sintel.Stories.S01E01.720p.HDTV.x264-NTb", Kind::Episode);
        let matches = guess_matches(&video, &guess, false);
        assert!(!matches.contains(Match::ReleaseGroup));
        assert!(!matches.contains(Match::Source));
        let unknown = Release::guess("Sintel.Stories.S01E01.1080p.x264-NTb", Kind::Episode);
        assert!(guess_matches(&video, &unknown, false).contains(Match::ReleaseGroup));
    }

    #[test]
    fn equivalent_release_groups_match() {
        let video = episode_video("Sintel.Stories.S01E01.720p.HDTV.x264-LOL");
        let guess = Release::guess(
            "Sintel.Stories.S01E01.720p.HDTV.x264-DIMENSION",
            Kind::Episode,
        );
        assert!(guess_matches(&video, &guess, false).contains(Match::ReleaseGroup));
    }

    #[test]
    fn a_multi_episode_release_matches_its_lowest_episode() {
        let video = episode_video("Sintel.Stories.S01E01.1080p.WEB-DL.H.264-NTb");
        let guess = Release::guess(
            "Sintel.Stories.S01E01E02.1080p.WEB-DL.H.264-NTb",
            Kind::Episode,
        );
        assert!(guess_matches(&video, &guess, false).contains(Match::Episode));
    }

    #[test]
    fn a_partial_guess_does_not_count_a_missing_year() {
        let video = episode_video("Sintel.Stories.S01E01.1080p.WEB-DL.H.264-NTb");
        let guess = Release::guess("Sintel.Stories.S01E01", Kind::Episode);
        assert!(guess_matches(&video, &guess, false).contains(Match::Year));
        assert!(!guess_matches(&video, &guess, true).contains(Match::Year));
    }

    #[test]
    fn a_movie_without_edition_matches_an_absent_edition() {
        let video = movie_video("Big.Buck.Bunny.2008.1080p.BluRay.x264-GROUP");
        let plain = Release::guess("Big.Buck.Bunny.2008.720p.BluRay.x264-OTHER", Kind::Movie);
        let matches = guess_matches(&video, &plain, false);
        assert!(matches.contains(Match::Edition));
        assert!(matches.contains(Match::Title));
        assert!(matches.contains(Match::Year));
        assert!(matches.contains(Match::Source));
        assert!(!matches.contains(Match::Resolution));
        let extended = Release::guess(
            "Big.Buck.Bunny.2008.Extended.1080p.BluRay.x264-GROUP",
            Kind::Movie,
        );
        assert!(!guess_matches(&video, &extended, false).contains(Match::Edition));
    }

    #[test]
    fn release_matches_join_the_matches_of_each_name() {
        let video = movie_video("Big.Buck.Bunny.2008.1080p.BluRay.x264-GROUP");
        let names = [
            "Big.Buck.Bunny.2008.720p.WEB.h264-OTHER".to_owned(),
            "Big.Buck.Bunny.2008.1080p.BluRay.x264-GROUP".to_owned(),
        ];
        let matches = release_matches(&video, &names, false);
        assert!(matches.contains(Match::ReleaseGroup));
        assert!(matches.contains(Match::Resolution));
    }
}
