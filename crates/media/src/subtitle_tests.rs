use std::io::{Cursor, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crabby_config::Encoder;
use ffmpeg_next as ffmpeg;

use crate::ffi::testing;
use crate::synthetic::{ImageTrack, ScriptTrack, Spec, SubtitleTrack, build};
use crate::*;

const HEADER: &str = "[Script Info]\nScriptType: v4.00+\nPlayResX: 320\nPlayResY: 240\n\n\
     [V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, \
     OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, \
     Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
     Style: Default,DejaVu Sans,96,&H00FFFFFF,&H00FFFFFF,&H00FFFFFF,&H00000000,1,0,0,0,100,\
     100,0,0,1,4,0,5,0,0,0,1\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, \
     MarginR, MarginV, Effect, Text\n";
const SIGN: &str = "0,Default,,0,0,0,,{\\an5}HHH";
const CANVAS: (i32, i32) = (320, 240);
const BOX: [i32; 4] = [100, 80, 120, 80];
const INNER: [usize; 4] = [120, 100, 80, 40];
const SAMPLED_FRAME: usize = 20;
const LONG_CLIP_FRAMES: i64 = 150;
const STOPPED_CLIP_FRAMES: i64 = 1200;
const SCRIPT_EVENTS: u64 = 400;
const MIN_EVENT_GAP_MS: u64 = 1_000;
const MAX_EVENT_GAP_MS: u64 = 6_000;
const BD_DELAY_MICROS: i64 = 1_010_000;
const SHARED_EVENT_STEP: usize = 3;
const NOISE_EVENTS: usize = 1_500;
const NOISE_SEED: u64 = 0x2545_f491_4f6c_dd1d;
const SMALL_DELAY_MICROS: i64 = 20_000;
const CUE_LINES: [(i64, i64); 3] = [(1_000, 1_900), (2_500, 3_200), (4_000, 4_600)];
const PERIOD_MS: u64 = 1_010;
const PERIODIC_EVENTS: u64 = 400;
const SIGN_EVENTS: usize = 4_000;
const SHARED_DIALOGUE: usize = 300;
const BACKGROUND_REFERENCE: usize = 2_000;
const INDEXED_READ_LIMIT: u64 = 16 * 1024;
const EVENTS_IN_CLUSTERS: i64 = 6;
const EVENT_SPACING_MS: i64 = 1000;
const EVENT_LENGTH_MS: i64 = 500;
const INDEX_REQUESTS: usize = 5;
const BLOCK_ROUND: usize = 5;
const CLUSTER_ID: [u8; 4] = [0x1F, 0x43, 0xB6, 0x75];
const SEGMENT_ID: [u8; 4] = [0x18, 0x53, 0x80, 0x67];
const SIMPLE_BLOCK_ID: u8 = 0xA3;
const BLOCK_GROUP_ID: u8 = 0xA0;
const BLOCK_ID: u8 = 0xA1;
const UNKNOWN_SIZE: u8 = 0xFF;
const WIDEST_SIZE_BYTES: usize = 8;
const VINT_MARKER: u8 = 0x80;
const KEYFRAME_FLAGS: u8 = 0x80;
const FAKE_TEXT: u8 = b'X';
const SCRIPT_INDEX: usize = 3;
const EBML_EIGHT_BYTE_SIZE: u8 = 0x01;
const WHITE_LUMA: f64 = 235.0;
const LUMA_TOLERANCE: f64 = 5.0;
static NO_STOP: AtomicBool = AtomicBool::new(false);

fn demuxer(bytes: Vec<u8>) -> Demuxer {
    open(Cursor::new(bytes), Arc::new(AtomicBool::new(false))).expect("a demuxer")
}

fn text(bytes: &bytes::Bytes) -> &str {
    std::str::from_utf8(bytes).expect("UTF-8 text")
}

fn dialogue() -> Spec {
    Spec {
        subtitles: vec![SubtitleTrack {
            language: "eng",
            title: "",
            forced: false,
            lines: vec![(0, 900, "Hello <i>there</i>"), (1000, 1800, "World")],
        }],
        ..Spec::h264()
    }
}

#[test]
fn text_subtitles_convert_to_each_format() {
    let mut source = demuxer(build(&dialogue()));
    let script = read_text(&mut source, 2, &NO_STOP).expect("a script");
    assert_eq!(script.cues.len(), 2);
    assert!(script.header.contains("[Events]"), "{}", script.header);
    assert_eq!(
        text(&render(&script, TextFormat::Vtt, Duration::ZERO)),
        "WEBVTT\n\n00:00:00.000 --> 00:00:00.900\nHello <i>there</i>\n\n\
         00:00:01.000 --> 00:00:01.800\nWorld\n\n"
    );
    assert_eq!(
        text(&render(&script, TextFormat::Srt, Duration::from_secs(1))),
        "1\n00:00:00,000 --> 00:00:00,800\nWorld\n\n"
    );
    let ass = render(&script, TextFormat::Ass, Duration::ZERO);
    assert!(
        text(&ass).contains(
            "Dialogue: 0,0:00:00.00,0:00:00.90,Default,,0,0,0,,Hello {\\i1}there{\\i0}\n"
        ),
        "{}",
        text(&ass)
    );
    assert_eq!(TextFormat::from_name("WebVTT"), Some(TextFormat::Vtt));
    assert_eq!(TextFormat::from_name("subrip"), Some(TextFormat::Srt));
    assert_eq!(TextFormat::from_name("pgssub"), None);
}

#[test]
fn repeated_karaoke_lines_merge_into_one_cue() {
    let cue = |start: u64, end: u64, event: &str| Cue {
        start: Duration::from_millis(start),
        end: Duration::from_millis(end),
        event: event.to_owned(),
    };
    let script = Script {
        header: String::new(),
        cues: vec![
            cue(0, 300, "0,Default,,0,0,0,,{\\k30}Ka{\\k20}ra"),
            cue(0, 300, "1,Default,,0,0,0,,{\\1c&H00FFFF&}Kara"),
            cue(300, 500, "0,Default,,0,0,0,,{\\k30}Ka{\\k20}ra"),
            cue(520, 900, "0,Default,,0,0,0,,Kara"),
            cue(600, 800, "0,Default,,0,0,0,,Other"),
            cue(2000, 2500, "0,Default,,0,0,0,,Kara"),
        ],
    };
    assert_eq!(
        text(&render(&script, TextFormat::Vtt, Duration::ZERO)),
        "WEBVTT\n\n00:00:00.000 --> 00:00:00.900\nKara\n\n\
         00:00:00.600 --> 00:00:00.800\nOther\n\n\
         00:00:02.000 --> 00:00:02.500\nKara\n\n"
    );
}

#[test]
fn a_bad_subtitle_packet_is_skipped() {
    let spec = Spec {
        images: vec![ImageTrack {
            codec: ffmpeg::codec::Id::SUBRIP,
            extradata: Vec::new(),
            packets: vec![
                (0, 900, b"caf\xe9".to_vec()),
                (1000, 1800, b"World".to_vec()),
            ],
        }],
        ..Spec::h264()
    };
    let mut source = demuxer(build(&spec));
    let script = read_text(&mut source, 2, &NO_STOP).expect("a script");
    assert_eq!(script.cues.len(), 1);
    assert!(
        script.cues[0].event.ends_with(",World"),
        "{:?}",
        script.cues
    );
}

#[test]
fn ass_markup_becomes_plain_text() {
    let cue = |start: u64, event: &str| Cue {
        start: Duration::from_secs(start),
        end: Duration::from_secs(start + 1),
        event: event.to_owned(),
    };
    let script = Script {
        header: String::new(),
        cues: vec![
            cue(
                0,
                "0,Default,,0,0,0,,{\\bord2\\blur3\\i1}Hi{\\i0} & <you>\\N{\\p1}m 0 0 l 9 0{\\p0}next",
            ),
            cue(1, "0,Sign,,0,0,0,,{\\p1}m 0 0 l 100 0 100 100{\\p0}"),
            cue(2, "0,Default,,0,0,0,,{\\b1}open\\hbold"),
            cue(3, "0,Default,,0,0,0,,{\\i1}{\\i0}"),
            cue(4, "0,Default,,0,0,0,,first\\N\\N second"),
            cue(5, "0,Default,,0,0,0,,<3"),
            cue(6, "0,Default,,0,0,0,,{\\i1}it{\\r}plain"),
        ],
    };
    assert_eq!(
        text(&render(&script, TextFormat::Vtt, Duration::ZERO)),
        "WEBVTT\n\n00:00:00.000 --> 00:00:01.000\n<i>Hi</i> &amp; &lt;you&gt;\nnext\n\n\
         00:00:02.000 --> 00:00:03.000\n<b>open bold</b>\n\n\
         00:00:04.000 --> 00:00:05.000\nfirst\nsecond\n\n\
         00:00:05.000 --> 00:00:06.000\n&lt;3\n\n\
         00:00:06.000 --> 00:00:07.000\n<i>it</i>plain\n\n"
    );
    assert_eq!(
        text(&render(&script, TextFormat::Srt, Duration::ZERO)),
        "1\n00:00:00,000 --> 00:00:01,000\n<i>Hi</i> & <you>\nnext\n\n\
         2\n00:00:02,000 --> 00:00:03,000\n<b>open bold</b>\n\n\
         3\n00:00:04,000 --> 00:00:05,000\nfirst\nsecond\n\n\
         4\n00:00:05,000 --> 00:00:06,000\n<3\n\n\
         5\n00:00:06,000 --> 00:00:07,000\n<i>it</i>plain\n\n"
    );
    let ass = render(&script, TextFormat::Ass, Duration::ZERO);
    assert!(text(&ass).starts_with("[Script Info]"));
    assert!(text(&ass).contains("[Events]\nFormat: Layer, Start, End,"));
    assert!(text(&ass).contains("Dialogue: 0,0:00:01.00,0:00:02.00,Sign,"));
}

#[test]
fn a_layered_sign_is_shown_once_as_plain_text() {
    let cue = |start: u64, event: &str| Cue {
        start: Duration::from_secs(start),
        end: Duration::from_secs(start + 2),
        event: event.to_owned(),
    };
    let script = Script {
        header: String::new(),
        cues: vec![
            cue(
                0,
                "0,Sign,,0,0,0,,{\\bord2\\blur5\\c&H000000&}Pharmacy\\NJapan",
            ),
            cue(0, "1,Sign,,0,0,0,,{\\fad(500,300)}Pharmacy\\NJapan"),
            cue(0, "0,Default,,0,0,0,,The target heads south."),
            cue(1, "0,Sign,,0,0,0,,Pharmacy\\NJapan"),
        ],
    };
    assert_eq!(
        text(&render(&script, TextFormat::Srt, Duration::ZERO)),
        "1\n00:00:00,000 --> 00:00:03,000\nPharmacy\nJapan\n\n\
         2\n00:00:00,000 --> 00:00:02,000\nThe target heads south.\n\n"
    );
    assert_eq!(
        text(&render(&script, TextFormat::Vtt, Duration::from_secs(1))),
        "WEBVTT\n\n00:00:00.000 --> 00:00:02.000\nPharmacy\nJapan\n\n\
         00:00:00.000 --> 00:00:01.000\nThe target heads south.\n\n"
    );
    let json: serde_json::Value =
        serde_json::from_slice(&render(&script, TextFormat::Json, Duration::ZERO)).expect("JSON");
    assert_eq!(json["TrackEvents"].as_array().map(Vec::len), Some(2));
    let ass = render(&script, TextFormat::Ass, Duration::ZERO);
    assert_eq!(text(&ass).matches("Pharmacy\\NJapan").count(), 3);
}

#[test]
fn ass_scripts_keep_their_header_and_events() {
    let spec = Spec {
        scripts: vec![ScriptTrack {
            header: HEADER,
            events: vec![(0, 2000, SIGN)],
        }],
        ..Spec::h264()
    };
    let mut source = demuxer(build(&spec));
    let script = read_text(&mut source, 2, &NO_STOP).expect("a script");
    assert!(script.header.contains("Style: Default,DejaVu Sans"));
    let ass = render(&script, TextFormat::Ass, Duration::ZERO);
    assert!(
        text(&ass).contains("Dialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,{\\an5}HHH\n"),
        "{}",
        text(&ass)
    );
}

#[test]
fn pgs_tracks_extract_to_sup_files() {
    const END_SEGMENT: [u8; 3] = [0x80, 0, 0];
    const PTS_HERTZ: u32 = 90_000;
    let spec = Spec {
        images: vec![ImageTrack {
            codec: ffmpeg::codec::Id::HDMV_PGS_SUBTITLE,
            extradata: Vec::new(),
            packets: vec![(500, 1500, END_SEGMENT.to_vec())],
        }],
        ..dialogue()
    };
    let bytes = build(&spec);
    let sup = extract_sup(&mut demuxer(bytes.clone()), 3, &NO_STOP).expect("a .sup file");
    assert_eq!(&sup[..2], b"PG");
    let pts = u32::from_be_bytes(sup[2..6].try_into().expect("four bytes"));
    assert_eq!(pts, PTS_HERTZ / 2);
    assert_eq!(&sup[10..], END_SEGMENT);
    assert_eq!(
        extract_sup(&mut demuxer(bytes.clone()), 2, &NO_STOP),
        Err(Error::Unsupported("a .sup file of this image subtitle"))
    );
    assert_eq!(
        read_text(&mut demuxer(bytes.clone()), 3, &NO_STOP).err(),
        Some(Error::Unsupported("a text conversion of an image subtitle"))
    );
    assert_eq!(
        read_text(&mut demuxer(bytes), 0, &NO_STOP).err(),
        Some(Error::NoStreams)
    );
}

fn scratch(name: &str) -> PathBuf {
    let directory =
        std::env::temp_dir().join(format!("crabby-media-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    directory
}

#[test]
fn fonts_are_written_with_safe_names() {
    const FONT: &[u8] = b"font bytes";
    let spec = Spec {
        attachment: Some((
            "../../escape.TTF",
            "application/octet-stream",
            FONT.to_vec(),
        )),
        ..Spec::h264()
    };
    let source = demuxer(build(&spec));
    let info = source.info();
    let directory = scratch("fonts");
    assert_eq!(write_fonts(&source, &info, &directory), Ok(1));
    assert_eq!(
        std::fs::read(directory.join("2.ttf")).expect("a font"),
        FONT
    );
    assert_eq!(
        std::fs::read_dir(&directory).expect("a directory").count(),
        1
    );
    std::fs::remove_dir_all(&directory).expect("a removed directory");
    let attachment = |name: Option<&str>, mime: Option<&str>| Attachment {
        file_name: name.map(str::to_owned),
        mime_type: mime.map(str::to_owned),
        size: 0,
    };
    assert_eq!(
        font_extension(&attachment(Some("a.OTF"), None)),
        Some("otf")
    );
    assert_eq!(
        font_extension(&attachment(None, Some("application/x-truetype-font"))),
        Some("ttf")
    );
    assert_eq!(
        font_extension(&attachment(Some("cover.jpg"), Some("image/jpeg"))),
        None
    );
}

fn burn_plan() -> Output {
    Output {
        segments: Segments::Ts,
        video: VideoPlan::Encode(VideoEncode {
            codec: VideoCodec::H264,
            width: 320,
            height: 240,
            bit_rate: 2_000_000,
            max_level: None,
            max_frame_rate: None,
            tone_map: false,
        }),
        audio: None,
        segment_seconds: 1,
        min_segments: 1,
        break_on_non_key_frames: false,
    }
}

fn transcode(bytes: &[u8], burn: Option<Burn>) -> Vec<u8> {
    let source = demuxer(bytes.to_vec());
    let info = source.info();
    let output = burn_plan();
    let mut session = Session::start(
        source,
        &info,
        Plan {
            output: &output,
            starts: &[Duration::ZERO],
            first: 0,
            encoder: Encoder::Software,
            burn,
            cancel: Arc::new(AtomicBool::new(false)),
        },
    )
    .expect("a session");
    let mut out = Vec::new();
    while let Some(segment) = session.next_segment().expect("a segment") {
        out.extend_from_slice(&segment.data);
    }
    out
}

fn mean_luma(bytes: Vec<u8>, region: [usize; 4]) -> f64 {
    lumas(bytes, region, &[SAMPLED_FRAME])[0]
}

fn lumas(bytes: Vec<u8>, region: [usize; 4], frames: &[usize]) -> Vec<f64> {
    let mut source = demuxer(bytes);
    let input = source.input();
    let stream = input
        .streams()
        .best(ffmpeg::media::Type::Video)
        .expect("a video stream");
    let index = stream.index();
    let mut decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
        .expect("a context")
        .decoder()
        .video()
        .expect("a decoder");
    let mut frame = ffmpeg::frame::Video::empty();
    let mut decoded = 0;
    let mut found = Vec::new();
    let mut packets = Vec::new();
    loop {
        let mut packet = ffmpeg::Packet::empty();
        if packet.read(source.input()).is_err() {
            break;
        }
        if packet.stream() == index {
            packets.push(packet);
        }
    }
    let [x, y, width, height] = region;
    for packet in packets {
        decoder.send_packet(&packet).expect("a packet");
        while decoder.receive_frame(&mut frame).is_ok() {
            decoded += 1;
            if frames.contains(&decoded) {
                let stride = frame.stride(0);
                let data = frame.data(0);
                let total: u64 = (y..y + height)
                    .flat_map(|row| (x..x + width).map(move |column| row * stride + column))
                    .map(|at| u64::from(data[at]))
                    .sum();
                found.push(total as f64 / (width * height) as f64);
                if found.len() == frames.len() {
                    return found;
                }
            }
        }
    }
    panic!("only {decoded} frames");
}

#[test]
fn text_subtitles_burn_into_the_video() {
    let spec = Spec {
        scripts: vec![ScriptTrack {
            header: HEADER,
            events: vec![(0, 2000, SIGN)],
        }],
        attachment: Some(("cover.jpg", "image/jpeg", b"not a font".to_vec())),
        ..Spec::h264()
    };
    let bytes = build(&spec);
    let directory = scratch("text");
    let burned = transcode(
        &bytes,
        Some(Burn {
            stream: 2,
            directory: directory.clone(),
        }),
    );
    let plain = transcode(&bytes, None);
    let script = std::fs::read_to_string(directory.join("subtitle.ass")).expect("a script");
    assert!(script.contains("{\\an5}HHH"), "{script}");
    assert_eq!(
        std::fs::read_dir(directory.join("fonts"))
            .expect("a directory")
            .count(),
        0
    );
    std::fs::remove_dir_all(&directory).expect("a removed directory");
    let region = [100, 80, 120, 80];
    let lit = mean_luma(burned, region);
    let dark = mean_luma(plain, region);
    assert!(lit > dark + 40.0, "burned {lit}, plain {dark}");
}

#[test]
fn image_subtitles_burn_into_the_video() {
    let (extradata, packet) = testing::dvd_subtitle(CANVAS, BOX);
    let spec = Spec {
        images: vec![ImageTrack {
            codec: ffmpeg::codec::Id::DVD_SUBTITLE,
            extradata,
            packets: vec![(0, 2000, packet)],
        }],
        ..Spec::h264()
    };
    let bytes = build(&spec);
    let burned = transcode(
        &bytes,
        Some(Burn {
            stream: 2,
            directory: scratch("image"),
        }),
    );
    let lit = mean_luma(burned, INNER);
    assert!(lit > 200.0, "burned {lit}");
}

#[test]
fn burn_in_needs_an_encode_and_a_plain_directory() {
    let bytes = build(&dialogue());
    let attempt = |output: Output, directory: &str| {
        let source = demuxer(bytes.clone());
        let info = source.info();
        Session::start(
            source,
            &info,
            Plan {
                output: &output,
                starts: &[Duration::ZERO],
                first: 0,
                encoder: Encoder::Software,
                burn: Some(Burn {
                    stream: 2,
                    directory: PathBuf::from(directory),
                }),
                cancel: Arc::new(AtomicBool::new(false)),
            },
        )
        .err()
    };
    let copy = Output {
        video: VideoPlan::Copy,
        ..burn_plan()
    };
    assert_eq!(
        attempt(copy, "/tmp/plain"),
        Some(Error::Unsupported("a burn-in without a video encode"))
    );
    assert_eq!(
        attempt(burn_plan(), "/tmp/with:colon"),
        Some(Error::Unsupported(
            "a subtitle directory with special characters"
        ))
    );
}

fn long(spec: Spec) -> Spec {
    Spec {
        video: crate::synthetic::VideoTrack {
            frames: LONG_CLIP_FRAMES,
            ..spec.video.clone()
        },
        ..spec
    }
}

#[test]
fn later_text_subtitles_are_read_ahead_of_the_video() {
    let spec = long(Spec {
        scripts: vec![ScriptTrack {
            header: HEADER,
            events: vec![(0, 1000, SIGN), (4000, 5000, SIGN)],
        }],
        ..Spec::h264()
    });
    let bytes = build(&spec);
    let directory = scratch("later-text");
    let burned = transcode(
        &bytes,
        Some(Burn {
            stream: 2,
            directory: directory.clone(),
        }),
    );
    std::fs::remove_dir_all(&directory).expect("a removed directory");
    let plain = transcode(&bytes, None);
    let frames = [12, 62, 112];
    let region = [100, 80, 120, 80];
    let burned = lumas(burned, region, &frames);
    let plain = lumas(plain, region, &frames);
    assert!(burned[0] > plain[0] + 40.0, "{burned:?} {plain:?}");
    assert!((burned[1] - plain[1]).abs() < 10.0, "{burned:?} {plain:?}");
    assert!(burned[2] > plain[2] + 40.0, "{burned:?} {plain:?}");
}

#[test]
fn later_image_subtitles_appear_and_clear_on_time() {
    let (extradata, packet) = testing::dvd_subtitle(CANVAS, BOX);
    let spec = long(Spec {
        images: vec![ImageTrack {
            codec: ffmpeg::codec::Id::DVD_SUBTITLE,
            extradata,
            packets: vec![(0, 1000, packet.clone()), (4000, 5000, packet)],
        }],
        ..Spec::h264()
    });
    let bytes = build(&spec);
    let burned = transcode(
        &bytes,
        Some(Burn {
            stream: 2,
            directory: scratch("later-image"),
        }),
    );
    let frames = [12, 62, 112, 140];
    let burned = lumas(burned, INNER, &frames);
    let plain = lumas(transcode(&bytes, None), INNER, &frames);
    let white = |luma: f64| (luma - WHITE_LUMA).abs() < LUMA_TOLERANCE;
    let unchanged = |position: usize| (burned[position] - plain[position]).abs() < LUMA_TOLERANCE;
    assert!(white(burned[0]) && white(burned[2]), "{burned:?} {plain:?}");
    assert!(unchanged(1) && unchanged(3), "{burned:?} {plain:?}");
}

fn served(
    file: &bytes::Bytes,
    requested: &mut Vec<Range<u64>>,
    ranges: &[Range<u64>],
) -> Vec<bytes::Bytes> {
    requested.extend(ranges.iter().cloned());
    ranges
        .iter()
        .map(|range| {
            let end = usize::try_from(range.end).expect("a small file");
            let start = usize::try_from(range.start).expect("a small file");
            file.slice(start..end)
        })
        .collect()
}

#[test]
fn an_indexed_read_gives_the_same_script_as_a_full_read() {
    let spec = long(Spec {
        subtitles: dialogue().subtitles,
        scripts: vec![ScriptTrack {
            header: HEADER,
            events: vec![(0, 1000, SIGN), (4000, 5000, SIGN)],
        }],
        ..Spec::h264()
    });
    let file = bytes::Bytes::from(build(&spec));
    let size = u64::try_from(file.len()).expect("a size");
    for index in [2, 3] {
        let full = read_text(&mut demuxer(file.to_vec()), index, &NO_STOP).expect("a full read");
        let mut requested = Vec::new();
        let mut fetch = |ranges: &[Range<u64>]| Ok(served(&file, &mut requested, ranges));
        let indexed = read_text_indexed(
            &mut demuxer(file.to_vec()),
            index,
            size,
            &mut fetch,
            &NO_STOP,
        )
        .expect("an indexed read");
        let Indexed::Read(indexed) = indexed else {
            panic!("a usable index for {index}");
        };
        assert_eq!(indexed.header, full.header, "{index}");
        assert_eq!(indexed.cues, full.cues, "{index}");
        assert!(!indexed.cues.is_empty(), "{index}");
        let (head, rest) = requested.split_first().expect("a head request");
        assert_eq!(head.start, 0);
        let later: u64 = rest.iter().map(|range| range.end - range.start).sum();
        assert!(later < INDEXED_READ_LIMIT, "{index} {requested:?}");
    }
}

fn ebml(id: u32, body: &[u8]) -> Vec<u8> {
    let id = id.to_be_bytes();
    let first = id
        .iter()
        .position(|byte| *byte != 0)
        .unwrap_or(id.len() - 1);
    let mut element = id[first..].to_vec();
    element.push(EBML_EIGHT_BYTE_SIZE);
    element.extend_from_slice(&u64::try_from(body.len()).expect("a size").to_be_bytes()[1..]);
    element.extend_from_slice(body);
    element
}

fn frames_tag(uid: u8, frames: &str) -> Vec<u8> {
    use crate::indexed::{
        FRAMES_TAG, SIMPLE_TAG, TAG, TAG_NAME, TAG_STRING, TAG_TRACK_UID, TARGETS,
    };
    let targets = ebml(TARGETS, &ebml(TAG_TRACK_UID, &[uid]));
    let simple = [
        ebml(TAG_NAME, FRAMES_TAG),
        ebml(TAG_STRING, frames.as_bytes()),
    ]
    .concat();
    ebml(TAG, &[targets, ebml(SIMPLE_TAG, &simple)].concat())
}

#[test]
fn the_listed_frame_count_belongs_to_the_track() {
    let tags = [frames_tag(1, "500"), frames_tag(2, "240")].concat();
    assert_eq!(crate::indexed::listed_frames(&tags, 2), Some(240));
    assert_eq!(crate::indexed::listed_frames(&tags, 1), Some(500));
    assert_eq!(crate::indexed::listed_frames(&tags, 3), None);
}

fn spaced_events() -> Vec<(i64, i64, &'static str)> {
    (0..EVENTS_IN_CLUSTERS)
        .map(|second| {
            let start = second * EVENT_SPACING_MS;
            (start, start + EVENT_LENGTH_MS, SIGN)
        })
        .collect()
}

fn spaced_file(events: &[(i64, i64, &'static str)]) -> bytes::Bytes {
    let spec = long(Spec {
        subtitles: dialogue().subtitles,
        scripts: vec![ScriptTrack {
            header: HEADER,
            events: events.to_vec(),
        }],
        ..Spec::h264()
    });
    bytes::Bytes::from(build(&spec))
}

#[test]
fn an_indexed_read_needs_about_one_request_per_event() {
    let events = spaced_events();
    let file = spaced_file(&events);
    let size = u64::try_from(file.len()).expect("a size");
    let index = 3;
    let full = read_text(&mut demuxer(file.to_vec()), index, &NO_STOP).expect("a full read");
    let mut requested = Vec::new();
    let mut fetch = |ranges: &[Range<u64>]| Ok(served(&file, &mut requested, ranges));
    let indexed = read_text_indexed(
        &mut demuxer(file.to_vec()),
        index,
        size,
        &mut fetch,
        &NO_STOP,
    )
    .expect("an indexed read");
    let Indexed::Read(indexed) = indexed else {
        panic!("a usable index");
    };
    assert_eq!(indexed.cues, full.cues);
    assert_eq!(indexed.cues.len(), events.len());
    assert!(
        requested.len() <= events.len() + INDEX_REQUESTS,
        "{} requests: {requested:?}",
        requested.len()
    );
}

#[test]
fn an_indexed_read_finds_blocks_that_are_not_where_it_guessed() {
    let events = spaced_events();
    let file = spaced_file(&events);
    let size = u64::try_from(file.len()).expect("a size");
    let index = 3;
    let full = read_text(&mut demuxer(file.to_vec()), index, &NO_STOP).expect("a full read");
    let mut requested = Vec::new();
    let mut calls = 0;
    let mut fetch = |ranges: &[Range<u64>]| {
        calls += 1;
        let answers = served(&file, &mut requested, ranges);
        if calls != BLOCK_ROUND {
            return Ok(answers);
        }
        Ok(answers
            .iter()
            .map(|answer| bytes::Bytes::from(vec![0_u8; answer.len()]))
            .collect())
    };
    let indexed = read_text_indexed(
        &mut demuxer(file.to_vec()),
        index,
        size,
        &mut fetch,
        &NO_STOP,
    )
    .expect("an indexed read");
    let Indexed::Read(indexed) = indexed else {
        panic!("a usable index");
    };
    assert_eq!(indexed.cues, full.cues);
    assert_eq!(indexed.cues.len(), events.len());
    assert!(
        calls > BLOCK_ROUND,
        "the guessed blocks were never read again"
    );
}

fn vint(data: &[u8], at: usize) -> (u64, usize) {
    let length = data[at].leading_zeros() as usize + 1;
    let first = u64::from(
        data[at]
            & u8::MAX
                .checked_shr(u32::try_from(length).unwrap_or(u32::MAX))
                .unwrap_or(0),
    );
    let value = data[at + 1..at + length]
        .iter()
        .fold(first, |value, byte| (value << 8) | u64::from(*byte));
    (value, length)
}

fn element(data: &[u8], at: usize) -> (&[u8], usize, usize) {
    let id_length = data[at].leading_zeros() as usize + 1;
    let (size, size_length) = vint(data, at + id_length);
    let header = id_length + size_length;
    let body = usize::try_from(size).unwrap_or(usize::MAX);
    (&data[at..at + id_length], header, body)
}

struct Cluster {
    at: usize,
    header: usize,
    body: usize,
    block: usize,
}

fn script_clusters(file: &[u8], track: u64) -> Vec<Cluster> {
    let (_, header, body) = element(file, 0);
    let segment = header + body;
    let (id, header, _) = element(file, segment);
    assert_eq!(id, SEGMENT_ID);
    let mut at = segment + header;
    let mut found = Vec::new();
    while at < file.len() {
        let (id, header, body) = element(file, at);
        if id == CLUSTER_ID {
            let content = at + header;
            let mut child = content;
            while child < content + body {
                let (child_id, child_header, child_body) = element(file, child);
                let block = match child_id {
                    [SIMPLE_BLOCK_ID] => Some(child + child_header),
                    [BLOCK_GROUP_ID] => {
                        let inner = child + child_header;
                        let (inner_id, inner_header, _) = element(file, inner);
                        (inner_id == [BLOCK_ID]).then_some(inner + inner_header)
                    }
                    _ => None,
                };
                if block.is_some_and(|block| vint(file, block).0 == track) {
                    found.push(Cluster {
                        at,
                        header,
                        body,
                        block: child - content,
                    });
                    break;
                }
                child += child_header + child_body;
            }
        }
        at += header + body;
    }
    found
}

fn reheader(file: &mut [u8], cluster: &Cluster, size_bytes: usize) {
    let total = cluster.header + cluster.body;
    let header = CLUSTER_ID.len() + size_bytes;
    let kept = total - header;
    let mut rebuilt = CLUSTER_ID.to_vec();
    if size_bytes == 1 {
        rebuilt.push(UNKNOWN_SIZE);
    } else {
        let size = u64::try_from(kept).expect("a size").to_be_bytes();
        let mut size = size[size.len() - size_bytes..].to_vec();
        size[0] |= VINT_MARKER >> (size_bytes - 1);
        rebuilt.extend_from_slice(&size);
    }
    let content = &file[cluster.at + cluster.header..cluster.at + total];
    rebuilt.extend_from_slice(&content[..kept.min(content.len())]);
    rebuilt.resize(total, 0);
    file[cluster.at..cluster.at + total].copy_from_slice(&rebuilt);
}

#[test]
fn an_indexed_read_ignores_a_block_that_only_seems_to_be_at_the_guessed_place() {
    let events = spaced_events();
    let original = spaced_file(&events);
    let size = u64::try_from(original.len()).expect("a size");
    let track = u64::try_from(SCRIPT_INDEX + 1).expect("a track number");
    let clusters = script_clusters(&original, track);
    assert!(clusters.len() >= 3, "{} clusters", clusters.len());
    let (first, rest) = clusters.split_first().expect("a first cluster");
    let (last, middle) = rest.split_last().expect("a last cluster");
    let widened = &middle[0];
    let shortest = CLUSTER_ID.len() + 1;
    let widest = CLUSTER_ID.len() + WIDEST_SIZE_BYTES;
    let shift = widest - shortest;
    assert!(widened.block >= shift);
    assert!(widened.block + widest - widened.header < widened.body);
    let mut file = original.to_vec();
    reheader(&mut file, first, 1);
    reheader(&mut file, last, 1);
    reheader(&mut file, widened, WIDEST_SIZE_BYTES);
    let guessed = widened.at + shortest + widened.block;
    let fake_size = u8::try_from(shift - 2).expect("a small size");
    let fake = [
        SIMPLE_BLOCK_ID,
        VINT_MARKER | fake_size,
        VINT_MARKER | u8::try_from(track).expect("a small track"),
        0,
        0,
        KEYFRAME_FLAGS,
        FAKE_TEXT,
    ];
    assert_eq!(fake.len(), shift);
    file[guessed..guessed + shift].copy_from_slice(&fake);
    let file = bytes::Bytes::from(file);
    let full =
        read_text(&mut demuxer(original.to_vec()), SCRIPT_INDEX, &NO_STOP).expect("a full read");
    let mut requested = Vec::new();
    let mut fetch = |ranges: &[Range<u64>]| Ok(served(&file, &mut requested, ranges));
    let indexed = read_text_indexed(
        &mut demuxer(original.to_vec()),
        SCRIPT_INDEX,
        size,
        &mut fetch,
        &NO_STOP,
    )
    .expect("an indexed read");
    let Indexed::Read(indexed) = indexed else {
        panic!("a usable index");
    };
    assert_eq!(indexed.cues, full.cues);
}

#[test]
fn a_subtitle_file_reads_into_a_script() {
    const SRT: &str = "1\r\n00:00:01,000 --> 00:00:02,500\r\nHello <i>there</i>\r\n\r\n\
                       2\r\n00:00:03,000 --> 00:00:04,000\r\nWorld\r\n";
    const VTT: &str = "WEBVTT\n\n00:00:01.000 --> 00:00:02.500\nHello\n\n\
                       00:00:03.000 --> 00:00:04.000\nWorld\n";
    let ass = format!(
        "{HEADER}Dialogue: 0,0:00:01.00,0:00:02.50,Default,,0,0,0,,Hello\n\
         Dialogue: 0,0:00:03.00,0:00:04.00,Default,,0,0,0,,World\n"
    );
    for source in [SRT.to_owned(), VTT.to_owned(), ass] {
        let script = read_subtitle_text(bytes::Bytes::from(source.clone())).expect("a script");
        assert_eq!(script.cues.len(), 2, "{source}");
        assert_eq!(script.cues[0].start, Duration::from_secs(1), "{source}");
        assert_eq!(script.cues[1].end, Duration::from_secs(4), "{source}");
        let rendered = render(&script, TextFormat::Vtt, Duration::ZERO);
        let vtt = text(&rendered);
        assert!(
            vtt.contains("00:00:03.000 --> 00:00:04.000\nWorld"),
            "{vtt}"
        );
    }
    assert!(read_subtitle_text(bytes::Bytes::from_static(b"<html></html>")).is_err());
}

struct Stopping {
    inner: Cursor<Vec<u8>>,
    armed: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
}

impl Read for Stopping {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.armed.load(Ordering::Relaxed) {
            self.cancel.store(true, Ordering::Relaxed);
            return Err(std::io::Error::other("the reader stopped"));
        }
        self.inner.read(buffer)
    }
}

impl Seek for Stopping {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(position)
    }
}

#[test]
fn a_read_that_fails_after_a_stop_reports_the_stop() {
    let spec = Spec {
        video: crate::synthetic::VideoTrack {
            frames: STOPPED_CLIP_FRAMES,
            ..Spec::h264().video
        },
        subtitles: vec![SubtitleTrack {
            language: "eng",
            title: "",
            forced: false,
            lines: vec![(0, 900, "Hello"), (40_000, 40_900, "World")],
        }],
        ..Spec::h264()
    };
    let armed = Arc::new(AtomicBool::new(false));
    let cancel = Arc::new(AtomicBool::new(false));
    let reader = Stopping {
        inner: Cursor::new(build(&spec)),
        armed: Arc::clone(&armed),
        cancel: Arc::clone(&cancel),
    };
    let mut demuxer = open(reader, Arc::clone(&cancel)).expect("a demuxer");
    let index = demuxer
        .info()
        .streams
        .iter()
        .find(|stream| matches!(stream.kind, Kind::Subtitle(_)))
        .expect("a subtitle")
        .index;
    armed.store(true, Ordering::Relaxed);
    assert_eq!(
        read_text(&mut demuxer, index, &cancel),
        Err(Error::Cancelled)
    );
}

fn event_script(times: impl Iterator<Item = Duration>) -> Script {
    Script {
        header: String::new(),
        cues: times
            .map(|start| Cue {
                start,
                end: start + Duration::from_millis(EVENT_LENGTH_MS.unsigned_abs()),
                event: "0,,Default,,0,0,0,,line".to_owned(),
            })
            .collect(),
    }
}

fn script_times() -> Vec<Duration> {
    let mut state = NOISE_SEED.rotate_left(1);
    let mut at = 0;
    (0..SCRIPT_EVENTS)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            at += MIN_EVENT_GAP_MS + state % (MAX_EVENT_GAP_MS - MIN_EVENT_GAP_MS);
            Duration::from_millis(at)
        })
        .collect()
}

fn noise(count: usize, limit: Duration) -> Vec<Duration> {
    let mut state = NOISE_SEED;
    let limit = u64::try_from(limit.as_millis()).expect("a limit");
    (0..count)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            Duration::from_millis(state % limit)
        })
        .collect()
}

fn moved(time: Duration, micros: i64) -> Duration {
    Duration::from_micros(
        u64::try_from(i64::try_from(time.as_micros()).expect("a time") + micros).expect("a time"),
    )
}

#[test]
fn a_constant_delay_of_shared_lines_is_found_among_other_lines() {
    let times = script_times();
    let limit = *times.last().expect("a time");
    let mut reference: Vec<Duration> = times
        .iter()
        .step_by(SHARED_EVENT_STEP)
        .map(|time| moved(*time, BD_DELAY_MICROS))
        .collect();
    reference.extend(noise(NOISE_EVENTS, limit));
    let script = event_script(times.into_iter());
    assert_eq!(
        alignment(&script, &reference),
        Some(Alignment::shift(BD_DELAY_MICROS))
    );
    let early: Vec<Duration> = script
        .cues
        .iter()
        .map(|cue| moved(cue.start, -BD_DELAY_MICROS))
        .filter(|time| !time.is_zero())
        .collect();
    assert_eq!(
        alignment(&script, &early),
        Some(Alignment::shift(-BD_DELAY_MICROS))
    );
}

#[test]
fn unrelated_or_aligned_lines_give_no_shift() {
    let times = script_times();
    let limit = *times.last().expect("a time");
    let script = event_script(times.iter().copied());
    assert_eq!(alignment(&script, &noise(NOISE_EVENTS, limit)), None);
    assert_eq!(alignment(&script, &times), None);
    let close: Vec<Duration> = times
        .iter()
        .map(|time| moved(*time, SMALL_DELAY_MICROS))
        .collect();
    assert_eq!(alignment(&script, &close), None);
    assert_eq!(alignment(&script, &[]), None);
    let few = event_script(times.iter().copied().take(5));
    let shifted_few: Vec<Duration> = times
        .iter()
        .take(5)
        .map(|time| moved(*time, BD_DELAY_MICROS))
        .collect();
    assert_eq!(alignment(&few, &shifted_few), None);
}

#[test]
fn a_script_for_another_frame_rate_is_fitted_with_its_speed_and_delay() {
    let script = event_script(script_times().into_iter());
    for (numerator, denominator) in [(25, 24), (24, 25), (1001, 1000)] {
        let wanted = Alignment {
            numerator,
            denominator,
            offset: BD_DELAY_MICROS,
        };
        let reference: Vec<Duration> = shifted(&script, wanted)
            .cues
            .iter()
            .map(|cue| cue.start)
            .collect();
        assert_eq!(alignment(&script, &reference), Some(wanted));
    }
}

#[test]
fn an_aligned_script_with_jitter_keeps_its_speed() {
    const RUNS: u64 = 300;
    const EVENTS: usize = 30;
    const MIN_GAP_MILLIS: u64 = 500;
    const GAP_SPREAD_MILLIS: u64 = 1_000;
    const JITTER_MICROS: u64 = 30_000;
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = move |limit: u64| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) % limit
    };
    for _ in 0..RUNS {
        let mut at = Duration::ZERO;
        let starts: Vec<Duration> = (0..EVENTS)
            .map(|_| {
                at += Duration::from_millis(MIN_GAP_MILLIS + next(GAP_SPREAD_MILLIS));
                at
            })
            .collect();
        let reference: Vec<Duration> = starts
            .iter()
            .map(|&start| {
                (start + Duration::from_micros(next(2 * JITTER_MICROS)))
                    .saturating_sub(Duration::from_micros(JITTER_MICROS))
            })
            .collect();
        let script = event_script(starts.into_iter());
        let fit = alignment(&script, &reference);
        assert!(!fit.is_some_and(|fit| fit.changes_speed()), "{fit:?}");
    }
}

#[test]
fn a_shifted_script_moves_each_line_and_drops_lines_before_the_start() {
    let script = event_script([Duration::from_millis(200), Duration::from_secs(5)].into_iter());
    let later = shifted(&script, Alignment::shift(BD_DELAY_MICROS));
    assert_eq!(later.cues[0].start, Duration::from_millis(1_210));
    assert_eq!(later.cues[1].end, Duration::from_millis(6_510));
    let earlier = shifted(&script, Alignment::shift(-BD_DELAY_MICROS));
    assert_eq!(earlier.cues.len(), 1);
    assert_eq!(earlier.cues[0].start, Duration::from_millis(3_990));
    assert_eq!(earlier.cues[0].event, script.cues[1].event);
}

#[test]
fn the_probe_gives_the_start_of_each_text_subtitle_block() {
    let spec = Spec {
        subtitles: vec![
            SubtitleTrack {
                language: "eng",
                title: "",
                forced: false,
                lines: CUE_LINES
                    .iter()
                    .map(|&(start, end)| (start, end, "line"))
                    .collect(),
            },
            SubtitleTrack {
                language: "ger",
                title: "",
                forced: false,
                lines: vec![(CUE_LINES[0].0, CUE_LINES[0].1, "Zeile")],
            },
        ],
        ..Spec::h264()
    };
    let demuxer =
        open(Cursor::new(build(&spec)), Arc::new(AtomicBool::new(false))).expect("a demuxer");
    let expected: Vec<Duration> = CUE_LINES
        .iter()
        .map(|&(start, _)| Duration::from_millis(start.unsigned_abs()))
        .collect();
    assert_eq!(demuxer.cue_starts(), expected);
}

#[test]
fn a_periodic_script_gives_no_shift() {
    let times: Vec<Duration> = (1..=PERIODIC_EVENTS)
        .map(|number| Duration::from_millis(number * PERIOD_MS))
        .collect();
    let script = event_script(times.iter().copied());
    let half: Vec<Duration> = times.iter().step_by(2).copied().collect();
    assert_eq!(alignment(&script, &half), None);
}

#[test]
fn a_few_shared_lines_among_many_signs_give_no_shift() {
    let dialogue = script_times();
    let limit = *dialogue.last().expect("a time");
    let mut events = noise(SIGN_EVENTS, limit);
    events.extend(dialogue.iter().take(SHARED_DIALOGUE));
    let script = event_script(events.into_iter());
    let mut reference: Vec<Duration> = dialogue
        .iter()
        .take(SHARED_DIALOGUE)
        .map(|time| moved(*time, BD_DELAY_MICROS))
        .collect();
    reference.extend(
        noise(BACKGROUND_REFERENCE, limit)
            .into_iter()
            .map(|time| time / 2 + limit / 4),
    );
    assert_eq!(alignment(&script, &reference), None);
    let dialogue_only = event_script(dialogue.iter().take(SHARED_DIALOGUE).copied());
    assert_eq!(
        alignment(&dialogue_only, &reference),
        Some(Alignment::shift(BD_DELAY_MICROS))
    );
}
