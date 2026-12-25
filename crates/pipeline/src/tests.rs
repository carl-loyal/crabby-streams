use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use crabby_media::Segment;
use tokio::runtime::Handle;

use crabby_config::media;
use crabby_egress::{Lanes, Persona, Priority};

use crate::upstream::{
    Cdn, LARGEST_PART_BYTES, NO_RESCUE, Pieces, Progress, Rate, WINDOW_SLACK_BYTES, largest_part,
    line_up, ordered, part_end, ramped,
};
use crate::window::Parts;
use crate::{
    Cause, Error, Fault, Feed, Flights, Lookup, Reader, SegmentSource, Sink, Spans, Stop, Timeline,
    Transcode, Transcoders, Upstream, near_end,
};

const FILE_BYTES: usize = 10_000;
const CHUNK_BYTES: usize = 100;
const SMALL_WINDOW: u64 = 1_000;
const LARGE_WINDOW: u64 = 1 << 20;
const SETTLE: Duration = Duration::from_millis(100);
const SPAN_BUDGET: u64 = 4_096;
const SLOW_TAIL: Duration = Duration::from_millis(200);
const STALLED_TAIL: Duration = Duration::from_secs(20);
const RAMP_FIRST_BYTES: u64 = 1_000;
const RAMP_PART_BYTES: u64 = 1_000;
const RAMP_PARALLEL: usize = 4;
const MEBIBYTE: u64 = 1024 * 1024;
const LARGEST_PART: u64 = LARGEST_PART_BYTES;
const CDN_LANES: usize = 6;
const UNKNOWN_RATE: u64 = 0;
const SLOW_RATE: u64 = MEBIBYTE;
const MEDIUM_RATE: u64 = 2_500_000;
const JUST_ABOVE_THE_PACE_LIMIT: u64 = 3_200_000;
const FAST_RATE: u64 = 100 * MEBIBYTE;
const WIDE_WINDOW: u64 = 64 * MEBIBYTE;
const FILL_WINDOW: u64 = 16 * MEBIBYTE;
const CDN_PACE: (std::num::NonZeroU32, Duration) = (
    std::num::NonZeroU32::new(6).unwrap(),
    Duration::from_secs(1),
);
const BOUNDARY_FILE_BYTES: u64 = 1_000;
const BOUNDARY_PART_BYTES: u64 = 100;
const BOUNDARY_PARALLEL: usize = 4;

fn pattern(length: usize) -> Bytes {
    (0..length)
        .map(|index| (index % 251) as u8)
        .collect::<Vec<_>>()
        .into()
}

struct Guard(Arc<AtomicBool>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct Memory {
    data: Bytes,
    stall: bool,
    slow_from: Option<(u64, Duration)>,
    sent: AtomicU64,
    dropped: Arc<AtomicBool>,
    requests: Mutex<Vec<(u64, u64)>>,
}

impl Memory {
    fn new(data: Bytes) -> Arc<Self> {
        Arc::new(Self {
            data,
            ..Self::default()
        })
    }

    fn requests(&self) -> Vec<(u64, u64)> {
        self.requests.lock().expect("the requests").clone()
    }
}

impl Upstream for Memory {
    fn size(&self) -> u64 {
        self.data.len() as u64
    }

    async fn fetch(&self, sink: &mut Sink, end: u64) -> Result<(), Error> {
        self.requests
            .lock()
            .expect("the requests")
            .push((sink.offset(), end));
        let _guard = Guard(Arc::clone(&self.dropped));
        if self.stall {
            std::future::pending::<()>().await;
        }
        if let Some((from, delay)) = self.slow_from
            && sink.offset() >= from
        {
            tokio::time::sleep(delay).await;
        }
        while sink.offset() < end {
            let at = usize::try_from(sink.offset()).expect("an offset");
            let stop = (at + CHUNK_BYTES).min(usize::try_from(end).expect("an end"));
            sink.push(self.data.slice(at..stop)).await?;
            self.sent.fetch_max(stop as u64, Ordering::SeqCst);
        }
        Ok(())
    }
}

async fn collect(mut feed: Feed) -> Result<Vec<Bytes>, Error> {
    let mut chunks = Vec::new();
    while let Some(chunk) = feed.recv().await {
        chunks.push(chunk?.data);
    }
    Ok(chunks)
}

fn shares(chunk: &Bytes, data: &Bytes) -> bool {
    let start = data.as_ptr() as usize;
    let at = chunk.as_ptr() as usize;
    at >= start && at + chunk.len() <= start + data.len()
}

#[tokio::test]
async fn a_feed_sends_the_upstream_bytes_in_order_without_copies() {
    let data = pattern(FILE_BYTES);
    let upstream = Memory::new(data.clone());
    let feed = Feed::start(Arc::clone(&upstream), None, 250, 7_250, SMALL_WINDOW);
    let chunks = collect(feed).await.expect("the chunks");
    assert!(chunks.iter().all(|chunk| shares(chunk, &data)));
    assert_eq!(chunks.concat(), data[250..7_250]);
    assert_eq!(upstream.requests(), vec![(250, 7_250)]);
}

#[tokio::test]
async fn a_slow_reader_holds_the_upstream_at_the_window() {
    let upstream = Memory::new(pattern(FILE_BYTES));
    let mut feed = Feed::start(Arc::clone(&upstream), None, 0, 10_000, SMALL_WINDOW);
    tokio::time::sleep(SETTLE).await;
    assert_eq!(upstream.sent.load(Ordering::SeqCst), SMALL_WINDOW);
    let first = feed.recv().await.expect("a chunk").expect("the bytes");
    drop(first);
    tokio::time::sleep(SETTLE).await;
    assert_eq!(
        upstream.sent.load(Ordering::SeqCst),
        SMALL_WINDOW + CHUNK_BYTES as u64
    );
    drop(feed);
    tokio::time::sleep(SETTLE).await;
    assert!(upstream.dropped.load(Ordering::SeqCst));
    assert!(upstream.sent.load(Ordering::SeqCst) < FILE_BYTES as u64);
}

#[tokio::test]
async fn a_feed_uses_the_spans_in_memory() {
    let data = pattern(FILE_BYTES);
    let upstream = Memory::new(data.clone());
    let spans = Arc::new(Spans::new(SPAN_BUDGET));
    assert!(spans.insert(1_000, data.slice(1_000..2_000)));
    assert!(spans.insert(9_500, data.slice(9_500..)));
    let feed = Feed::start(
        Arc::clone(&upstream),
        Some(spans),
        500,
        10_000,
        LARGE_WINDOW,
    );
    let chunks = collect(feed).await.expect("the chunks");
    assert_eq!(chunks.concat(), data[500..]);
    assert_eq!(upstream.requests(), vec![(500, 1_000), (2_000, 9_500)]);
}

#[test]
fn spans_keep_no_overlap_and_respect_the_budget() {
    let data = pattern(FILE_BYTES);
    let spans = Spans::new(300);
    assert!(spans.insert(100, data.slice(100..200)));
    assert!(spans.insert(150, data.slice(150..260)));
    assert!(spans.insert(50, data.slice(50..120)));
    assert_eq!(spans.bytes(), 210);
    assert_eq!(spans.get(55).expect("a span"), data[55..100]);
    assert_eq!(spans.get(120).expect("a span"), data[120..200]);
    assert_eq!(spans.get(255).expect("a span"), data[255..260]);
    assert_eq!(spans.get(260), None);
    assert_eq!(spans.next_start(100), Some(200));
    assert!(!spans.insert(1_000, data.slice(1_000..1_100)));
    assert!(!spans.is_full());
}

#[test]
fn a_span_over_neighbours_fills_only_the_gaps() {
    let data = pattern(FILE_BYTES);
    let spans = Spans::new(1_000);
    assert!(spans.insert(0, data.slice(0..100)));
    assert!(spans.insert(100, data.slice(100..200)));
    assert!(spans.insert(50, data.slice(50..150)));
    assert_eq!(spans.bytes(), 200);
    assert_eq!(spans.get(150).expect("a span"), data[150..200]);
    assert!(spans.insert(300, data.slice(300..320)));
    assert!(spans.insert(340, data.slice(340..360)));
    assert!(spans.insert(190, data.slice(190..400)));
    assert_eq!(spans.bytes(), 400);
    for at in [250, 310, 330, 350, 399] {
        let span = spans.get(at).expect("a span");
        let at = usize::try_from(at).expect("an offset");
        assert_eq!(span[0], data[at]);
    }
}

fn reader(upstream: &Arc<Memory>, spans: &Arc<Spans>, stop: &Arc<Stop>) -> Reader<Memory> {
    Reader::new(
        Arc::clone(upstream),
        Arc::clone(spans),
        Arc::clone(stop),
        Handle::current(),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reader_reads_seeks_and_keeps_the_head_and_the_index() {
    let data = pattern(FILE_BYTES);
    let upstream = Memory::new(data.clone());
    let spans = Arc::new(Spans::new(SPAN_BUDGET));
    let stop = Stop::new();
    let mut probe = reader(&upstream, &spans, &stop).recording();
    let expected = data.clone();
    tokio::task::spawn_blocking(move || {
        let mut head = vec![0; 1_500];
        probe.read_exact(&mut head).expect("the head");
        assert_eq!(head, expected[..1_500]);
        assert_eq!(probe.seek(SeekFrom::End(-300)).expect("a seek"), 9_700);
        let mut index = Vec::new();
        probe.read_to_end(&mut index).expect("the index");
        assert_eq!(index, expected[9_700..]);
        probe.seek(SeekFrom::Start(700)).expect("a seek");
        let mut again = vec![0; 100];
        probe.read_exact(&mut again).expect("the bytes again");
        assert_eq!(again, expected[700..800]);
    })
    .await
    .expect("the probe");
    let fetched = upstream.requests().len();
    assert!(spans.get(0).is_some() && spans.get(9_999).is_some());
    let mut player = reader(&upstream, &spans, &stop);
    let expected = data.clone();
    let player = tokio::task::spawn_blocking(move || {
        let mut head = vec![0; 1_000];
        player.read_exact(&mut head).expect("the head");
        assert_eq!(head, expected[..1_000]);
        player.seek(SeekFrom::Start(9_800)).expect("a seek");
        let mut tail = Vec::new();
        player.read_to_end(&mut tail).expect("the tail");
        assert_eq!(tail, expected[9_800..]);
        player
    })
    .await
    .expect("the player");
    assert_eq!(upstream.requests().len(), fetched);
    let mut player = player;
    let whole = tokio::task::spawn_blocking(move || {
        player.seek(SeekFrom::Start(0)).expect("a seek");
        let mut whole = Vec::new();
        player.read_to_end(&mut whole).expect("the file");
        whole
    })
    .await
    .expect("the whole file");
    assert_eq!(whole, data);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_ends_a_blocked_read() {
    let upstream = Arc::new(Memory {
        data: pattern(FILE_BYTES),
        stall: true,
        ..Memory::default()
    });
    let spans = Arc::new(Spans::new(SPAN_BUDGET));
    let stop = Stop::new();
    let mut blocked = reader(&upstream, &spans, &stop);
    let read = tokio::task::spawn_blocking(move || {
        let mut buffer = [0; 16];
        blocked.read(&mut buffer).map_err(|error| error.kind())
    });
    tokio::time::sleep(SETTLE).await;
    stop.stop();
    let result = tokio::time::timeout(SETTLE * 10, read)
        .await
        .expect("the read ends")
        .expect("the task");
    assert_eq!(result, Err(ErrorKind::ConnectionAborted));
    tokio::time::sleep(SETTLE).await;
    assert!(upstream.dropped.load(Ordering::SeqCst));
}

struct Articles {
    span: u64,
    size: u64,
    parallel: usize,
    pieces: usize,
    active: Arc<AtomicUsize>,
    most: Arc<AtomicUsize>,
}

impl Upstream for Articles {
    fn size(&self) -> u64 {
        self.size
    }

    async fn fetch(&self, sink: &mut Sink, end: u64) -> Result<(), Error> {
        let span = self.span;
        let size = self.size;
        let pieces = self.pieces;
        ordered(
            sink,
            end,
            self.parallel,
            |at, _| Ok((at / span + 1) * span),
            |at, length, sender| {
                let active = Arc::clone(&self.active);
                let most = Arc::clone(&self.most);
                async move {
                    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                    most.fetch_max(now, Ordering::SeqCst);
                    let later_first = (size - at) / span;
                    tokio::time::sleep(Duration::from_millis(later_first * 3)).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                    let part = pattern(usize::try_from(size).expect("a size"))
                        .slice(usize::try_from(at).expect("an offset")..)
                        .slice(..length);
                    let piece = length.div_ceil(pieces);
                    for start in (0..length).step_by(piece) {
                        sender
                            .send(part.slice(start..(start + piece).min(length)))
                            .map_err(|_| Error::Stopped)?;
                    }
                    Ok(())
                }
            },
            NO_RESCUE,
        )
        .await
    }
}

fn articles(parallel: usize, pieces: usize) -> (Arc<Articles>, Arc<AtomicUsize>) {
    let most = Arc::new(AtomicUsize::new(0));
    let upstream = Arc::new(Articles {
        span: 100,
        size: 2_000,
        parallel,
        pieces,
        active: Arc::new(AtomicUsize::new(0)),
        most: Arc::clone(&most),
    });
    (upstream, most)
}

#[tokio::test]
async fn parallel_articles_come_back_in_sequence() {
    let (upstream, most) = articles(4, 1);
    let feed = Feed::start(upstream, None, 150, 2_000, LARGE_WINDOW);
    let chunks = collect(feed).await.expect("the chunks");
    assert_eq!(chunks.concat(), pattern(2_000)[150..]);
    assert_eq!(chunks[0].len(), 50);
    assert_eq!(most.load(Ordering::SeqCst), 4);
}

struct Ramp {
    started: Arc<AtomicUsize>,
    active: Arc<AtomicUsize>,
    most: Arc<AtomicUsize>,
}

impl Upstream for Ramp {
    fn size(&self) -> u64 {
        FILE_BYTES as u64
    }

    async fn fetch(&self, sink: &mut Sink, end: u64) -> Result<(), Error> {
        let first_end = (sink.offset() + RAMP_FIRST_BYTES).min(end);
        ramped(
            sink,
            (first_end, end),
            RAMP_PARALLEL,
            |at, _| Ok(at + RAMP_PART_BYTES),
            (
                |at, length, sender| {
                    self.started.fetch_add(1, Ordering::SeqCst);
                    let active = Arc::clone(&self.active);
                    let most = Arc::clone(&self.most);
                    async move {
                        let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                        most.fetch_max(now, Ordering::SeqCst);
                        tokio::time::sleep(SETTLE / 2).await;
                        active.fetch_sub(1, Ordering::SeqCst);
                        let at = usize::try_from(at).expect("an offset");
                        sender
                            .send(pattern(FILE_BYTES).slice(at..at + length))
                            .map_err(|_| Error::Stopped)
                    }
                },
                NO_RESCUE,
            ),
        )
        .await
    }
}

fn ramp() -> Arc<Ramp> {
    Arc::new(Ramp {
        started: Arc::new(AtomicUsize::new(0)),
        active: Arc::new(AtomicUsize::new(0)),
        most: Arc::new(AtomicUsize::new(0)),
    })
}

#[test]
fn the_parts_of_a_probe_are_short_until_the_probe_size() {
    let start = 5 * media::UPSTREAM_RANGE_BYTES;
    let window = media::READ_AHEAD_BYTES;
    let probe = (Parts::ShortFirst, media::UPSTREAM_RANGE_BYTES);
    let short = part_end(start, (start, start), window, probe) - start;
    assert!(short < media::UPSTREAM_RANGE_BYTES);
    let mut at = start;
    let mut short_parts = 0;
    while at - start < media::PROBE_BYTES {
        let end = part_end(start, (at, at), window, probe);
        assert_eq!(end - at, short);
        short_parts += 1;
        at = end;
    }
    assert!(short_parts > 1);
    assert_eq!(
        part_end(start, (at, at), window, probe) - at,
        media::UPSTREAM_RANGE_BYTES
    );
    assert_eq!(part_end(start, (at, at), short / 2, probe) - at, short / 2);
    assert_eq!(
        part_end(start, (start, start), short / 2, probe) - start,
        short / 2
    );
}

#[test]
fn other_reads_keep_long_parts_after_a_start() {
    let start = 5 * media::UPSTREAM_RANGE_BYTES;
    let window = media::READ_AHEAD_BYTES;
    assert_eq!(
        part_end(start, (start, start), window, (Parts::Long, LARGEST_PART)) - start,
        media::UPSTREAM_RANGE_BYTES
    );
}

#[test]
fn parts_grow_only_after_twice_their_size_was_delivered() {
    let start = 5 * media::UPSTREAM_RANGE_BYTES;
    let window = media::READ_AHEAD_BYTES;
    let long = (Parts::Long, LARGEST_PART);
    let length = |read| {
        let at = start + read;
        part_end(start, (at, at), window, long) - at
    };
    assert_eq!(length(0), media::UPSTREAM_RANGE_BYTES);
    assert_eq!(
        length(2 * media::UPSTREAM_RANGE_BYTES),
        media::UPSTREAM_RANGE_BYTES
    );
    assert_eq!(length(2 * MEBIBYTE * 5 + MEBIBYTE), 5 * MEBIBYTE);
    assert_eq!(length(2 * LARGEST_PART), LARGEST_PART);
    assert_eq!(length(100 * LARGEST_PART), LARGEST_PART);
    let ahead = start + 100 * LARGEST_PART;
    assert_eq!(
        part_end(start, (ahead, start), window, long) - ahead,
        media::UPSTREAM_RANGE_BYTES
    );
    assert_eq!(
        part_end(start, (ahead, ahead), 4 * MEBIBYTE, long) - ahead,
        4 * MEBIBYTE
    );
    let slow = (Parts::Long, media::UPSTREAM_RANGE_BYTES);
    assert_eq!(
        part_end(start, (ahead, ahead), window, slow) - ahead,
        media::UPSTREAM_RANGE_BYTES
    );
}

fn largest(bytes_per_second: u64, window: u64) -> u64 {
    largest_part(bytes_per_second, (window, CDN_LANES), CDN_PACE, false)
}

#[test]
fn a_connection_that_the_request_pace_does_not_limit_keeps_the_usual_part_size() {
    let window = media::READ_AHEAD_BYTES;
    for bytes_per_second in [
        UNKNOWN_RATE,
        SLOW_RATE,
        MEDIUM_RATE,
        media::UPSTREAM_RANGE_BYTES,
        JUST_ABOVE_THE_PACE_LIMIT,
    ] {
        assert_eq!(
            largest(bytes_per_second, window),
            media::UPSTREAM_RANGE_BYTES,
            "{bytes_per_second} bytes per second"
        );
    }
}

#[test]
fn a_connection_faster_than_the_request_pace_gets_parts_that_keep_its_lanes_busy() {
    let fast = FAST_RATE;
    let lanes = CDN_LANES as u64;
    assert_eq!(largest(4 * MEBIBYTE, WIDE_WINDOW), 4 * MEBIBYTE);
    assert_eq!(
        largest(fast, media::READ_AHEAD_BYTES),
        (media::READ_AHEAD_BYTES - WINDOW_SLACK_BYTES) / lanes / MEBIBYTE * MEBIBYTE
    );
    assert_eq!(largest(fast, WIDE_WINDOW), LARGEST_PART);
    assert_eq!(largest(fast, FILL_WINDOW), media::UPSTREAM_RANGE_BYTES);
    assert_eq!(
        largest_part(fast, (WIDE_WINDOW, CDN_LANES), CDN_PACE, true),
        media::UPSTREAM_RANGE_BYTES
    );
}

#[test]
fn the_rate_ignores_short_bodies_falls_at_once_and_rises_at_most_twice_per_sample() {
    let rate = Rate::default();
    rate.record(MEBIBYTE, Duration::from_millis(1));
    assert_eq!(rate.bytes_per_second(), 0);
    rate.record(8 * MEBIBYTE, Duration::from_secs(1));
    assert_eq!(rate.bytes_per_second(), 8 * MEBIBYTE);
    rate.record(4 * MEBIBYTE, Duration::from_secs(2));
    assert_eq!(rate.bytes_per_second(), 2 * MEBIBYTE);
    rate.record(100 * MEBIBYTE, Duration::from_secs(1));
    assert_eq!(rate.bytes_per_second(), 4 * MEBIBYTE);
    rate.record(5 * MEBIBYTE, Duration::from_secs(1));
    assert_eq!(rate.bytes_per_second(), 4 * MEBIBYTE + MEBIBYTE / 4);
}

struct Boundaries {
    seen: Mutex<Vec<(u64, u64)>>,
}

impl Upstream for Boundaries {
    fn size(&self) -> u64 {
        BOUNDARY_FILE_BYTES
    }

    async fn fetch(&self, sink: &mut Sink, end: u64) -> Result<(), Error> {
        ordered(
            sink,
            end,
            BOUNDARY_PARALLEL,
            |at, delivered| {
                self.seen
                    .lock()
                    .expect("the boundaries")
                    .push((at, delivered));
                Ok(at + BOUNDARY_PART_BYTES)
            },
            |at, length, sender| async move {
                let part = pattern(usize::try_from(BOUNDARY_FILE_BYTES).expect("a size"))
                    .slice(usize::try_from(at).expect("an offset")..)
                    .slice(..length);
                sender.send(part).map_err(|_| Error::Stopped)
            },
            NO_RESCUE,
        )
        .await
    }
}

#[tokio::test]
async fn a_part_boundary_sees_the_bytes_delivered_and_not_only_the_bytes_asked_for() {
    let upstream = Arc::new(Boundaries {
        seen: Mutex::new(Vec::new()),
    });
    let mut feed = Feed::start(
        Arc::clone(&upstream),
        None,
        0,
        BOUNDARY_FILE_BYTES,
        BOUNDARY_FILE_BYTES,
    );
    while let Some(chunk) = feed.recv().await {
        chunk.expect("a chunk");
    }
    let seen = upstream.seen.lock().expect("the boundaries").clone();
    let first_batch: Vec<(u64, u64)> = (0..BOUNDARY_PARALLEL as u64)
        .map(|part| (part * BOUNDARY_PART_BYTES, 0))
        .collect();
    assert_eq!(seen[..BOUNDARY_PARALLEL], first_batch[..]);
    assert_eq!(
        seen[BOUNDARY_PARALLEL],
        (
            BOUNDARY_PARALLEL as u64 * BOUNDARY_PART_BYTES,
            BOUNDARY_PART_BYTES
        )
    );
}

#[tokio::test]
async fn only_the_first_part_is_read_until_the_reader_takes_it() {
    let upstream = ramp();
    let _feed = Feed::start(
        Arc::clone(&upstream),
        None,
        0,
        FILE_BYTES as u64,
        LARGE_WINDOW,
    );
    tokio::time::sleep(SETTLE * 3).await;
    let started = upstream.started.load(Ordering::SeqCst);
    assert_eq!(
        started, 1,
        "{started} reads started before the reader took a byte"
    );
}

#[tokio::test]
async fn data_from_memory_before_a_gap_does_not_delay_the_parallel_parts() {
    let upstream = ramp();
    let spans = Arc::new(Spans::new(SPAN_BUDGET));
    let cached = usize::try_from(RAMP_FIRST_BYTES).expect("a length");
    assert!(spans.insert(0, pattern(FILE_BYTES).slice(..cached)));
    let mut feed = Feed::start(
        Arc::clone(&upstream),
        Some(spans),
        0,
        FILE_BYTES as u64,
        LARGE_WINDOW,
    );
    tokio::time::sleep(SETTLE).await;
    let first = feed.recv().await.expect("a chunk").expect("no error");
    assert_eq!(first.end(), RAMP_FIRST_BYTES);
    drop(first);
    tokio::time::sleep(SETTLE * 3).await;
    let started = upstream.started.load(Ordering::SeqCst);
    assert!(
        started > 1,
        "only {started} read started after the reader moved on"
    );
}

#[tokio::test]
async fn parallel_parts_start_after_the_reader_took_the_first_part() {
    let upstream = ramp();
    let feed = Feed::start(
        Arc::clone(&upstream),
        None,
        0,
        FILE_BYTES as u64,
        LARGE_WINDOW,
    );
    let chunks = collect(feed).await.expect("the chunks");
    assert_eq!(chunks.concat(), pattern(FILE_BYTES));
    assert_eq!(upstream.most.load(Ordering::SeqCst), RAMP_PARALLEL);
}

struct Trickle;

impl Upstream for Trickle {
    fn size(&self) -> u64 {
        FILE_BYTES as u64
    }

    async fn fetch(&self, sink: &mut Sink, end: u64) -> Result<(), Error> {
        ordered(
            sink,
            end,
            1,
            |_, _| Ok(end),
            |at, length, sender| async move {
                let data = pattern(FILE_BYTES).slice(usize::try_from(at).expect("an offset")..);
                sender
                    .send(data.slice(..CHUNK_BYTES))
                    .map_err(|_| Error::Stopped)?;
                tokio::time::sleep(SETTLE * 10).await;
                sender
                    .send(data.slice(CHUNK_BYTES..length))
                    .map_err(|_| Error::Stopped)
            },
            NO_RESCUE,
        )
        .await
    }
}

#[tokio::test]
async fn the_first_piece_of_a_part_comes_before_the_part_ends() {
    let mut feed = Feed::start(Arc::new(Trickle), None, 0, FILE_BYTES as u64, LARGE_WINDOW);
    let first = tokio::time::timeout(SETTLE * 5, feed.recv())
        .await
        .expect("the first piece in time")
        .expect("a chunk")
        .expect("no error");
    assert_eq!(first.data, pattern(FILE_BYTES).slice(..CHUNK_BYTES));
    let rest = feed.recv().await.expect("a chunk").expect("no error");
    assert_eq!(rest.offset, CHUNK_BYTES as u64);
    assert_eq!(rest.end(), FILE_BYTES as u64);
}

#[tokio::test]
async fn parts_in_pieces_come_back_whole_and_in_the_window() {
    let pieces = 3;
    let (upstream, most) = articles(8, pieces);
    let feed = Feed::start(upstream, None, 0, 2_000, 250);
    let chunks = collect(feed).await.expect("the chunks");
    assert_eq!(chunks.concat(), pattern(2_000));
    assert!(chunks.len() > pieces * 10, "{}", chunks.len());
    assert_eq!(most.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn parallel_articles_stay_in_the_window() {
    let (upstream, most) = articles(8, 1);
    let feed = Feed::start(upstream, None, 0, 2_000, 250);
    let chunks = collect(feed).await.expect("the chunks");
    assert_eq!(chunks.concat(), pattern(2_000));
    assert_eq!(most.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn one_flight_serves_all_callers_and_a_failure_runs_again() {
    let flights: Flights<u32, u32, String> = Flights::new(8);
    let runs = Arc::new(AtomicUsize::new(0));
    let work = |value: Result<u32, String>| {
        let runs = Arc::clone(&runs);
        async move {
            runs.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(SETTLE).await;
            value
        }
    };
    let mut first = flights.start(1, work(Ok(7)));
    let mut second = flights.start(1, work(Ok(8)));
    assert_eq!(first.wait().await, Some(Ok(7)));
    assert_eq!(second.wait().await, Some(Ok(7)));
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    let mut failed = flights.start(2, work(Err("no".to_owned())));
    assert_eq!(failed.wait().await, Some(Err("no".to_owned())));
    tokio::task::yield_now().await;
    assert!(flights.get(&2).is_none());
    let mut retried = flights.start(2, work(Ok(9)));
    assert_eq!(retried.wait().await, Some(Ok(9)));
    assert_eq!(runs.load(Ordering::SeqCst), 3);
    let mut cancelled = flights.start(3, std::future::pending());
    flights.cancel(&3);
    assert_eq!(cancelled.wait().await, None);
}

#[tokio::test]
async fn flights_evict_only_finished_entries() {
    let flights: Flights<u32, u32, String> = Flights::new(2);
    let mut done = flights.start(1, async { Ok(1) });
    assert_eq!(done.wait().await, Some(Ok(1)));
    let running = flights.start(2, std::future::pending());
    let _third = flights.start(3, std::future::pending());
    assert_eq!(flights.len(), 2);
    assert!(flights.get(&1).is_none());
    let _fourth = flights.start(4, std::future::pending());
    assert_eq!(flights.len(), 3);
    assert_eq!(running.peek(), None);
}

#[tokio::test]
async fn flights_evict_the_least_recently_used_entry() {
    let flights: Flights<u32, u32, String> = Flights::new(2);
    for key in [1, 2] {
        let mut flight = flights.start(key, async move { Ok(key) });
        assert_eq!(flight.wait().await, Some(Ok(key)));
    }
    assert!(flights.get(&1).is_some());
    let mut third = flights.start(3, async { Ok(3) });
    assert_eq!(third.wait().await, Some(Ok(3)));
    assert!(flights.get(&1).is_some());
    assert!(flights.get(&2).is_none());
}

#[tokio::test]
async fn renew_replaces_only_a_stale_value() {
    let flights: Flights<u32, u32, String> = Flights::new(4);
    let mut first = flights.start(1, async { Ok(1) });
    assert_eq!(first.wait().await, Some(Ok(1)));
    let mut kept = flights.renew(1, |value| *value == 1, async { Ok(2) });
    assert_eq!(kept.wait().await, Some(Ok(1)));
    let mut renewed = flights.renew(1, |value| *value == 2, async { Ok(3) });
    assert_eq!(renewed.wait().await, Some(Ok(3)));
    let running = flights.start(2, std::future::pending());
    let joined = flights.renew(2, |_| false, async { Ok(4) });
    assert_eq!(running.peek(), None);
    assert_eq!(joined.peek(), None);
}

#[tokio::test]
async fn put_gives_a_ready_value_at_once_and_keeps_a_good_or_a_running_entry() {
    let flights: Flights<u32, u32, String> = Flights::new(4);
    let mut ready = flights.put(1, |_| true, 1);
    assert_eq!(ready.peek(), Some(Ok(1)));
    assert!(!ready.is_running());
    assert_eq!(ready.wait().await, Some(Ok(1)));
    assert_eq!(
        flights.get(&1).and_then(|flight| flight.peek()),
        Some(Ok(1))
    );
    let kept = flights.put(1, |value| *value == 1, 2);
    assert_eq!(kept.peek(), Some(Ok(1)));
    let replaced = flights.put(1, |value| *value == 2, 3);
    assert_eq!(replaced.peek(), Some(Ok(3)));
    assert_eq!(
        flights.get(&1).and_then(|flight| flight.peek()),
        Some(Ok(3))
    );
    let mut joined = flights.renew(1, |value| *value == 3, async { Ok(4) });
    assert_eq!(joined.wait().await, Some(Ok(3)));
    let running = flights.start(2, std::future::pending());
    let beside = flights.put(2, |_| false, 5);
    assert_eq!(beside.peek(), None);
    assert!(running.is_running());
    assert_eq!(flights.len(), 2);
}

#[tokio::test]
async fn a_panicked_flight_runs_again() {
    let flights: Flights<u32, u32, String> = Flights::new(2);
    let mut broken = flights.start(1, async { panic!("the work failed") });
    assert_eq!(broken.wait().await, None);
    let mut retried = flights.start(1, async { Ok(5) });
    assert_eq!(retried.wait().await, Some(Ok(5)));
}

#[tokio::test]
async fn cancel_running_stops_only_an_unfinished_flight() {
    let flights: Flights<u32, u32, String> = Flights::new(2);
    let mut done = flights.start(1, async { Ok(5) });
    assert_eq!(done.wait().await, Some(Ok(5)));
    flights.cancel_running(&1);
    assert_eq!(
        flights.get(&1).and_then(|flight| flight.peek()),
        Some(Ok(5))
    );
    let mut running = flights.start(2, std::future::pending());
    flights.cancel_running(&2);
    assert!(flights.get(&2).is_none());
    assert_eq!(running.wait().await, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prefetched_tail_keeps_the_head_feed() {
    let data = pattern(FILE_BYTES);
    let upstream = Arc::new(Memory {
        data: data.clone(),
        slow_from: Some((9_700, SLOW_TAIL)),
        ..Memory::default()
    });
    let spans = Arc::new(Spans::new(SPAN_BUDGET));
    let stop = Stop::new();
    let mut probe = reader(&upstream, &spans, &stop)
        .recording()
        .prefetching(300);
    let expected = data.clone();
    tokio::task::spawn_blocking(move || {
        let mut head = vec![0; 1_500];
        probe.read_exact(&mut head).expect("the head");
        assert_eq!(head, expected[..1_500]);
        probe.seek(SeekFrom::End(-300)).expect("a seek");
        let mut index = Vec::new();
        probe.read_to_end(&mut index).expect("the index");
        assert_eq!(index, expected[9_700..]);
        probe.seek(SeekFrom::Start(1_500)).expect("a seek");
        let mut more = vec![0; 1_000];
        probe.read_exact(&mut more).expect("more of the head");
        assert_eq!(more, expected[1_500..2_500]);
    })
    .await
    .expect("the probe");
    let starts: Vec<u64> = upstream
        .requests()
        .iter()
        .map(|&(start, _)| start)
        .collect();
    assert_eq!(starts.iter().filter(|&&start| start == 9_700).count(), 1);
    assert!(starts.iter().all(|&start| start == 0 || start == 9_700));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_ends_the_wait_for_the_tail() {
    let upstream = Arc::new(Memory {
        data: pattern(FILE_BYTES),
        slow_from: Some((9_700, STALLED_TAIL)),
        ..Memory::default()
    });
    let spans = Arc::new(Spans::new(SPAN_BUDGET));
    let stop = Stop::new();
    let mut probe = reader(&upstream, &spans, &stop)
        .recording()
        .prefetching(300);
    let stopper = Arc::clone(&stop);
    tokio::spawn(async move {
        tokio::time::sleep(SETTLE).await;
        stopper.stop();
    });
    let started = std::time::Instant::now();
    let read = tokio::task::spawn_blocking(move || {
        probe.seek(SeekFrom::End(-300)).expect("a seek");
        let mut index = Vec::new();
        probe.read_to_end(&mut index)
    })
    .await
    .expect("the probe");
    assert!(read.is_err());
    assert!(started.elapsed() < STALLED_TAIL / 2);
}

#[test]
fn a_small_file_has_no_tail_prefetch() {
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let upstream = Memory::new(pattern(FILE_BYTES));
    let spans = Arc::new(Spans::new(SPAN_BUDGET));
    let _reader = Reader::new(
        Arc::clone(&upstream),
        Arc::clone(&spans),
        Stop::new(),
        runtime.handle().clone(),
    )
    .prefetching(FILE_BYTES as u64 / 2 + 1);
    runtime.block_on(async { tokio::time::sleep(SETTLE).await });
    assert!(upstream.requests().is_empty());
}

#[test]
fn a_reader_works_on_a_plain_thread() {
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let data = pattern(FILE_BYTES);
    let upstream = Memory::new(data.clone());
    let spans = Arc::new(Spans::new(SPAN_BUDGET));
    let mut reader = Reader::new(upstream, spans, Stop::new(), runtime.handle().clone());
    let read = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).map(|_| bytes)
    })
    .join()
    .expect("the thread");
    assert_eq!(read.expect("the bytes"), data);
}

struct Hiccup {
    failed: AtomicBool,
}

impl Upstream for Hiccup {
    fn size(&self) -> u64 {
        FILE_BYTES as u64
    }

    async fn fetch(&self, sink: &mut Sink, end: u64) -> Result<(), Error> {
        if !self.failed.swap(true, Ordering::SeqCst) {
            return Err(Error::Dead("a missing range".to_owned()));
        }
        let data = pattern(FILE_BYTES);
        while sink.offset() < end {
            let at = usize::try_from(sink.offset()).expect("an offset");
            let stop = (at + CHUNK_BYTES).min(usize::try_from(end).expect("an end"));
            sink.push(data.slice(at..stop)).await?;
        }
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_good_read_clears_the_cause_of_an_earlier_error() {
    let cause = Arc::new(Cause::default());
    let upstream = Arc::new(Hiccup {
        failed: AtomicBool::new(false),
    });
    let mut reader = Reader::new(
        upstream,
        Arc::new(Spans::new(SPAN_BUDGET)),
        Stop::new(),
        Handle::current(),
    )
    .reporting(Arc::clone(&cause));
    let read = tokio::task::spawn_blocking(move || {
        let mut buffer = [0; CHUNK_BYTES];
        let first = reader.read(&mut buffer).is_err();
        let failed = cause.take().map(|error| error.fault());
        cause.record(&Error::Dead("a missing range".to_owned()));
        let second = reader.read(&mut buffer).is_ok();
        (first, failed, second, cause.take().is_none())
    })
    .await
    .expect("the reads");
    assert_eq!(read, (true, Some(Fault::Dead), true, true));
}

struct Broken;

impl Upstream for Broken {
    fn size(&self) -> u64 {
        FILE_BYTES as u64
    }

    async fn fetch(&self, sink: &mut Sink, _: u64) -> Result<(), Error> {
        sink.push(pattern(CHUNK_BYTES)).await?;
        Err(Error::Upstream("gone".to_owned()))
    }
}

async fn poll_feed(feed: &mut Feed) -> Option<Result<Bytes, Error>> {
    std::future::poll_fn(|context| {
        futures_core::Stream::poll_next(std::pin::Pin::new(&mut *feed), context)
    })
    .await
}

#[tokio::test]
async fn a_feed_ends_after_its_first_error() {
    let failures = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&failures);
    let mut feed = Feed::start(Arc::new(Broken), None, 0, FILE_BYTES as u64, LARGE_WINDOW)
        .on_failure(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        });
    assert!(matches!(poll_feed(&mut feed).await, Some(Ok(_))));
    assert!(matches!(
        poll_feed(&mut feed).await,
        Some(Err(Error::Upstream(_)))
    ));
    assert!(poll_feed(&mut feed).await.is_none());
    assert!(poll_feed(&mut feed).await.is_none());
    assert!(feed.recv().await.is_none());
    assert_eq!(failures.load(Ordering::SeqCst), 1);
}

#[test]
fn a_timeline_reports_each_step() {
    let timeline = Timeline::new();
    std::thread::sleep(Duration::from_millis(5));
    assert!(timeline.mark("resolve") >= Duration::from_millis(5));
    timeline.mark("probe");
    let steps = timeline.steps();
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].0, "resolve");
    let report = timeline.to_string();
    assert!(report.starts_with("resolve "), "{report}");
    assert!(report.contains(" ms, probe "), "{report}");
    assert!(report.contains("total "), "{report}");
}

#[test]
fn the_next_episode_preloads_near_the_end() {
    let minutes = |count: u64| Duration::from_secs(count * 60);
    assert!(!near_end(minutes(10), minutes(45)));
    assert!(near_end(minutes(42), minutes(45)));
    assert!(near_end(minutes(110), minutes(120)));
    assert!(!near_end(minutes(100), minutes(120)));
    assert!(!near_end(minutes(1), Duration::ZERO));
}

struct Counter {
    next: usize,
    last: usize,
    made: Arc<AtomicUsize>,
}

impl SegmentSource for Counter {
    fn next_segment(&mut self) -> Result<Option<Segment>, Error> {
        if self.next > self.last {
            return Ok(None);
        }
        let index = self.next;
        self.next += 1;
        self.made.fetch_add(1, Ordering::SeqCst);
        Ok(Some(Segment {
            index,
            data: Bytes::from(index.to_string()),
        }))
    }
}

fn counter(first: usize, last: usize) -> (Counter, Arc<AtomicUsize>) {
    let made = Arc::new(AtomicUsize::new(0));
    let counter = Counter {
        next: first,
        last,
        made: Arc::clone(&made),
    };
    (counter, made)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transcode_stays_a_few_segments_ahead() {
    let transcoders = Transcoders::new(2, 3);
    let (segments, made) = counter(5, 40);
    let stop = Stop::new();
    let seen = Arc::new(Mutex::new(None));
    let kept = Arc::clone(&seen);
    let mut transcode = transcoders
        .start(
            move |own: Arc<Stop>| {
                *kept.lock().expect("the stop") = Some(own);
                Ok(segments)
            },
            5,
            Arc::clone(&stop),
        )
        .await
        .expect("a transcode");
    tokio::time::sleep(SETTLE).await;
    assert!(made.load(Ordering::SeqCst) <= 4, "{made:?}");
    let ready = |index: usize| {
        Lookup::Ready(Segment {
            index,
            data: Bytes::from(index.to_string()),
        })
    };
    assert_eq!(transcode.segment(5).await, Ok(ready(5)));
    assert_eq!(transcode.segment(7).await, Ok(ready(7)));
    assert_eq!(transcode.segment(7).await, Ok(ready(7)));
    assert_eq!(transcode.segment(6).await, Ok(ready(6)));
    assert_eq!(transcode.segment(5).await, Ok(Lookup::Restart));
    assert_eq!(transcode.segment(30).await, Ok(Lookup::Restart));
    assert_eq!(transcoders.available(), 1);
    drop(transcode);
    assert!(!stop.is_stopped());
    let own = seen.lock().expect("the stop").clone().expect("a stop");
    assert!(own.is_stopped());
    tokio::time::sleep(SETTLE).await;
    assert_eq!(transcoders.available(), 2);
    assert!(made.load(Ordering::SeqCst) < 36, "{made:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transcode_reports_the_end_and_waits_for_a_free_slot() {
    let transcoders = Transcoders::new(1, 2);
    let (segments, _) = counter(0, 10);
    let long = transcoders
        .start(move |_| Ok(segments), 0, Stop::new())
        .await
        .expect("a transcode");
    let (waiting, _) = counter(0, 1);
    let blocked = tokio::time::timeout(
        SETTLE,
        transcoders.start(move |_| Ok(waiting), 0, Stop::new()),
    )
    .await;
    assert!(blocked.is_err());
    let (next, _) = counter(0, 1);
    let mut short = tokio::time::timeout(
        SETTLE * 10,
        transcoders.replace(long, move |_| Ok(next), 0, Stop::new()),
    )
    .await
    .expect("a free slot")
    .expect("a transcode");
    assert!(matches!(short.segment(1).await, Ok(Lookup::Ready(_))));
    assert_eq!(short.segment(2).await, Ok(Lookup::End));
    let stop = Stop::new();
    stop.stop();
    let (stopped, _) = counter(0, 1);
    let refused = Transcoders::new(1, 1)
        .start(move |_| Ok(stopped), 0, stop)
        .await;
    assert_eq!(refused.map(|_| ()), Err(Error::Stopped));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_skipped_segment_does_not_restart_forever() {
    let transcoders = Transcoders::new(1, 4);
    let (mut segments, _) = counter(3, 10);
    segments.next = 4;
    let parent = Stop::new();
    let mut transcode = transcoders
        .start(move |_| Ok(segments), 3, Arc::clone(&parent))
        .await
        .expect("a transcode");
    assert_eq!(transcode.segment(3).await, Ok(Lookup::Skipped));
    assert!(matches!(transcode.segment(5).await, Ok(Lookup::Ready(_))));
    parent.stop();
    assert_eq!(transcode.segment(6).await, Err(Error::Stopped));
    let failing = transcoders
        .replace(
            transcode,
            |_| Err::<Counter, _>(Error::Media("no input".to_owned())),
            0,
            Stop::new(),
        )
        .await;
    let mut failing = failing.expect("a transcode");
    assert_eq!(
        failing.segment(0).await,
        Err(Error::Media("no input".to_owned()))
    );
}

const CLIP: &[u8] = include_bytes!("../tests/data/clip.mkv");
const CLIP_KEYFRAMES: usize = 30;
const CLIP_SECONDS: u64 = 30;

fn probe(reader: Reader<Memory>, stop: &Stop) -> (Option<Duration>, usize) {
    let demuxer = crabby_media::open(reader, stop.flag()).expect("a demuxer");
    (demuxer.info().duration, demuxer.keyframes().len())
}

#[tokio::test(flavor = "multi_thread")]
async fn ffmpeg_probes_through_the_reader_and_reopens_from_memory() {
    let upstream = Memory::new(Bytes::from_static(CLIP));
    let spans = Arc::new(Spans::new(LARGE_WINDOW));
    let stop = Stop::new();
    let first = reader(&upstream, &spans, &stop).recording();
    let shared = Arc::clone(&stop);
    let (duration, keyframes) = tokio::task::spawn_blocking(move || probe(first, &shared))
        .await
        .expect("the probe");
    assert_eq!(keyframes, CLIP_KEYFRAMES);
    assert_eq!(
        duration.map(|duration| duration.as_secs()),
        Some(CLIP_SECONDS)
    );
    let fetched = upstream.requests().len();
    assert!(fetched > 0);
    let again = reader(&upstream, &spans, &stop);
    let shared = Arc::clone(&stop);
    let (_, keyframes) = tokio::task::spawn_blocking(move || probe(again, &shared))
        .await
        .expect("the second probe");
    assert_eq!(keyframes, CLIP_KEYFRAMES);
    assert_eq!(upstream.requests().len(), fetched);
}

#[test]
fn errors_name_the_release_faults() {
    let lost: Error = crabby_usenet::Error::Missing.into();
    assert_eq!(lost.fault(), Fault::Dead);
    let slow: Error = crabby_usenet::Error::Timeout.into();
    assert_eq!(slow.fault(), Fault::Passing);
    assert_eq!(Error::Stopped.fault(), Fault::Ignored);
    assert_eq!(Error::Truncated.fault(), Fault::Passing);
    let cause = Cause::default();
    cause.record(&Error::Stopped);
    assert_eq!(cause.take(), None);
    cause.record(&lost);
    assert_eq!(cause.take(), Some(lost));
    assert_eq!(cause.take(), None);
}

const LAG_PIECE: usize = 64 * 1024;
const LAG_PART: u64 = 2 * MEBIBYTE;
const LAG_PARALLEL: usize = 3;
const LAG_FILE: usize = 6 * 1024 * 1024;
const SLOW_PIECE_DELAY: Duration = Duration::from_millis(500);
const EVEN_PIECE_DELAY: Duration = Duration::from_millis(250);
const NO_DELAY: Duration = Duration::ZERO;
const LATE_HEAD: Duration = Duration::from_secs(6);
const LONG_STALL: Duration = Duration::from_secs(5);
const LATE_RESCUE: Duration = Duration::from_secs(2);
const PIECES_BEFORE_A_FAILURE: usize = 6;
const RESCUED_IN: Duration = Duration::from_secs(4);
const WAIT_FOR_A_RESCUE: Duration = Duration::from_secs(3);
const LAST_PIECE_OF_A_PART: usize = 31;
const PIECES_BEFORE_THE_STALL: usize = 16;
const RESCUE_PIECES_BEFORE_A_FAILURE: usize = 4;
const LONG_PART: u64 = 4 * MEBIBYTE;
const QUICK_PIECE_DELAY: Duration = Duration::from_millis(50);

#[derive(Clone, Copy)]
struct Lag {
    part: u64,
    head: Duration,
    peers: Duration,
    rescue: Duration,
    head_starts_after: Duration,
    rescue_starts_after: Duration,
    head_stall: Option<(usize, Duration)>,
    peer_stall: Option<(usize, Duration)>,
    head_fails_after: Option<usize>,
    peers_record: bool,
    busy_rescues: usize,
    failing_rescue: bool,
    longer_rescue: bool,
    rescue_fails_after: Option<usize>,
    rescues: bool,
}

const SLOW_HEAD: Lag = Lag {
    part: LAG_PART,
    head: SLOW_PIECE_DELAY,
    peers: NO_DELAY,
    rescue: NO_DELAY,
    head_starts_after: Duration::ZERO,
    rescue_starts_after: Duration::ZERO,
    head_stall: None,
    peer_stall: None,
    head_fails_after: None,
    peers_record: true,
    busy_rescues: 0,
    failing_rescue: false,
    longer_rescue: false,
    rescue_fails_after: None,
    rescues: true,
};

#[derive(Default)]
struct LagLog {
    rescues: Mutex<Vec<u64>>,
    originals: Mutex<Vec<(u64, Arc<Progress>)>>,
    rescued: Mutex<Vec<Arc<Progress>>>,
    busy_left: AtomicUsize,
    started: AtomicUsize,
    ended: AtomicUsize,
}

struct Alive(Arc<LagLog>);

impl Alive {
    fn new(log: &Arc<LagLog>) -> Self {
        log.started.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(log))
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        self.0.ended.fetch_add(1, Ordering::SeqCst);
    }
}

struct Lagging {
    lag: Lag,
    log: Arc<LagLog>,
    lanes: Lanes,
}

struct Pacing {
    delay: Duration,
    record: bool,
    stall: Option<(usize, Duration)>,
    fails_after: Option<usize>,
}

async fn trickle(pieces: &Pieces, data: Bytes, trickle: Pacing) -> Result<(), Error> {
    for (index, start) in (0..data.len()).step_by(LAG_PIECE).enumerate() {
        if trickle.fails_after == Some(index) {
            return Err(Error::Upstream("the test connection broke".to_owned()));
        }
        if let Some((after, pause)) = trickle.stall
            && after == index
        {
            tokio::time::sleep(pause).await;
        }
        tokio::time::sleep(trickle.delay).await;
        let piece = data.slice(start..(start + LAG_PIECE).min(data.len()));
        if trickle.record {
            pieces.progress().record(piece.len() as u64);
        }
        pieces.send(piece).map_err(|_| Error::Stopped)?;
    }
    Ok(())
}

fn lag_data(at: u64, length: usize) -> Bytes {
    let at = usize::try_from(at).expect("an offset");
    pattern(LAG_FILE).slice(at..(at + length).min(LAG_FILE))
}

impl Upstream for Lagging {
    fn size(&self) -> u64 {
        LAG_FILE as u64
    }

    async fn fetch(&self, sink: &mut Sink, end: u64) -> Result<(), Error> {
        let lag = self.lag;
        let rescue = |at: u64, length: usize, pieces: Pieces| {
            let log = Arc::clone(&self.log);
            async move {
                let _alive = Alive::new(&log);
                log.rescues.lock().expect("the rescues").push(at);
                log.rescued
                    .lock()
                    .expect("the rescues")
                    .push(Arc::clone(pieces.progress()));
                let busy = log
                    .busy_left
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                        left.checked_sub(1)
                    })
                    .is_ok();
                if busy {
                    pieces.progress().mark_busy();
                    return Ok(());
                }
                if lag.failing_rescue {
                    return Err(Error::Upstream("the test rescue broke".to_owned()));
                }
                tokio::time::sleep(lag.rescue_starts_after).await;
                if lag.longer_rescue {
                    let longer = lag_data(at, length + 1);
                    pieces.progress().record(longer.len() as u64);
                    return pieces.send(longer).map_err(|_| Error::Stopped);
                }
                let plan = Pacing {
                    delay: lag.rescue,
                    record: true,
                    stall: None,
                    fails_after: lag.rescue_fails_after,
                };
                trickle(&pieces, lag_data(at, length), plan).await
            }
        };
        ordered(
            sink,
            end,
            LAG_PARALLEL,
            |at, _| Ok(at + lag.part),
            |at, length, pieces| {
                let log = Arc::clone(&self.log);
                drop(line_up(&self.lanes, pieces.progress()));
                async move {
                    let _alive = Alive::new(&log);
                    log.originals
                        .lock()
                        .expect("the originals")
                        .push((at, Arc::clone(pieces.progress())));
                    let head = at == 0;
                    if head {
                        tokio::time::sleep(lag.head_starts_after).await;
                    }
                    let plan = Pacing {
                        delay: if head { lag.head } else { lag.peers },
                        record: head || lag.peers_record,
                        stall: if head { lag.head_stall } else { lag.peer_stall },
                        fails_after: lag.head_fails_after.filter(|_| head),
                    };
                    trickle(&pieces, lag_data(at, length), plan).await
                }
            },
            lag.rescues.then_some(&rescue),
        )
        .await
    }
}

fn lagging(lag: Lag) -> (Arc<Lagging>, Arc<LagLog>) {
    let log = Arc::new(LagLog::default());
    log.busy_left.store(lag.busy_rescues, Ordering::SeqCst);
    let upstream = Arc::new(Lagging {
        lag,
        log: Arc::clone(&log),
        lanes: Lanes::new(Persona::Browser, SINGLE_LANE).expect("make the lanes"),
    });
    (upstream, log)
}

fn lag_feed(upstream: &Arc<Lagging>) -> Feed {
    let file = LAG_FILE as u64;
    Feed::start(Arc::clone(upstream), None, 0, file, file)
}

async fn run_lagging(lag: Lag) -> (Arc<LagLog>, Duration) {
    let (upstream, log) = lagging(lag);
    let began = tokio::time::Instant::now();
    let chunks = collect(lag_feed(&upstream)).await.expect("the chunks");
    assert_eq!(chunks.concat(), pattern(LAG_FILE));
    (log, began.elapsed())
}

fn rescues(log: &LagLog) -> Vec<u64> {
    log.rescues.lock().expect("the rescues").clone()
}

fn head_original(log: &LagLog) -> Arc<Progress> {
    log.originals
        .lock()
        .expect("the originals")
        .iter()
        .find(|(at, _)| *at == 0)
        .map(|(_, progress)| Arc::clone(progress))
        .expect("the head part")
}

#[tokio::test(start_paused = true)]
async fn a_head_part_far_behind_finished_peers_is_rescued_on_another_lane() {
    let (log, took) = run_lagging(SLOW_HEAD).await;
    let rescued = rescues(&log);
    assert_eq!(rescued.len(), 1, "{rescued:?}");
    assert!(rescued[0] > 0 && rescued[0] < LAG_PART, "{rescued:?}");
    assert!(
        took < RESCUED_IN,
        "the slow head part held the feed for {took:?}"
    );
    assert!(head_original(&log).is_retired());
}

#[tokio::test(start_paused = true)]
async fn evenly_slow_parts_are_not_rescued_when_the_head_started_late() {
    let lag = Lag {
        head: EVEN_PIECE_DELAY,
        peers: EVEN_PIECE_DELAY,
        head_starts_after: LATE_HEAD,
        ..SLOW_HEAD
    };
    let (log, _) = run_lagging(lag).await;
    assert_eq!(rescues(&log), Vec::<u64>::new());
}

#[tokio::test(start_paused = true)]
async fn a_long_stall_of_evenly_slow_parts_is_not_rescued() {
    let lag = Lag {
        head: EVEN_PIECE_DELAY,
        peers: EVEN_PIECE_DELAY,
        head_stall: Some((PIECES_BEFORE_THE_STALL, LONG_STALL)),
        ..SLOW_HEAD
    };
    let (log, _) = run_lagging(lag).await;
    assert_eq!(rescues(&log), Vec::<u64>::new());
}

#[tokio::test(start_paused = true)]
async fn fast_peers_that_have_not_finished_are_no_reason_for_a_rescue() {
    let lag = Lag {
        peer_stall: Some((LAST_PIECE_OF_A_PART, LONG_STALL * 4)),
        ..SLOW_HEAD
    };
    let (log, _) = run_lagging(lag).await;
    assert_eq!(rescues(&log), Vec::<u64>::new());
}

#[tokio::test(start_paused = true)]
async fn peers_that_only_followed_other_reads_are_no_reason_for_a_rescue() {
    let lag = Lag {
        peers_record: false,
        ..SLOW_HEAD
    };
    let (log, _) = run_lagging(lag).await;
    assert_eq!(rescues(&log), Vec::<u64>::new());
}

#[tokio::test(start_paused = true)]
async fn a_short_rest_of_a_slow_head_part_is_not_rescued() {
    let lag = Lag {
        part: MEBIBYTE,
        ..SLOW_HEAD
    };
    let (log, _) = run_lagging(lag).await;
    assert_eq!(rescues(&log), Vec::<u64>::new());
}

#[tokio::test(start_paused = true)]
async fn feeds_without_a_rescue_never_ask_for_one() {
    let lag = Lag {
        rescues: false,
        ..SLOW_HEAD
    };
    let (log, _) = run_lagging(lag).await;
    assert_eq!(rescues(&log), Vec::<u64>::new());
}

#[tokio::test(start_paused = true)]
async fn a_rescue_without_a_free_lane_is_asked_again_later() {
    let lag = Lag {
        busy_rescues: 1,
        ..SLOW_HEAD
    };
    let (log, took) = run_lagging(lag).await;
    assert_eq!(rescues(&log).len(), 2);
    assert!(
        took < RESCUED_IN,
        "the slow head part held the feed for {took:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_rescue_slower_than_the_original_is_dropped_without_a_retire() {
    let lag = Lag {
        rescue: SLOW_PIECE_DELAY * 4,
        ..SLOW_HEAD
    };
    let (log, _) = run_lagging(lag).await;
    assert_eq!(rescues(&log).len(), 1);
    assert!(!head_original(&log).is_retired());
    let rescued = log.rescued.lock().expect("the rescues")[0].clone();
    assert!(!rescued.is_retired(), "a rescue that lost was retired");
}

#[tokio::test(start_paused = true)]
async fn a_failed_rescue_leaves_the_original_to_finish() {
    let lag = Lag {
        failing_rescue: true,
        ..SLOW_HEAD
    };
    let (log, _) = run_lagging(lag).await;
    assert_eq!(rescues(&log).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_rescue_with_more_bytes_than_asked_is_ignored() {
    let lag = Lag {
        longer_rescue: true,
        ..SLOW_HEAD
    };
    let (log, _) = run_lagging(lag).await;
    assert_eq!(rescues(&log).len(), 1);
    assert!(!head_original(&log).is_retired());
}

#[tokio::test(start_paused = true)]
async fn a_rescue_finishes_the_part_when_the_original_fails() {
    let lag = Lag {
        rescue_starts_after: LATE_RESCUE,
        head_fails_after: Some(PIECES_BEFORE_A_FAILURE),
        ..SLOW_HEAD
    };
    let (log, _) = run_lagging(lag).await;
    assert_eq!(rescues(&log).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_rescue_that_fails_after_it_overtook_the_original_is_read_again() {
    let lag = Lag {
        rescue_fails_after: Some(RESCUE_PIECES_BEFORE_A_FAILURE),
        ..SLOW_HEAD
    };
    let (log, took) = run_lagging(lag).await;
    assert_eq!(rescues(&log).len(), 1);
    assert!(head_original(&log).is_retired());
    let read_again = log
        .originals
        .lock()
        .expect("the originals")
        .iter()
        .find(|(at, _)| *at > 0 && *at < LAG_PART)
        .map(|(_, progress)| progress.rank());
    let Some(rank) = read_again else {
        panic!("the rest of the head part was not read again");
    };
    assert_eq!(
        rank,
        head_original(&log).rank(),
        "the read-again of the head part lost the head's place in line"
    );
    assert!(
        took < RESCUED_IN,
        "the slow head part held the feed for {took:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_head_part_that_ends_within_two_seconds_is_not_rescued() {
    let lag = Lag {
        part: LONG_PART,
        head: QUICK_PIECE_DELAY,
        ..SLOW_HEAD
    };
    let (log, _) = run_lagging(lag).await;
    assert_eq!(rescues(&log), Vec::<u64>::new());
}

#[tokio::test(start_paused = true)]
async fn dropping_a_feed_during_a_rescue_stops_both_reads() {
    let lag = Lag {
        rescue: SLOW_PIECE_DELAY * 4,
        ..SLOW_HEAD
    };
    let (upstream, log) = lagging(lag);
    let mut feed = lag_feed(&upstream);
    let first = feed.recv().await.expect("a chunk").expect("no error");
    drop(first);
    tokio::time::sleep(WAIT_FOR_A_RESCUE).await;
    assert_eq!(rescues(&log).len(), 1);
    drop(feed);
    tokio::time::sleep(SETTLE).await;
    let started = log.started.load(Ordering::SeqCst);
    let ended = log.ended.load(Ordering::SeqCst);
    assert_eq!(started, ended, "{started} reads started, {ended} ended");
}

const SINGLE_LANE: usize = 1;
const CDN_TEST_URL: &str = "https://cdn.invalid/file";
const CDN_TEST_PART: usize = 1024;

fn cdn_for_line_tests() -> (Arc<Lanes>, Cdn) {
    let lanes = Arc::new(Lanes::new(Persona::Browser, SINGLE_LANE).expect("make the lanes"));
    let cdn = Cdn::new(Arc::clone(&lanes), CDN_TEST_URL, LAG_FILE as u64);
    (lanes, cdn)
}

fn unread_pieces() -> Pieces {
    let (sender, _) = tokio::sync::mpsc::unbounded_channel();
    Pieces::new(sender)
}

#[tokio::test]
async fn a_playback_part_lines_up_for_a_lane_when_it_is_made_not_when_it_runs() {
    let (lanes, cdn) = cdn_for_line_tests();
    let part = cdn
        .clone()
        .part(0, CDN_TEST_PART, unread_pieces(), Priority::Playback);
    assert_eq!(lanes.turns_in_line(), 1);
    drop(part);
    assert_eq!(lanes.turns_in_line(), 0);
    let background = cdn.part(0, CDN_TEST_PART, unread_pieces(), Priority::Background);
    assert_eq!(lanes.turns_in_line(), 0);
    drop(background);
}

#[tokio::test]
async fn a_part_with_a_kept_rank_lines_up_at_that_rank() {
    let (lanes, cdn) = cdn_for_line_tests();
    let rank = lanes.line_up().rank();
    let _later = lanes.line_up();
    let pieces = unread_pieces();
    pieces.progress().keep_rank(rank);
    let _part = cdn.part(0, CDN_TEST_PART, pieces, Priority::Playback);
    assert_eq!(lanes.lowest_rank_in_line(), Some(rank));
}

const LARGE_SEGMENT_BYTES: usize = 1_000_000;
const MANY_SEGMENTS_AHEAD: usize = 8;

struct Large {
    next: usize,
    made: Arc<AtomicUsize>,
}

impl SegmentSource for Large {
    fn next_segment(&mut self) -> Result<Option<Segment>, Error> {
        let index = self.next;
        self.next += 1;
        self.made.fetch_add(1, Ordering::SeqCst);
        Ok(Some(Segment {
            index,
            data: Bytes::from(vec![0; LARGE_SEGMENT_BYTES]),
        }))
    }
}

async fn large_transcode(bytes_ahead: usize) -> (Transcode, Arc<AtomicUsize>) {
    let made = Arc::new(AtomicUsize::new(0));
    let source = Large {
        next: 0,
        made: Arc::clone(&made),
    };
    let transcode = Transcoders::new(1, MANY_SEGMENTS_AHEAD)
        .with_bytes_ahead(bytes_ahead)
        .start(move |_| Ok(source), 0, Stop::new())
        .await
        .expect("a transcode");
    (transcode, made)
}

#[tokio::test(flavor = "multi_thread")]
async fn large_segments_are_made_ahead_only_up_to_the_byte_budget() {
    let (mut transcode, made) = large_transcode(TWO_AND_A_HALF_SEGMENTS).await;
    settled_count(&made, 2).await;
    assert!(matches!(transcode.segment(0).await, Ok(Lookup::Ready(_))));
    settled_count(&made, 3).await;
}

const TWO_AND_A_HALF_SEGMENTS: usize = LARGE_SEGMENT_BYTES * 5 / 2;

async fn settled_count(made: &AtomicUsize, expected: usize) {
    let reached = tokio::time::timeout(SEGMENT_WAIT, async {
        while made.load(Ordering::SeqCst) < expected {
            tokio::time::sleep(POLL).await;
        }
    })
    .await;
    assert!(reached.is_ok(), "{} made", made.load(Ordering::SeqCst));
    tokio::time::sleep(SETTLE).await;
    assert_eq!(made.load(Ordering::SeqCst), expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_segment_larger_than_the_byte_budget_still_passes() {
    let (mut transcode, made) = large_transcode(LARGE_SEGMENT_BYTES / 2).await;
    settled_count(&made, 1).await;
    assert!(matches!(transcode.segment(0).await, Ok(Lookup::Ready(_))));
    let next = tokio::time::timeout(SEGMENT_WAIT, transcode.segment(1)).await;
    assert!(matches!(next, Ok(Ok(Lookup::Ready(_)))));
}

const SEGMENT_WAIT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(10);
