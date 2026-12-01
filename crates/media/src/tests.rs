use std::io::{Cursor, Read, Seek, SeekFrom};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use crate::synthetic::{AudioTrack, Spec, SubtitleTrack, VideoTrack, build};
use crate::*;

const FONT: &[u8] = b"synthetic font bytes";
const LONG_CLIP_FRAMES: i64 = 600;
const HEADER_SHARE_DIVISOR: u64 = 4;
const HEADER_ATTACHMENT_INDEX: usize = 2;
const LONGER_CLIP_FRAMES: i64 = 2 * LONG_CLIP_FRAMES;
const KNOWN_FONT_TYPE: &str = "application/x-truetype-font";
const UNKNOWN_FONT_TYPE: &str = "font/ttf";

struct Counted {
    inner: Cursor<Vec<u8>>,
    read: Arc<AtomicU64>,
}

impl Read for Counted {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.read.fetch_add(count as u64, Ordering::Relaxed);
        Ok(count)
    }
}

impl Seek for Counted {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(position)
    }
}

fn counted(bytes: Vec<u8>) -> (Counted, Arc<AtomicU64>) {
    let read = Arc::new(AtomicU64::new(0));
    let reader = Counted {
        inner: Cursor::new(bytes),
        read: Arc::clone(&read),
    };
    (reader, read)
}

#[test]
fn a_header_open_gives_the_attachments_without_a_probe_read() {
    let spec = Spec {
        video: VideoTrack {
            frames: LONG_CLIP_FRAMES,
            ..Spec::h264().video
        },
        attachment: Some(("font.ttf", "font/ttf", FONT.to_vec())),
        ..Spec::h264()
    };
    let bytes = build(&spec);
    let (reader, probed) = counted(bytes.clone());
    let full = open(reader, Arc::new(AtomicBool::new(false))).expect("a demuxer");
    let (reader, read) = counted(bytes);
    let header = open_header(reader, Arc::new(AtomicBool::new(false))).expect("a demuxer");
    let probed = probed.load(Ordering::Relaxed);
    let read = read.load(Ordering::Relaxed);
    assert!(
        read < probed / HEADER_SHARE_DIVISOR,
        "the header open read {read} bytes, the full open read {probed} bytes"
    );
    assert_eq!(header.attachments(), full.attachments());
    assert_eq!(
        header.attachment(HEADER_ATTACHMENT_INDEX).as_deref(),
        Some(FONT)
    );
}

fn read_by_open(mime_type: &'static str) -> (u64, MediaInfo, Option<Vec<u8>>) {
    let spec = Spec {
        video: VideoTrack {
            frames: LONGER_CLIP_FRAMES,
            ..Spec::h264().video
        },
        audio: Vec::new(),
        subtitles: Vec::new(),
        attachment: Some(("font.ttf", mime_type, FONT.to_vec())),
        ..Spec::h264()
    };
    let (reader, probed) = counted(build(&spec));
    let demuxer = open(reader, Arc::new(AtomicBool::new(false))).expect("a demuxer");
    let info = demuxer.info();
    let index = info
        .streams
        .iter()
        .find(|stream| matches!(stream.kind, Kind::Attachment(_)))
        .expect("an attachment")
        .index;
    let attachment = demuxer.attachment(index);
    (probed.load(Ordering::Relaxed), info, attachment)
}

#[test]
fn an_attachment_of_an_unknown_type_does_not_extend_the_probe() {
    let (known, known_info, _) = read_by_open(KNOWN_FONT_TYPE);
    let (unknown, info, attachment) = read_by_open(UNKNOWN_FONT_TYPE);
    assert!(
        unknown <= known,
        "the open read {unknown} bytes, and {known} bytes for a known type"
    );
    let stream = info
        .streams
        .iter()
        .find(|stream| matches!(stream.kind, Kind::Attachment(_)))
        .expect("an attachment");
    assert_eq!(stream.codec, "none");
    assert_ne!(known_info.streams[stream.index].codec, "none");
    assert_eq!(attachment.as_deref(), Some(FONT));
}

fn probe(bytes: Vec<u8>) -> (Demuxer, MediaInfo) {
    let demuxer = open(Cursor::new(bytes), Arc::new(AtomicBool::new(false))).expect("a demuxer");
    let info = demuxer.info();
    (demuxer, info)
}

fn video(info: &MediaInfo) -> &Video {
    info.streams
        .iter()
        .find_map(|stream| match &stream.kind {
            Kind::Video(video) => Some(video),
            _ => None,
        })
        .expect("a video stream")
}

#[test]
fn a_matroska_file_gives_its_streams_chapters_and_attachments() {
    let spec = Spec {
        audio: vec![
            AudioTrack {
                language: "jpn",
                default: true,
            },
            AudioTrack {
                language: "eng",
                default: false,
            },
        ],
        subtitles: vec![SubtitleTrack {
            language: "eng",
            title: "Signs",
            forced: true,
            lines: vec![(0, 900, "Hello"), (1000, 1800, "World")],
        }],
        chapters: vec![(0, 1000, "Opening"), (1000, 2000, "Episode")],
        attachment: Some(("font.ttf", "font/ttf", FONT.to_vec())),
        ..Spec::h264()
    };
    let (demuxer, info) = probe(build(&spec));
    assert!(info.format.contains("matroska"), "{}", info.format);
    let duration = info.duration.expect("a duration");
    assert!(
        duration > Duration::from_millis(1800) && duration < Duration::from_millis(2300),
        "{duration:?}"
    );
    assert_eq!(info.streams.len(), 5);
    let first = &info.streams[0];
    assert_eq!(first.codec, "h264");
    assert!(first.profile.is_some());
    let picture = video(&info);
    assert_eq!((picture.width, picture.height), (320, 240));
    assert_eq!(picture.bit_depth, Some(8));
    assert_eq!(picture.pixel_format.as_deref(), Some("yuv420p"));
    assert_eq!(picture.range, Range::Sdr);
    assert!(!picture.interlaced);
    let frame_rate = picture.frame_rate.expect("a frame rate");
    assert!((frame_rate - 25.0).abs() < 0.01, "{frame_rate}");
    let audio = &info.streams[1];
    assert_eq!(audio.codec, "aac");
    assert_eq!(audio.language.as_deref(), Some("jpn"));
    assert!(audio.default);
    let Kind::Audio(sound) = &audio.kind else {
        panic!("expected audio, got {:?}", audio.kind);
    };
    assert_eq!(sound.channels, 2);
    assert_eq!(sound.sample_rate, 48_000);
    assert_eq!(sound.layout.as_deref(), Some("stereo"));
    assert_eq!(info.streams[2].language.as_deref(), Some("eng"));
    assert!(!info.streams[2].default);
    let subtitle = &info.streams[3];
    assert_eq!(subtitle.codec, "subrip");
    assert_eq!(
        subtitle.kind,
        Kind::Subtitle(Subtitle {
            text: true,
            reads: Some(2)
        })
    );
    assert!(subtitle.forced);
    assert_eq!(subtitle.title.as_deref(), Some("Signs"));
    let attachment = &info.streams[4];
    assert_eq!(
        attachment.kind,
        Kind::Attachment(Attachment {
            file_name: Some("font.ttf".to_owned()),
            mime_type: Some("font/ttf".to_owned()),
            size: FONT.len(),
        })
    );
    assert_eq!(demuxer.attachment(4).as_deref(), Some(FONT));
    assert_eq!(demuxer.attachment(1), None);
    let attachments = demuxer.attachments();
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments.get(&4).map(|data| &data[..]), Some(FONT));
    let titles: Vec<_> = info
        .chapters
        .iter()
        .map(|chapter| (chapter.start, chapter.end, chapter.title.as_deref()))
        .collect();
    assert_eq!(
        titles,
        vec![
            (Duration::ZERO, Duration::from_secs(1), Some("Opening")),
            (
                Duration::from_secs(1),
                Duration::from_secs(2),
                Some("Episode")
            ),
        ]
    );
}

#[test]
fn an_mp4_file_probes() {
    let spec = Spec {
        format: "mp4",
        ..Spec::h264()
    };
    let (_, info) = probe(build(&spec));
    assert!(info.format.contains("mp4"), "{}", info.format);
    assert_eq!(info.streams.len(), 2);
    assert_eq!(info.streams[0].codec, "h264");
}

#[test]
fn hdr_and_dolby_vision_give_the_video_range() {
    let (_, info) = probe(build(&Spec::hevc_hdr(None)));
    let picture = video(&info);
    assert_eq!(info.streams[0].codec, "hevc");
    assert_eq!(picture.bit_depth, Some(10));
    assert_eq!(picture.color_transfer.as_deref(), Some("smpte2084"));
    assert_eq!(picture.color_primaries.as_deref(), Some("bt2020"));
    assert_eq!(picture.range, Range::Hdr10);
    assert!(picture.range.is_hdr());
    let profile_eight = Dovi {
        profile: 8,
        level: 6,
        rpu: true,
        enhancement_layer: false,
        base_layer: true,
        compatibility: 1,
    };
    let (_, info) = probe(build(&Spec::hevc_hdr(Some(profile_eight))));
    let picture = video(&info);
    assert_eq!(picture.dovi, Some(profile_eight));
    assert_eq!(picture.range, Range::DoviWithHdr10);
    let profile_five = Dovi {
        profile: 5,
        compatibility: 0,
        ..profile_eight
    };
    let (_, info) = probe(build(&Spec::hevc_hdr(Some(profile_five))));
    assert_eq!(video(&info).range, Range::Dovi);
}

#[test]
fn garbage_and_cancelled_input_fail() {
    let garbage = open(
        Cursor::new(vec![7u8; 4096]),
        Arc::new(AtomicBool::new(false)),
    );
    assert!(garbage.is_err());
    let cancelled = open(
        Cursor::new(build(&Spec::h264())),
        Arc::new(AtomicBool::new(true)),
    );
    assert_eq!(cancelled.err(), Some(Error::Cancelled));
}

#[test]
fn a_probed_file_gives_default_tracks_and_a_decision() {
    let spec = Spec {
        audio: vec![
            AudioTrack {
                language: "eng",
                default: true,
            },
            AudioTrack {
                language: "jpn",
                default: false,
            },
        ],
        subtitles: vec![
            SubtitleTrack {
                language: "eng",
                title: "Signs",
                forced: true,
                lines: vec![(0, 900, "Sign")],
            },
            SubtitleTrack {
                language: "eng",
                title: "Dialogue",
                forced: false,
                lines: vec![(0, 900, "Hello"), (1000, 1800, "World")],
            },
        ],
        ..Spec::h264()
    };
    let (_, info) = probe(build(&spec));
    let tracks = default_tracks(
        &info,
        &Preference {
            language: crabby_config::Language::En,
            anime: true,
            anime_audio: crabby_config::AnimeAudio::Sub,
            original_language: Some("ja"),
        },
    );
    assert_eq!((tracks.audio, tracks.subtitle), (Some(2), Some(4)));
    let profile = crate::choice_tests::browser();
    let request = Request {
        audio: tracks.audio,
        subtitle: tracks.subtitle,
        ..Request::new(&profile)
    };
    let decision = decide(&info, &request).expect("playable");
    assert_eq!(decision.method, Method::DirectStream, "{decision:?}");
    assert!(decision.reasons.contains(&Reason::ContainerNotSupported));
    assert!(
        decision
            .reasons
            .contains(&Reason::SecondaryAudioNotSupported)
    );
    let delivery = decision.subtitle.expect("a delivery");
    assert_eq!(
        (delivery.index, delivery.method, delivery.format.as_str()),
        (4, DeliveryMethod::External, "vtt")
    );
}
