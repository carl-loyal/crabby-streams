use std::time::Duration;

use crate::info::Chapter;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SegmentType {
    Intro,
    Recap,
    Outro,
    Preview,
}

impl SegmentType {
    pub fn name(self) -> &'static str {
        match self {
            Self::Intro => "Intro",
            Self::Recap => "Recap",
            Self::Outro => "Outro",
            Self::Preview => "Preview",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MediaSegment {
    pub kind: SegmentType,
    pub start: Duration,
    pub end: Duration,
}

const NAMES: [(&str, SegmentType); 29] = [
    ("intro", SegmentType::Intro),
    ("introduction", SegmentType::Intro),
    ("opening", SegmentType::Intro),
    ("opening credits", SegmentType::Intro),
    ("opening theme", SegmentType::Intro),
    ("opening song", SegmentType::Intro),
    ("op", SegmentType::Intro),
    ("title sequence", SegmentType::Intro),
    ("vorspann", SegmentType::Intro),
    ("recap", SegmentType::Recap),
    ("previously", SegmentType::Recap),
    ("previously on", SegmentType::Recap),
    ("r\u{fc}ckblick", SegmentType::Recap),
    ("ruckblick", SegmentType::Recap),
    ("outro", SegmentType::Outro),
    ("ending", SegmentType::Outro),
    ("ending credits", SegmentType::Outro),
    ("ending theme", SegmentType::Outro),
    ("ending song", SegmentType::Outro),
    ("end credits", SegmentType::Outro),
    ("closing credits", SegmentType::Outro),
    ("credits", SegmentType::Outro),
    ("ed", SegmentType::Outro),
    ("abspann", SegmentType::Outro),
    ("preview", SegmentType::Preview),
    ("next episode", SegmentType::Preview),
    ("next episode preview", SegmentType::Preview),
    ("next time", SegmentType::Preview),
    ("vorschau", SegmentType::Preview),
];

const SEPARATORS: [char; 6] = ['-', ':', '|', '(', '[', '/'];
const BRACKETS: [(char, char); 2] = [('[', ']'), ('(', ')')];
const RECAP_PREFIX: &str = "previously on ";
const SCENE_WORDS: [&str; 11] = [
    "scene",
    "post",
    "mid",
    "stinger",
    "sting",
    "bonus",
    "epilogue",
    "postscript",
    "omake",
    "aftercredits",
    "postcredits",
];
const EXTRA_WORDS: [&str; 2] = ["extra", "extras"];
const INTRO_STING: &str = "sting";
const AFTER_FILLERS: [&str; 18] = [
    "right",
    "just",
    "then",
    "stay",
    "tuned",
    "what",
    "happens",
    "and",
    "extra",
    "scene",
    "straight",
    "shortly",
    "immediately",
    "soon",
    "moment",
    "moments",
    "minute",
    "minutes",
];
const TEASER: &str = "teaser";
const AFTER: &str = "after";
const CREDIT_WORDS: [&str; 2] = ["credit", "credits"];
const STORY: &str = "story";
const THAT: &str = "that";
const ARTICLE: &str = "the";
const END: &str = "end";
const GERMAN_AFTER_CREDITS: [&str; 3] = ["nach", "dem", "abspann"];
const OPUS_PREFIX: &str = "op.";
const MAX_NUMBER_DIGITS: usize = 2;
const COMBINING_MARKS: std::ops::RangeInclusive<char> = '\u{300}'..='\u{36f}';
const MAX_SHARE_PERCENT: u128 = 50;
const HALF_PERCENT: u128 = 50;
const PERCENT: u128 = 100;

fn words(title: &str) -> String {
    let mut normal = String::with_capacity(title.len());
    for part in title
        .split(|character: char| {
            !character.is_alphanumeric() && !COMBINING_MARKS.contains(&character)
        })
        .filter(|part| !part.is_empty())
    {
        if !normal.is_empty() {
            normal.push(' ');
        }
        normal.extend(
            part.chars()
                .filter(|character| !COMBINING_MARKS.contains(character))
                .flat_map(char::to_lowercase),
        );
    }
    normal
}

fn unnumbered(normal: &str) -> &str {
    let trimmed = normal.trim_end_matches(|character: char| character.is_ascii_digit());
    if normal.len() - trimmed.len() > MAX_NUMBER_DIGITS {
        return normal;
    }
    trimmed.trim_end()
}

fn named(normal: &str) -> Option<SegmentType> {
    let bare = unnumbered(normal);
    NAMES
        .iter()
        .find(|(name, _)| normal == *name || bare == *name)
        .map(|(_, kind)| *kind)
}

fn bracketed(title: &str) -> Option<(&str, &str)> {
    let trimmed = title.trim_start();
    BRACKETS
        .iter()
        .find_map(|(open, close)| trimmed.strip_prefix(*open)?.split_once(*close))
}

fn kind(title: &str) -> Option<SegmentType> {
    if title.trim_start().to_lowercase().starts_with(OPUS_PREFIX) {
        return None;
    }
    let normal = words(title);
    if normal.starts_with(RECAP_PREFIX) {
        return Some(SegmentType::Recap);
    }
    if let Some(kind) = named(&normal) {
        return Some(kind);
    }
    let (head, rest) = bracketed(title).or_else(|| title.split_once(SEPARATORS))?;
    let rest = words(rest);
    if rest.is_empty() {
        return None;
    }
    let kind = named(&words(head))?;
    let rest: Vec<&str> = rest.split(' ').collect();
    let teaser = kind != SegmentType::Preview && rest.contains(&TEASER);
    (!teaser && !scene(&rest, kind)).then_some(kind)
}

fn after_scene(before: &[&str], next: &[&str], kind: SegmentType) -> bool {
    let only_fillers = before.iter().all(|word| AFTER_FILLERS.contains(word));
    match next {
        [] => only_fillers,
        [STORY] => true,
        [THAT] => kind == SegmentType::Outro && only_fillers,
        [first, ..] => {
            CREDIT_WORDS.contains(first)
                || ((*first == ARTICLE || *first == END)
                    && next
                        .get(1)
                        .is_some_and(|second| CREDIT_WORDS.contains(second)))
        }
    }
}

fn scene(words: &[&str], kind: SegmentType) -> bool {
    let after = words
        .iter()
        .enumerate()
        .any(|(at, word)| *word == AFTER && after_scene(&words[..at], &words[at + 1..], kind));
    let intro = kind == SegmentType::Intro;
    let only_extra = matches!(words, [word] if EXTRA_WORDS.contains(word));
    let german = words
        .windows(GERMAN_AFTER_CREDITS.len())
        .any(|window| window == GERMAN_AFTER_CREDITS);
    after
        || only_extra
        || german
        || words
            .iter()
            .any(|word| SCENE_WORDS.contains(word) && !(intro && *word == INTRO_STING))
}

fn share(part: Duration, whole: Duration, percent: u128) -> bool {
    part.as_millis() * PERCENT > whole.as_millis() * percent
}

fn placed(kind: SegmentType, start: Duration, end: Duration, duration: Duration) -> bool {
    match kind {
        SegmentType::Intro | SegmentType::Recap => !share(start, duration, HALF_PERCENT),
        SegmentType::Outro | SegmentType::Preview => share(end, duration, HALF_PERCENT),
    }
}

pub fn chapter_segments(chapters: &[Chapter], duration: Option<Duration>) -> Vec<MediaSegment> {
    let Some(duration) = duration.filter(|duration| !duration.is_zero()) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for (index, chapter) in chapters.iter().enumerate() {
        let Some(kind) = chapter.title.as_deref().and_then(kind) else {
            continue;
        };
        let end = if chapter.end > chapter.start {
            chapter.end
        } else {
            chapters.get(index + 1).map_or(duration, |next| next.start)
        };
        let end = end.min(duration);
        if end <= chapter.start || !placed(kind, chapter.start, end, duration) {
            continue;
        }
        found.push(MediaSegment {
            kind,
            start: chapter.start,
            end,
        });
    }
    tidy(found, duration)
}

pub fn tidy(mut segments: Vec<MediaSegment>, duration: Duration) -> Vec<MediaSegment> {
    segments.sort_by_key(|segment| (segment.start, segment.end));
    let mut kept: Vec<MediaSegment> = Vec::with_capacity(segments.len());
    let mut covered = Duration::ZERO;
    for mut segment in segments {
        segment.end = segment.end.min(duration);
        if segment.end <= segment.start || kept.last().is_some_and(|last| segment.start < last.end)
        {
            continue;
        }
        let total = covered + (segment.end - segment.start);
        if share(total, duration, MAX_SHARE_PERCENT) {
            continue;
        }
        covered = total;
        kept.push(segment);
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: u64 = 60;
    const EPISODE_SECONDS: u64 = 24 * MINUTE;

    fn chapter(start: u64, end: u64, title: &str) -> Chapter {
        Chapter {
            start: Duration::from_secs(start),
            end: Duration::from_secs(end),
            title: Some(title.to_owned()),
        }
    }

    fn segment(kind: SegmentType, start: u64, end: u64) -> MediaSegment {
        MediaSegment {
            kind,
            start: Duration::from_secs(start),
            end: Duration::from_secs(end),
        }
    }

    #[test]
    fn clear_chapter_titles_give_segments() {
        let chapters = [
            chapter(0, 60, "Previously On..."),
            chapter(60, 150, "OP - Some Song"),
            chapter(150, 1300, "Part A"),
            chapter(1300, 1390, "Ending Credits"),
            chapter(1390, EPISODE_SECONDS, "Next Episode Preview"),
        ];
        assert_eq!(
            chapter_segments(&chapters, Some(Duration::from_secs(EPISODE_SECONDS))),
            [
                segment(SegmentType::Recap, 0, 60),
                segment(SegmentType::Intro, 60, 150),
                segment(SegmentType::Outro, 1300, 1390),
                segment(SegmentType::Preview, 1390, EPISODE_SECONDS),
            ]
        );
    }

    #[test]
    fn only_a_whole_name_or_a_name_before_a_separator_is_clear() {
        for title in [
            "Opening Night",
            "Ed's Story",
            "Ed and Lorraine",
            "Op Center",
            "Intro to Pat",
            "Introduction of the Hero",
            "Ending of the War",
            "Credits Scene",
        ] {
            assert_eq!(kind(title), None, "{title}");
        }
        assert_eq!(kind("Credits (Post-credits scene)"), None);
        assert_eq!(kind("(Credits) Post-credits scene"), None);
        assert_eq!(kind("Credits - After Credits"), None);
        assert_eq!(kind("Credits (Teaser)"), None);
        assert_eq!(kind("Next Episode (Teaser)"), Some(SegmentType::Preview));
        assert_eq!(kind("Opening - After Dark"), Some(SegmentType::Intro));
        assert_eq!(kind("OP - Extra Long Version"), Some(SegmentType::Intro));
        assert_eq!(kind("[ED] After the Rain"), Some(SegmentType::Outro));
        assert_eq!(kind("End Credits - After the Credits"), None);
        assert_eq!(kind("Credits (After the credits)"), None);
        assert_eq!(kind("Opening - Scene 1"), None);
        for title in [
            "Credits - Extra",
            "Credits (Extra)",
            "Credits - After",
            "Ending - After Story",
            "Credits - After Credit",
            "Credits - Aftercredits",
            "Credits - Postcredits",
            "Credits - After End Credits",
            "Ending - Sting",
            "ED - Omake",
            "Credits - Right After",
            "Credits - Just After",
            "Credits - Then After",
            "Credits - Stay After",
            "Credits - Stay Tuned After",
            "Credits - What Happens After",
            "Credits - And After",
            "Credits - Extra After",
            "Credits - Soon After",
            "Credits - Moments After",
            "Credits - After That",
            "ED - Right After That",
            "Credits - Moment After",
            "Credits - Minutes After",
            "Intro - Stinger",
            "Abspann - Nach dem Abspann",
        ] {
            assert_eq!(kind(title), None, "{title}");
        }
        assert_eq!(kind("Intro - Bonus Scene"), None);
        for kept in [
            ("Preview - The Day After", SegmentType::Preview),
            ("OP - Happily Ever After", SegmentType::Intro),
            ("Ending - Morning After", SegmentType::Outro),
            ("Intro (Sting)", SegmentType::Intro),
            ("Opening - Sting", SegmentType::Intro),
            ("OP - Sting - Shape of My Heart", SegmentType::Intro),
            ("ED - Ever After", SegmentType::Outro),
            ("ED - Life After That", SegmentType::Outro),
            ("OP - After That", SegmentType::Intro),
            ("Preview - After That", SegmentType::Preview),
        ] {
            assert_eq!(kind(kept.0), Some(kept.1), "{}", kept.0);
        }
        assert_eq!(kind("Preview - Post-Credits Scene"), None);
        assert_eq!(kind("ED - Extra Long Version"), Some(SegmentType::Outro));
        assert_eq!(
            kind("Credits - Thereafter Credits"),
            Some(SegmentType::Outro)
        );
        assert_eq!(kind("Op. 1"), None);
        assert_eq!(kind("Ending 1999"), None);
        assert_eq!(kind("Ending 2"), Some(SegmentType::Outro));
        assert_eq!(kind("Ru\u{308}ckblick"), Some(SegmentType::Recap));
        assert_eq!(kind("R\u{fc}ckblick"), Some(SegmentType::Recap));
        assert_eq!(kind("[OP] Some Song"), Some(SegmentType::Intro));
        assert_eq!(kind("Previously on Lost"), Some(SegmentType::Recap));
        assert_eq!(kind("OP1"), Some(SegmentType::Intro));
        assert_eq!(kind("Opening 2"), Some(SegmentType::Intro));
        assert_eq!(kind("ED: Some Song"), Some(SegmentType::Outro));
        assert_eq!(kind("Vorschau"), Some(SegmentType::Preview));
        assert_eq!(kind("R\u{dc}ckblick"), Some(SegmentType::Recap));
    }

    #[test]
    fn segments_are_placed_sorted_and_cover_at_most_half() {
        let duration = Some(Duration::from_secs(EPISODE_SECONDS));
        let chapters = [
            chapter(1300, 1390, "Credits"),
            chapter(60, 150, "Opening"),
            chapter(100, 200, "Intro"),
            chapter(1000, 1100, "Recap"),
            chapter(10, 30, "Ending"),
        ];
        assert_eq!(
            chapter_segments(&chapters, duration),
            [
                segment(SegmentType::Intro, 60, 150),
                segment(SegmentType::Outro, 1300, 1390),
            ]
        );
        let halves = [
            chapter(0, 500, "Intro"),
            chapter(500, 1000, "Recap"),
            chapter(1000, 1200, "Preview"),
        ];
        assert_eq!(
            chapter_segments(&halves, duration),
            [
                segment(SegmentType::Intro, 0, 500),
                segment(SegmentType::Preview, 1000, 1200),
            ]
        );
    }

    #[test]
    fn tidy_drops_empty_segments_and_clips_the_end() {
        let duration = Duration::from_secs(EPISODE_SECONDS);
        let stored = vec![
            segment(SegmentType::Intro, 200, 100),
            segment(SegmentType::Outro, 1300, 1500),
        ];
        assert_eq!(
            tidy(stored, duration),
            [segment(SegmentType::Outro, 1300, EPISODE_SECONDS)]
        );
    }

    #[test]
    fn unclear_titles_and_long_chapters_are_not_segments() {
        let chapters = [
            chapter(0, 30, "Chapter 1"),
            chapter(30, 60, "Opera House"),
            chapter(60, 90, "Edge"),
            chapter(90, 1300, "Opening"),
            chapter(1300, 0, "Credits"),
        ];
        assert_eq!(
            chapter_segments(&chapters, Some(Duration::from_secs(EPISODE_SECONDS))),
            [segment(SegmentType::Outro, 1300, EPISODE_SECONDS)]
        );
        assert_eq!(kind("ED"), Some(SegmentType::Outro));
        assert_eq!(kind("Opening Theme"), Some(SegmentType::Intro));
        assert_eq!(kind("Introducing Pat"), None);
        assert!(chapter_segments(&[chapter(10, 0, "Intro")], None).is_empty());
    }
}
