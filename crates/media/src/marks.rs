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

const NAMES: [(&str, SegmentType); 22] = [
    ("intro", SegmentType::Intro),
    ("introduction", SegmentType::Intro),
    ("opening", SegmentType::Intro),
    ("opening credits", SegmentType::Intro),
    ("opening theme", SegmentType::Intro),
    ("opening song", SegmentType::Intro),
    ("op", SegmentType::Intro),
    ("title sequence", SegmentType::Intro),
    ("recap", SegmentType::Recap),
    ("previously", SegmentType::Recap),
    ("previously on", SegmentType::Recap),
    ("outro", SegmentType::Outro),
    ("ending", SegmentType::Outro),
    ("ending credits", SegmentType::Outro),
    ("ending theme", SegmentType::Outro),
    ("ending song", SegmentType::Outro),
    ("end credits", SegmentType::Outro),
    ("closing credits", SegmentType::Outro),
    ("credits", SegmentType::Outro),
    ("ed", SegmentType::Outro),
    ("preview", SegmentType::Preview),
    ("next episode", SegmentType::Preview),
];

const MAX_SHARE_PERCENT: u128 = 50;
const PERCENT: u128 = 100;

fn words(title: &str) -> String {
    let mut normal = String::with_capacity(title.len());
    for part in title
        .split(|character: char| !character.is_alphanumeric())
        .filter(|part| !part.is_empty())
    {
        if !normal.is_empty() {
            normal.push(' ');
        }
        normal.push_str(&part.to_lowercase());
    }
    normal
}

fn kind(title: &str) -> Option<SegmentType> {
    let normal = words(title);
    NAMES
        .iter()
        .filter(|(name, _)| {
            normal == *name
                || normal
                    .strip_prefix(name)
                    .is_some_and(|rest| rest.starts_with(' '))
        })
        .max_by_key(|(name, _)| name.len())
        .map(|(_, kind)| *kind)
}

pub fn chapter_segments(chapters: &[Chapter], duration: Option<Duration>) -> Vec<MediaSegment> {
    let mut found = Vec::new();
    for (index, chapter) in chapters.iter().enumerate() {
        let Some(kind) = chapter.title.as_deref().and_then(kind) else {
            continue;
        };
        let end = if chapter.end > chapter.start {
            chapter.end
        } else if let Some(next) = chapters.get(index + 1) {
            next.start
        } else if let Some(duration) = duration {
            duration
        } else {
            continue;
        };
        let end = duration.map_or(end, |duration| end.min(duration));
        if end <= chapter.start {
            continue;
        }
        let length = end - chapter.start;
        if duration.is_some_and(|duration| {
            length.as_millis() * PERCENT > duration.as_millis() * MAX_SHARE_PERCENT
        }) {
            continue;
        }
        found.push(MediaSegment {
            kind,
            start: chapter.start,
            end,
        });
    }
    found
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
