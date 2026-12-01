use crabby_parse::parse_episode_title;

use crate::model::Wanted;
use crate::torbox::RemoteFile;

const VIDEO_EXTENSIONS: [&str; 11] = [
    "mkv", "mp4", "m4v", "avi", "ts", "m2ts", "mov", "webm", "wmv", "mpg", "mpeg",
];
const EXTRA_WORDS: [&str; 3] = ["sample", "trailer", "featurette"];
const EXTRA_DIRECTORIES: [&str; 9] = [
    "sample",
    "samples",
    "extras",
    "featurettes",
    "trailers",
    "behind the scenes",
    "deleted scenes",
    "interviews",
    "shorts",
];

pub(crate) fn base_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

pub fn is_video(file: &RemoteFile) -> bool {
    base_name(&file.name)
        .rsplit_once('.')
        .is_some_and(|(_, extension)| {
            VIDEO_EXTENSIONS
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        })
}

pub(crate) fn is_extra(file: &RemoteFile) -> bool {
    let mut parts = file.name.rsplit(['/', '\\']);
    let name = parts.next().unwrap_or_default();
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let last_word = stem
        .rsplit(|letter: char| !letter.is_alphanumeric())
        .find(|word| !word.is_empty())
        .unwrap_or_default();
    EXTRA_WORDS
        .iter()
        .any(|word| last_word.eq_ignore_ascii_case(word))
        || parts.any(|directory| {
            EXTRA_DIRECTORIES
                .iter()
                .any(|known| directory.trim().eq_ignore_ascii_case(known))
        })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fit {
    Matches,
    Unknown,
    Contradicts,
}

fn fit(file: &RemoteFile, season: u16, episode: u16, absolute: Option<u16>) -> Fit {
    let Some(parsed) = parse_episode_title(base_name(&file.name)) else {
        return Fit::Unknown;
    };
    let season_matches = parsed.seasons.contains(&i32::from(season))
        && parsed.episodes.contains(&i32::from(episode));
    let absolute_matches =
        absolute.is_some_and(|absolute| parsed.absolute_episodes.contains(&i32::from(absolute)));
    if season_matches || absolute_matches {
        return Fit::Matches;
    }
    let numbered = !parsed.episodes.is_empty() || !parsed.absolute_episodes.is_empty();
    let other_season = !parsed.seasons.is_empty() && !parsed.seasons.contains(&i32::from(season));
    if numbered || other_season {
        Fit::Contradicts
    } else {
        Fit::Unknown
    }
}

pub fn pick<'a>(
    files: &'a [RemoteFile],
    wanted: Wanted,
    hint: Option<&str>,
) -> Option<&'a RemoteFile> {
    pick_with(files, wanted, hint, is_video)
}

pub fn pick_with<'a>(
    files: &'a [RemoteFile],
    wanted: Wanted,
    hint: Option<&str>,
    video: impl Fn(&RemoteFile) -> bool,
) -> Option<&'a RemoteFile> {
    let videos: Vec<&RemoteFile> = files
        .iter()
        .filter(|file| video(file) && !is_extra(file))
        .collect();
    if let Some(hint) = hint.map(base_name)
        && let Some(file) = videos
            .iter()
            .find(|file| base_name(&file.name).eq_ignore_ascii_case(hint))
    {
        return Some(file);
    }
    match wanted {
        Wanted::Movie => videos.into_iter().max_by_key(|file| file.size),
        Wanted::Episode {
            season,
            episode,
            absolute,
        } => {
            let single = match videos.as_slice() {
                [only] if fit(only, season, episode, absolute) != Fit::Contradicts => Some(*only),
                _ => None,
            };
            videos
                .iter()
                .copied()
                .filter(|file| fit(file, season, episode, absolute) == Fit::Matches)
                .max_by_key(|file| file.size)
                .or(single)
        }
    }
}
