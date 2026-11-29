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

const MATROSKA_FORMAT: &str = "matroska";
const HEAD_BYTES: u64 = 256 * 1024;
const ELEMENT_HEADER_BYTES: u64 = 12;
const MAX_INDEX_BYTES: u64 = 64 * 1024 * 1024;
const BLOCK_GUESS_BYTES: u64 = 4 * 1024;
const GROUP_GAP_BYTES: u64 = 64 * 1024;
const MAX_ID_BYTES: usize = 4;
const MAX_SIZE_BYTES: usize = 8;
const MAX_UINT_BYTES: usize = 8;
const DEFAULT_TIMESTAMP_SCALE: u64 = 1_000_000;
const NANOSECONDS: i32 = 1_000_000_000;
const BLOCK_HEADER_BYTES: usize = 3;
const LACING_FLAGS: u8 = 0x06;

pub type Fetch<'a> = dyn FnMut(&[Range<u64>]) -> Result<Vec<Bytes>, Error> + 'a;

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
    let marker = 1u64 << (7 * length);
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

fn subtitle_track(tracks: &[u8], position: usize, streams: usize) -> Option<u64> {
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
    child_uint(entry, TRACK_NUMBER)
}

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
            Some(last) if position <= last.end + gap => last.end = last.end.max(end),
            _ => ranges.push(position..end),
        }
    }
    ranges
}

fn slice_at(ranges: &[Range<u64>], fetched: &[Bytes], position: u64) -> Option<Bytes> {
    let group = ranges.partition_point(|range| range.end <= position);
    let range = ranges.get(group).filter(|range| range.start <= position)?;
    let data = fetched.get(group)?;
    let start = usize::try_from(position - range.start).ok()?;
    (start < data.len()).then(|| data.slice(start..))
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

pub fn read_text_indexed(
    demuxer: &mut Demuxer,
    index: usize,
    size: u64,
    fetch: &mut Fetch<'_>,
    cancel: &AtomicBool,
) -> Result<Option<Script>, Error> {
    let input = demuxer.input();
    if !input
        .format()
        .name()
        .split(',')
        .any(|name| name == MATROSKA_FORMAT)
    {
        return Ok(None);
    }
    let offset = crate::ffi::start_time(input).unwrap_or(0);
    let stream = input
        .stream(index)
        .filter(|stream| stream.parameters().medium() == ffmpeg::media::Type::Subtitle)
        .ok_or(Error::NoStreams)?;
    let base = stream.time_base();
    let mut reader = TextReader::open(&stream, offset)?;
    let streams = input
        .streams()
        .filter(|stream| stream.parameters().medium() != ffmpeg::media::Type::Attachment)
        .count();
    let head = fetch_one(fetch, 0..HEAD_BYTES.min(size))?;
    let Some(mut found) = layout(&head) else {
        return Ok(None);
    };
    if found.info.is_none()
        && let Some(position) = found.positions.get(&INFO).copied()
    {
        found.info = element_at(fetch, size, found.segment + position, INFO)?;
    }
    if found.tracks.is_none()
        && let Some(position) = found.positions.get(&TRACKS).copied()
    {
        found.tracks = element_at(fetch, size, found.segment + position, TRACKS)?;
    }
    let Some(number) = found
        .tracks
        .as_ref()
        .and_then(|tracks| subtitle_track(tracks, index, streams))
    else {
        return Ok(None);
    };
    let scale = found
        .info
        .as_ref()
        .and_then(|info| child_uint(info, TIMESTAMP_SCALE))
        .unwrap_or(DEFAULT_TIMESTAMP_SCALE);
    let Ok(scale) = i32::try_from(scale) else {
        return Ok(None);
    };
    let ticks = Rational(scale, NANOSECONDS);
    let Some(position) = found.positions.get(&CUES) else {
        return Ok(None);
    };
    let Some(cues) = element_at(fetch, size, found.segment + position, CUES)? else {
        return Ok(None);
    };
    let Some(mut cues) = cues_for(&cues, number, found.segment) else {
        return Ok(None);
    };
    if !locate(fetch, &mut cues, size)? {
        return Ok(None);
    }
    let ranges = groups(
        cues.iter().map(|cue| cue.position),
        BLOCK_GUESS_BYTES,
        GROUP_GAP_BYTES,
        size,
    );
    let fetched = fetch(&ranges)?;
    if fetched.len() != ranges.len() {
        return Err(Error::Io("a missing answer to a range request".to_owned()));
    }
    let mut events = Vec::new();
    for cue in &cues {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let data = slice_at(&ranges, &fetched, cue.position).unwrap_or_default();
        let parsed = match block(&data, number) {
            Ok(parsed) => parsed,
            Err(()) => {
                let head = fetch_one(
                    fetch,
                    cue.position..(cue.position + ELEMENT_HEADER_BYTES).min(size),
                )?;
                let Some((_, length, Some(body))) = header(&head, 0) else {
                    return Ok(None);
                };
                let end = (cue.position + length as u64 + body).min(size);
                let whole = fetch_one(fetch, cue.position..end)?;
                match block(&whole, number) {
                    Ok(parsed) => parsed,
                    Err(()) => return Ok(None),
                }
            }
        };
        let Some(parsed) = parsed else {
            return Ok(None);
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
    Ok(Some(Script {
        header: reader.header(),
        cues: events,
    }))
}
