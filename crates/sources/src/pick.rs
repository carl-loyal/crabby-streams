use crabby_parse::parse_episode_title;

use crate::model::Wanted;
use crate::torbox::RemoteFile;

const VIDEO_EXTENSIONS: [&str; 11] = [
    "mkv", "mp4", "m4v", "avi", "ts", "m2ts", "mov", "webm", "wmv", "mpg", "mpeg",
];
const EXTRA_WORDS: [&str; 4] = ["sample", "trailer", "featurette", "extras"];

fn base_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn is_video(file: &RemoteFile) -> bool {
    base_name(&file.name)
        .rsplit_once('.')
        .is_some_and(|(_, extension)| {
            VIDEO_EXTENSIONS
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        })
}

fn is_extra(file: &RemoteFile) -> bool {
    let lower = file.name.to_ascii_lowercase();
    EXTRA_WORDS.iter().any(|word| {
        lower
            .split(|letter: char| !letter.is_ascii_alphanumeric())
            .any(|part| part == *word)
    })
}

fn matches_episode(file: &RemoteFile, season: u16, episode: u16, absolute: Option<u16>) -> bool {
    let Some(parsed) = parse_episode_title(base_name(&file.name)) else {
        return false;
    };
    let season_matches = parsed.seasons.contains(&i32::from(season))
        && parsed.episodes.contains(&i32::from(episode));
    let absolute_matches =
        absolute.is_some_and(|absolute| parsed.absolute_episodes.contains(&i32::from(absolute)));
    season_matches || absolute_matches
}

pub fn pick<'a>(
    files: &'a [RemoteFile],
    wanted: Wanted,
    hint: Option<&str>,
) -> Option<&'a RemoteFile> {
    let videos: Vec<&RemoteFile> = files
        .iter()
        .filter(|file| is_video(file) && !is_extra(file))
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
            let single = (videos.len() == 1).then(|| videos[0]);
            videos
                .iter()
                .copied()
                .filter(|file| matches_episode(file, season, episode, absolute))
                .max_by_key(|file| file.size)
                .or(single)
        }
    }
}
