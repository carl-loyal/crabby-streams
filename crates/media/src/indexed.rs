use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use bytes::Bytes;
use ffmpeg::util::mathematics::Rescale;
use ffmpeg::{Packet, Rational};
use ffmpeg_next as ffmpeg;

use crate::subtitle::{Script, TextReader};
use crate::{Demuxer, Error};

const EBML: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114D_9B74;
const SEEK: u32 = 0x4DBB;
const SEEK_ID: u32 = 0x53AB;
const SEEK_POSITION: u32 = 0x53AC;
const INFO: u32 = 0x1549_A966;
const TIMESTAMP_SCALE: u32 = 0x2A_D7B1;
const TRACKS: u32 = 0x1654_AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const TRACK_NUMBER: u32 = 0xD7;
const TRACK_TYPE: u32 = 0x83;
const SUBTITLE_TRACK_TYPE: u64 = 0x11;
const CONTENT_ENCODINGS: u32 = 0x6D80;
const CUES: u32 = 0x1C53_BB6B;
const CUE_POINT: u32 = 0xBB;
const CUE_TIME: u32 = 0xB3;
const CUE_TRACK_POSITIONS: u32 = 0xB7;
const CUE_TRACK: u32 = 0xF7;
const CUE_CLUSTER_POSITION: u32 = 0xF1;
const CUE_RELATIVE_POSITION: u32 = 0xF0;
const CUE_DURATION: u32 = 0xB2;
const CLUSTER: u32 = 0x1F43_B675;
const SIMPLE_BLOCK: u32 = 0xA3;
const BLOCK_GROUP: u32 = 0xA0;
const BLOCK: u32 = 0xA1;
const BLOCK_DURATION: u32 = 0x9B;
const TRACK_UID: u32 = 0x73C5;
const TAGS: u32 = 0x1254_C367;
pub(crate) const TAG: u32 = 0x7373;
pub(crate) const TARGETS: u32 = 0x63C0;
pub(crate) const TAG_TRACK_UID: u32 = 0x63C5;
pub(crate) const SIMPLE_TAG: u32 = 0x67C8;
pub(crate) const TAG_NAME: u32 = 0x45A3;
pub(crate) const TAG_STRING: u32 = 0x4487;
pub(crate) const FRAMES_TAG: &[u8] = b"NUMBER_OF_FRAMES";

const MATROSKA_FORMAT: &str = "matroska";
const HEAD_BYTES: u64 = 256 * 1024;
const ELEMENT_HEADER_BYTES: u64 = 12;
const CLUSTER_ID_BYTES: u64 = 4;
const SHORTEST_SIZE_BYTES: u64 = 1;
const SHORTEST_CLUSTER_HEADER: u64 = CLUSTER_ID_BYTES + SHORTEST_SIZE_BYTES;
const LONGEST_CLUSTER_HEADER: u64 = ELEMENT_HEADER_BYTES;
const MAX_INDEX_BYTES: u64 = 64 * 1024 * 1024;
const BLOCK_GUESS_BYTES: u64 = 4 * 1024;
const GROUP_GAP_BYTES: u64 = 64 * 1024;
const MAX_RANGE_BYTES: u64 = 1024 * 1024;
const MAX_PLANNED_BYTES: u64 = 32 * 1024 * 1024;
const VINT_BITS_PER_BYTE: usize = 7;
const MAX_ID_BYTES: usize = 4;
const MAX_SIZE_BYTES: usize = 8;
const MAX_UINT_BYTES: usize = 8;
const DEFAULT_TIMESTAMP_SCALE: u64 = 1_000_000;
const NANOSECONDS: i32 = 1_000_000_000;
const BLOCK_HEADER_BYTES: usize = 3;
const LACING_FLAGS: u8 = 0x06;

pub type Fetch<'a> = dyn FnMut(&[Range<u64>]) -> Result<Vec<Bytes>, Error> + 'a;

pub enum Indexed {
    Read(Script),
    Unusable(&'static str),
}

struct Element {
    id: u32,
    body: Range<usize>,
}

fn vint(data: &[u8], at: usize, max: usize, keep_marker: bool) -> Option<(u64, usize, bool)> {
    let first = *data.get(at)?;
    let length = usize::try_from(first.leading_zeros()).ok()? + 1;
    if length > max {
        return None;
    }
    let bytes = data.get(at..at + length)?;
    let marker = 1u64 << (VINT_BITS_PER_BYTE * length);
    let mut value = 0u64;
    for byte in bytes {
        value = (value << 8) | u64::from(*byte);
    }
    let payload = value & (marker - 1);
    let unknown = payload == marker - 1;
    let value = if keep_marker { value } else { payload };
    Some((value, length, unknown))
}

fn header(data: &[u8], at: usize) -> Option<(u32, usize, Option<u64>)> {
    let (id, id_length, _) = vint(data, at, MAX_ID_BYTES, true)?;
    let (size, size_length, unknown) = vint(data, at + id_length, MAX_SIZE_BYTES, false)?;
    let id = u32::try_from(id).ok()?;
    Some((id, id_length + size_length, (!unknown).then_some(size)))
}

fn children(data: &[u8]) -> impl Iterator<Item = Element> + '_ {
    let mut at = 0;
    std::iter::from_fn(move || {
        let (id, length, size) = header(data, at)?;
        let start = at + length;
        let end = start.checked_add(usize::try_from(size?).ok()?)?;
        if end > data.len() {
            return None;
        }
        at = end;
        Some(Element {
            id,
            body: start..end,
        })
    })
}

fn uint(data: &[u8]) -> Option<u64> {
    if data.len() > MAX_UINT_BYTES {
        return None;
    }
    Some(
        data.iter()
            .fold(0u64, |value, byte| (value << 8) | u64::from(*byte)),
    )
}

fn child_uint(data: &[u8], id: u32) -> Option<u64> {
    children(data)
        .find(|element| element.id == id)
        .and_then(|element| uint(&data[element.body]))
}

#[derive(Default)]
struct Layout {
    segment: u64,
    positions: BTreeMap<u32, u64>,
    info: Option<Bytes>,
    tracks: Option<Bytes>,
    tags: Option<Bytes>,
}

fn layout(head: &Bytes) -> Option<Layout> {
    let (id, length, size) = header(head, 0)?;
    if id != EBML {
        return None;
    }
    let segment_at = length + usize::try_from(size?).ok()?;
    let (id, length, _) = header(head, segment_at)?;
    if id != SEGMENT {
        return None;
    }
    let segment = segment_at + length;
    let mut found = Layout {
        segment: u64::try_from(segment).ok()?,
        ..Layout::default()
    };
    let mut at = segment;
    while let Some((id, length, size)) = header(head, at) {
        if id == CLUSTER {
            break;
        }
        let start = at + length;
        let Some(end) = size
            .and_then(|size| usize::try_from(size).ok())
            .and_then(|size| start.checked_add(size))
            .filter(|end| *end <= head.len())
        else {
            break;
        };
        let body = head.slice(start..end);
        match id {
            SEEK_HEAD => {
                for seek in children(&body).filter(|element| element.id == SEEK) {
                    let entry = &body[seek.body];
                    let target = children(entry)
                        .find(|element| element.id == SEEK_ID)
                        .and_then(|element| uint(&entry[element.body]))
                        .and_then(|target| u32::try_from(target).ok());
                    if let (Some(target), Some(position)) =
                        (target, child_uint(entry, SEEK_POSITION))
                    {
                        found.positions.entry(target).or_insert(position);
                    }
                }
            }
            INFO => found.info = Some(body),
            TRACKS => found.tracks = Some(body),
            TAGS => found.tags = Some(body),
            _ => {}
        }
        at = end;
    }
    Some(found)
}

fn fetch_one(fetch: &mut Fetch<'_>, range: Range<u64>) -> Result<Bytes, Error> {
    fetch(std::slice::from_ref(&range))?
        .into_iter()
        .next()
        .ok_or(Error::Io("an empty answer to a range request".to_owned()))
}

fn element_at(
    fetch: &mut Fetch<'_>,
    size: u64,
    position: u64,
    expected: u32,
) -> Result<Option<Bytes>, Error> {
    let head = fetch_one(fetch, position..(position + ELEMENT_HEADER_BYTES).min(size))?;
    let Some((id, length, Some(body))) = header(&head, 0) else {
        return Ok(None);
    };
    if id != expected || body > MAX_INDEX_BYTES {
        return Ok(None);
    }
    let start = position + length as u64;
    let end = start + body;
    if end > size {
        return Ok(None);
    }
    fetch_one(fetch, start..end).map(Some)
}

struct Track {
    number: u64,
    uid: Option<u64>,
}

fn subtitle_track(tracks: &[u8], position: usize, streams: usize) -> Option<Track> {
    let entries: Vec<&[u8]> = children(tracks)
        .filter(|element| element.id == TRACK_ENTRY)
        .map(|element| &tracks[element.body])
        .collect();
    if entries.len() != streams {
        return None;
    }
    let entry = entries.get(position)?;
    if child_uint(entry, TRACK_TYPE) != Some(SUBTITLE_TRACK_TYPE)
        || children(entry).any(|element| element.id == CONTENT_ENCODINGS)
    {
        return None;
    }
    Some(Track {
        number: child_uint(entry, TRACK_NUMBER)?,
        uid: child_uint(entry, TRACK_UID),
    })
}

pub(crate) fn listed_frames(tags: &[u8], uid: u64) -> Option<usize> {
    children(tags)
        .filter(|element| element.id == TAG)
        .map(|element| &tags[element.body])
        .find_map(|tag| {
            let targets = children(tag).find(|element| element.id == TARGETS)?;
            if child_uint(&tag[targets.body], TAG_TRACK_UID) != Some(uid) {
                return None;
            }
            children(tag)
                .filter(|element| element.id == SIMPLE_TAG)
                .map(|element| &tag[element.body])
                .find_map(|simple| {
                    let name = children(simple).find(|element| element.id == TAG_NAME)?;
                    let name = &simple[name.body];
                    if name.strip_suffix(&[0]).unwrap_or(name) != FRAMES_TAG {
                        return None;
                    }
                    let value = children(simple).find(|element| element.id == TAG_STRING)?;
                    std::str::from_utf8(&simple[value.body])
                        .ok()?
                        .trim_end_matches('\0')
                        .trim()
                        .parse()
                        .ok()
                })
        })
}

#[derive(Clone, Copy)]
struct Entry {
    time: u64,
    duration: Option<u64>,
    cluster: u64,
    relative: u64,
    position: u64,
}

fn cues_for(cues: &[u8], number: u64, segment: u64) -> Option<Vec<Entry>> {
    let mut found = Vec::new();
    for point in children(cues).filter(|element| element.id == CUE_POINT) {
        let point = &cues[point.body];
        let Some(time) = child_uint(point, CUE_TIME) else {
            continue;
        };
        for positions in children(point).filter(|element| element.id == CUE_TRACK_POSITIONS) {
            let positions = &point[positions.body];
            if child_uint(positions, CUE_TRACK) != Some(number) {
                continue;
            }
            let cluster = child_uint(positions, CUE_CLUSTER_POSITION)?;
            let relative = child_uint(positions, CUE_RELATIVE_POSITION)?;
            found.push(Entry {
                time,
                duration: child_uint(positions, CUE_DURATION),
                cluster: segment.checked_add(cluster)?,
                relative,
                position: 0,
            });
        }
    }
    found.sort_by_key(|cue| (cue.cluster, cue.relative));
    found.dedup_by_key(|cue| (cue.cluster, cue.relative));
    (!found.is_empty()).then_some(found)
}

fn groups(
    positions: impl Iterator<Item = u64>,
    length: u64,
    gap: u64,
    size: u64,
) -> Vec<Range<u64>> {
    let mut ranges: Vec<Range<u64>> = Vec::new();
    for position in positions {
        let end = (position + length).min(size);
        match ranges.last_mut() {
            Some(last)
                if position <= last.end + gap
                    && end.saturating_sub(last.start) <= MAX_RANGE_BYTES =>
            {
                last.end = last.end.max(end);
            }
            _ => ranges.push(position..end),
        }
    }
    ranges
}

pub(crate) fn planned_reads(mut positions: Vec<u64>) -> Option<u32> {
    if positions.is_empty() {
        return None;
    }
    positions.sort_unstable();
    let ranges = groups(
        positions.into_iter(),
        BLOCK_GUESS_BYTES,
        GROUP_GAP_BYTES,
        u64::MAX,
    );
    Some(u32::try_from(ranges.len()).unwrap_or(u32::MAX))
}

fn planned(ranges: &[Range<u64>]) -> u64 {
    ranges.iter().map(|range| range.end - range.start).sum()
}

fn slice_at(ranges: &[Range<u64>], fetched: &[Bytes], position: u64) -> Option<Bytes> {
    let group = ranges.partition_point(|range| range.end <= position);
    let range = ranges.get(group).filter(|range| range.start <= position)?;
    let data = fetched.get(group)?;
    let start = usize::try_from(position - range.start).ok()?;
    (start < data.len()).then(|| data.slice(start..))
}

fn header_length(data: Option<Bytes>) -> Option<u64> {
    let (CLUSTER, length, _) = header(&data?, 0)? else {
        return None;
    };
    Some(length as u64)
}

struct Spread {
    earlier: u64,
    later: u64,
}

const EXACT: Spread = Spread {
    earlier: 0,
    later: 0,
};

fn guess(fetch: &mut Fetch<'_>, cues: &mut [Entry], size: u64) -> Result<Option<Spread>, Error> {
    let (Some(first), Some(last)) = (cues.first(), cues.last()) else {
        return Ok(None);
    };
    let ends = [first.cluster, last.cluster];
    let ranges = groups(ends.iter().copied(), ELEMENT_HEADER_BYTES, 0, size);
    let fetched = fetch(&ranges)?;
    let [Some(first), Some(last)] =
        ends.map(|cluster| header_length(slice_at(&ranges, &fetched, cluster)))
    else {
        return Ok(None);
    };
    if first != last || !(SHORTEST_CLUSTER_HEADER..=LONGEST_CLUSTER_HEADER).contains(&first) {
        return Ok(None);
    }
    for cue in cues.iter_mut() {
        cue.position = cue.cluster + first + cue.relative;
    }
    Ok(Some(Spread {
        earlier: first - SHORTEST_CLUSTER_HEADER,
        later: LONGEST_CLUSTER_HEADER - first,
    }))
}

fn locate(fetch: &mut Fetch<'_>, cues: &mut [Entry], size: u64) -> Result<bool, Error> {
    let mut clusters: Vec<u64> = cues.iter().map(|cue| cue.cluster).collect();
    clusters.dedup();
    let ranges = groups(clusters.iter().copied(), ELEMENT_HEADER_BYTES, 0, size);
    let fetched = fetch(&ranges)?;
    let mut starts = BTreeMap::new();
    for cluster in clusters {
        let Some(data) = slice_at(&ranges, &fetched, cluster) else {
            return Ok(false);
        };
        let Some((CLUSTER, length, _)) = header(&data, 0) else {
            return Ok(false);
        };
        starts.insert(cluster, cluster + length as u64);
    }
    for cue in cues.iter_mut() {
        let Some(start) = starts.get(&cue.cluster) else {
            return Ok(false);
        };
        cue.position = start + cue.relative;
    }
    Ok(true)
}

struct Block {
    data: Bytes,
    duration: Option<u64>,
}

fn block(data: &Bytes, number: u64) -> Result<Option<Block>, ()> {
    let (id, length, Some(size)) = header(data, 0).ok_or(())? else {
        return Err(());
    };
    let end = length + usize::try_from(size).map_err(|_| ())?;
    if end > data.len() {
        return Err(());
    }
    let body = data.slice(length..end);
    let (payload, duration) = match id {
        SIMPLE_BLOCK => (body, None),
        BLOCK_GROUP => {
            let inner = children(&body)
                .find(|element| element.id == BLOCK)
                .map(|element| body.slice(element.body))
                .ok_or(())?;
            (inner, child_uint(&body, BLOCK_DURATION))
        }
        _ => return Err(()),
    };
    let (track, track_length, _) = vint(&payload, 0, MAX_SIZE_BYTES, false).ok_or(())?;
    if track != number {
        return Err(());
    }
    let flags = *payload
        .get(track_length + BLOCK_HEADER_BYTES - 1)
        .ok_or(())?;
    if flags & LACING_FLAGS != 0 {
        return Ok(None);
    }
    Ok(Some(Block {
        data: payload.slice(track_length + BLOCK_HEADER_BYTES..),
        duration,
    }))
}

fn whole_block(data: &Bytes, position: u64, size: u64) -> Option<Range<u64>> {
    let (id, length, body) = header(data, 0)?;
    if id != SIMPLE_BLOCK && id != BLOCK_GROUP {
        return None;
    }
    let end = position
        .checked_add(length as u64)?
        .checked_add(body?)?
        .min(size);
    let longer = end - position > data.len() as u64;
    (longer && end - position <= MAX_RANGE_BYTES).then_some(position..end)
}

type Parsed = Result<Option<Block>, ()>;

fn missing_answer() -> Error {
    Error::Io("a missing answer to a range request".to_owned())
}

fn plausible(data: &Bytes, position: u64, number: u64, size: u64) -> bool {
    block(data, number).is_ok() || whole_block(data, position, size).is_some()
}

fn read_blocks(
    fetch: &mut Fetch<'_>,
    positions: &[u64],
    spread: &Spread,
    number: u64,
    size: u64,
) -> Result<Result<Vec<Parsed>, &'static str>, Error> {
    let ranges = groups(
        positions.iter().map(|position| position - spread.earlier),
        BLOCK_GUESS_BYTES + spread.earlier + spread.later,
        GROUP_GAP_BYTES,
        size,
    );
    if planned(&ranges) > MAX_PLANNED_BYTES {
        return Ok(Err("the subtitle blocks are too close together"));
    }
    let fetched = fetch(&ranges)?;
    if fetched.len() != ranges.len() {
        return Err(missing_answer());
    }
    let mut parsed = Vec::with_capacity(positions.len());
    let mut again = Vec::new();
    let mut slots = Vec::new();
    for &position in positions {
        let ambiguous = (position - spread.earlier..=position + spread.later)
            .filter(|&other| other != position)
            .any(|other| {
                let data = slice_at(&ranges, &fetched, other).unwrap_or_default();
                plausible(&data, other, number, size)
            });
        if ambiguous {
            parsed.push(Err(()));
            continue;
        }
        let data = slice_at(&ranges, &fetched, position).unwrap_or_default();
        let read = block(&data, number);
        if read.is_err()
            && let Some(range) = whole_block(&data, position, size)
        {
            again.push(range);
            slots.push(parsed.len());
        }
        parsed.push(read);
    }
    if planned(&again) > MAX_PLANNED_BYTES {
        return Ok(Err("the subtitle blocks are too large"));
    }
    if !again.is_empty() {
        let refetched = fetch(&again)?;
        if refetched.len() != again.len() {
            return Err(missing_answer());
        }
        for (slot, whole) in slots.into_iter().zip(refetched) {
            parsed[slot] = block(&whole, number);
        }
    }
    Ok(Ok(parsed))
}

fn text_codec(id: ffmpeg::codec::Id) -> bool {
    matches!(
        id,
        ffmpeg::codec::Id::ASS
            | ffmpeg::codec::Id::SSA
            | ffmpeg::codec::Id::SUBRIP
            | ffmpeg::codec::Id::TEXT
    )
}

pub fn read_text_indexed(
    demuxer: &mut Demuxer,
    index: usize,
    size: u64,
    fetch: &mut Fetch<'_>,
    cancel: &AtomicBool,
) -> Result<Indexed, Error> {
    let input = demuxer.input();
    if !input
        .format()
        .name()
        .split(',')
        .any(|name| name == MATROSKA_FORMAT)
    {
        return Ok(Indexed::Unusable("the file is not Matroska"));
    }
    let offset = crate::ffi::start_time(input).unwrap_or(0);
    let stream = input
        .stream(index)
        .filter(|stream| stream.parameters().medium() == ffmpeg::media::Type::Subtitle)
        .ok_or(Error::NoStreams)?;
    if !text_codec(stream.parameters().id()) {
        return Ok(Indexed::Unusable("the subtitle is not ASS or SubRip"));
    }
    let base = stream.time_base();
    let mut reader = TextReader::open(&stream, offset)?;
    let streams = input
        .streams()
        .filter(|stream| stream.parameters().medium() != ffmpeg::media::Type::Attachment)
        .count();
    let head = fetch_one(fetch, 0..HEAD_BYTES.min(size))?;
    let Some(mut found) = layout(&head) else {
        return Ok(Indexed::Unusable("the file layout is not known"));
    };
    for (id, slot) in [
        (INFO, &mut found.info),
        (TRACKS, &mut found.tracks),
        (TAGS, &mut found.tags),
    ] {
        if slot.is_none()
            && let Some(position) = found.positions.get(&id).copied()
        {
            *slot = element_at(fetch, size, found.segment + position, id)?;
        }
    }
    let Some(track) = found
        .tracks
        .as_ref()
        .and_then(|tracks| subtitle_track(tracks, index, streams))
    else {
        return Ok(Indexed::Unusable("the track is compressed or not found"));
    };
    let scale = found
        .info
        .as_ref()
        .and_then(|info| child_uint(info, TIMESTAMP_SCALE))
        .unwrap_or(DEFAULT_TIMESTAMP_SCALE);
    let Ok(scale) = i32::try_from(scale) else {
        return Ok(Indexed::Unusable("the timestamp scale is too large"));
    };
    let ticks = Rational(scale, NANOSECONDS);
    let Some(position) = found.positions.get(&CUES) else {
        return Ok(Indexed::Unusable("the file has no cues"));
    };
    let Some(cues) = element_at(fetch, size, found.segment + position, CUES)? else {
        return Ok(Indexed::Unusable("the cues cannot be read"));
    };
    let Some(mut cues) = cues_for(&cues, track.number, found.segment) else {
        return Ok(Indexed::Unusable("the cues do not list the subtitle"));
    };
    let listed = found
        .tags
        .as_ref()
        .zip(track.uid)
        .and_then(|(tags, uid)| listed_frames(tags, uid));
    if listed.is_some_and(|frames| frames != cues.len()) {
        return Ok(Indexed::Unusable("the cues do not list every subtitle"));
    }
    let spread = guess(fetch, &mut cues, size)?;
    let guessed = spread.is_some();
    if !guessed && !locate(fetch, &mut cues, size)? {
        return Ok(Indexed::Unusable("a cluster cannot be found"));
    }
    let spread = spread.unwrap_or(EXACT);
    let positions: Vec<u64> = cues.iter().map(|cue| cue.position).collect();
    let mut parsed = match read_blocks(fetch, &positions, &spread, track.number, size)? {
        Ok(parsed) => parsed,
        Err(reason) => return Ok(Indexed::Unusable(reason)),
    };
    let misplaced: Vec<usize> = (0..parsed.len())
        .filter(|&slot| parsed[slot].is_err())
        .collect();
    if guessed && !misplaced.is_empty() {
        let mut lost: Vec<Entry> = misplaced.iter().map(|&slot| cues[slot]).collect();
        if !locate(fetch, &mut lost, size)? {
            return Ok(Indexed::Unusable("a cluster cannot be found"));
        }
        let positions: Vec<u64> = lost.iter().map(|cue| cue.position).collect();
        let found = match read_blocks(fetch, &positions, &EXACT, track.number, size)? {
            Ok(found) => found,
            Err(reason) => return Ok(Indexed::Unusable(reason)),
        };
        for ((slot, cue), read) in misplaced.into_iter().zip(lost).zip(found) {
            cues[slot] = cue;
            parsed[slot] = read;
        }
    }
    let mut events = Vec::new();
    for (cue, parsed) in cues.iter().zip(parsed) {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let Ok(parsed) = parsed else {
            return Ok(Indexed::Unusable("a subtitle block cannot be read"));
        };
        let Some(parsed) = parsed else {
            return Ok(Indexed::Unusable("a subtitle block is laced"));
        };
        let mut packet = Packet::copy(&parsed.data);
        let time = i64::try_from(cue.time).unwrap_or(i64::MAX);
        packet.set_pts(Some(time.rescale(ticks, base)));
        packet.set_dts(packet.pts());
        if let Some(duration) = parsed.duration.or(cue.duration) {
            let duration = i64::try_from(duration).unwrap_or(0);
            packet.set_duration(duration.rescale(ticks, base));
        }
        packet.set_stream(index);
        reader.read(&packet, &mut events)?;
    }
    events.sort_by_key(|event| event.start);
    Ok(Indexed::Read(Script {
        header: reader.header(),
        cues: events,
    }))
}
