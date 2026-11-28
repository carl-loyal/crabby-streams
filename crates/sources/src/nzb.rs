use crabby_usenet::{NzbFile, Segment};

use crate::Error;
use crate::xml::{self, Tags};

const MAX_FILES: usize = 10_000;
const MAX_SEGMENTS: usize = 2_000_000;

pub fn parse_nzb(text: &str) -> Result<Vec<NzbFile>, Error> {
    let mut tags = Tags::new(text);
    let mut files = Vec::new();
    let mut total = 0;
    while let Some(tag) = tags.next() {
        if !tag.name.eq_ignore_ascii_case("file") {
            continue;
        }
        let subject = xml::attribute(tag.body, "subject")
            .map(|subject| subject.into_owned())
            .unwrap_or_default();
        let Some(block) = tags.inner(tag) else {
            continue;
        };
        let mut segments = Vec::new();
        for segment in Tags::new(block) {
            if !segment.name.eq_ignore_ascii_case("segment") {
                continue;
            }
            let number =
                xml::attribute(segment.body, "number").and_then(|value| value.trim().parse().ok());
            let bytes = xml::attribute(segment.body, "bytes")
                .and_then(|value| value.trim().parse().ok())
                .unwrap_or(0);
            let (Some(number), Some(id)) = (number, xml::value(block, segment)) else {
                continue;
            };
            segments.push(Segment {
                number,
                bytes,
                id: id.trim_start_matches('<').trim_end_matches('>').to_owned(),
            });
        }
        total += segments.len();
        if files.len() >= MAX_FILES || total > MAX_SEGMENTS {
            return Err(Error::Malformed("the NZB is too large"));
        }
        if !segments.is_empty() {
            files.push(NzbFile { subject, segments }.ordered());
        }
    }
    if files.is_empty() {
        return Err(Error::Malformed("the NZB has no files"));
    }
    Ok(files)
}
