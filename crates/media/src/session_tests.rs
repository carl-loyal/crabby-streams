use std::io::{Cursor, Write};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crabby_config::Encoder;
use ffmpeg_next::format::{Sample, sample};
use ffmpeg_next::{ChannelLayout, Rational, codec, frame};

use crate::ffi::AudioFormat;
use crate::ffi::testing::joined_layout;
use crate::session::{Converter, Sink, monotonic, x264_threads};
use crate::synthetic::{AudioTrack, FRAME_RATE, SAMPLE_RATE, Spec, build};
use crate::*;

const SECOND: Duration = Duration::from_secs(1);
const TRANSPORT_SYNC: u8 = 0x47;
const SYNC_TOLERANCE: f64 = 0.03;
const OPEN_GOP_FRAMES: i64 = 240;

fn demuxer(bytes: &[u8]) -> Demuxer {
    open(
        Cursor::new(bytes.to_vec()),
        Arc::new(AtomicBool::new(false)),
    )
    .expect("a demuxer")
}

fn run(
    bytes: &[u8],
    output: &Output,
    starts: &[Duration],
    first: usize,
) -> (Option<bytes::Bytes>, Vec<Segment>) {
    let source = demuxer(bytes);
    let info = source.info();
    let mut session = Session::start(
        source,
        &info,
        Plan {
            output,
            starts,
            first,
            encoder: Encoder::Software,
            burn: None,
            cancel: Arc::new(AtomicBool::new(false)),
        },
    )
    .expect("a session");
    let mut segments = Vec::new();
    while let Some(segment) = session.next_segment().expect("a segment") {
        segments.push(segment);
    }
    (session.init(), segments)
}

fn joined(init: Option<bytes::Bytes>, segments: &[Segment]) -> Vec<u8> {
    let mut bytes = init.map(|init| init.to_vec()).unwrap_or_default();
    for segment in segments {
        bytes.extend_from_slice(&segment.data);
    }
    bytes
}

fn kinds(info: &MediaInfo) -> Vec<&str> {
    info.streams
        .iter()
        .map(|stream| stream.codec.as_str())
        .collect()
}

fn box_type(data: &[u8]) -> &[u8] {
    &data[4..8]
}

#[test]
fn a_remux_cuts_fmp4_segments_at_keyframes() {
    let source = build(&Spec::h264());
    let probed = demuxer(&source);
    let info = probed.info();
    let keyframes = probed.keyframes();
    assert_eq!(keyframes, vec![Duration::ZERO, SECOND]);
    let profile = crate::choice_tests::browser();
    let decision = decide(&info, &Request::new(&profile)).expect("playable");
    assert_eq!(decision.method, Method::DirectStream);
    let output = decision.output.expect("an output");
    let duration = info.duration.expect("a duration");
    let starts = copy_boundaries(duration, SECOND, &keyframes).expect("an index");
    assert_eq!(starts, vec![Duration::ZERO, SECOND]);
    let (init, segments) = run(&source, &output, &starts, 0);
    let init = init.expect("an init segment");
    assert_eq!(box_type(&init), b"ftyp");
    assert_eq!(
        segments
            .iter()
            .map(|segment| segment.index)
            .collect::<Vec<_>>(),
        vec![0, 1]
    );
    for segment in &segments {
        assert_eq!(box_type(&segment.data), b"moof");
    }
    let remuxed = demuxer(&joined(Some(init), &segments)).info();
    assert!(remuxed.format.contains("mp4"), "{}", remuxed.format);
    assert_eq!(kinds(&remuxed), vec!["h264", "aac"]);
}

fn encode_plan(segments: Segments, tone_map: bool, width: u32, height: u32) -> Output {
    Output {
        segments,
        video: VideoPlan::Encode(VideoEncode {
            codec: VideoCodec::H264,
            width,
            height,
            bit_rate: 1_000_000,
            max_level: Some(41),
            max_frame_rate: None,
            tone_map,
        }),
        audio: Some((
            1,
            AudioPlan::Encode {
                codec: AudioCodec::Aac,
                channels: 1,
                bit_rate: 64_000,
            },
        )),
        segment_seconds: 1,
        min_segments: 1,
        break_on_non_key_frames: false,
    }
}

#[test]
fn hdr_video_is_tone_mapped_into_transport_stream_segments() {
    let source = build(&Spec {
        audio: crate::synthetic::Spec::h264().audio,
        ..Spec::hevc_hdr(None)
    });
    let output = encode_plan(Segments::Ts, true, 64, 64);
    let (init, segments) = run(&source, &output, &[Duration::ZERO], 0);
    assert!(init.is_none());
    assert_eq!(segments.len(), 1);
    assert_eq!(segments[0].data[0], TRANSPORT_SYNC);
    let encoded = demuxer(&joined(None, &segments)).info();
    assert_eq!(encoded.format, "mpegts");
    assert_eq!(kinds(&encoded), vec!["h264", "aac"]);
    let Kind::Video(video) = &encoded.streams[0].kind else {
        panic!("a video stream");
    };
    assert_eq!((video.width, video.height), (64, 64));
    assert_eq!(video.range, Range::Sdr);
    assert_eq!(video.color_transfer.as_deref(), Some("bt709"));
    let Kind::Audio(audio) = &encoded.streams[1].kind else {
        panic!("an audio stream");
    };
    assert_eq!(audio.channels, 1);
}

#[test]
fn a_transcode_forces_keyframes_and_starts_at_a_later_segment() {
    let spec = Spec {
        video: crate::synthetic::VideoTrack {
            frames: 75,
            ..Spec::h264().video
        },
        ..Spec::h264()
    };
    let source = build(&spec);
    let duration = demuxer(&source).info().duration.expect("a duration");
    let starts = boundaries(duration, SECOND);
    assert_eq!(starts.len(), 3);
    let output = encode_plan(Segments::Fmp4, false, 320, 240);
    let (_, all) = run(&source, &output, &starts, 0);
    assert_eq!(
        all.iter().map(|segment| segment.index).collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    let (init, later) = run(&source, &output, &starts, 1);
    assert_eq!(
        later
            .iter()
            .map(|segment| segment.index)
            .collect::<Vec<_>>(),
        vec![1, 2]
    );
    let encoded = demuxer(&joined(init, &later)).info();
    assert_eq!(kinds(&encoded), vec!["h264", "aac"]);
}

#[test]
fn a_hardware_session_falls_back_to_software_without_a_device() {
    let source = build(&Spec::h264());
    let demuxer = demuxer(&source);
    let info = demuxer.info();
    let output = encode_plan(Segments::Fmp4, false, 64, 64);
    let mut session = Session::start(
        demuxer,
        &info,
        Plan {
            output: &output,
            starts: &[Duration::ZERO],
            first: 0,
            encoder: Encoder::Qsv,
            burn: None,
            cancel: Arc::new(AtomicBool::new(false)),
        },
    )
    .expect("a session");
    let segment = session.next_segment().expect("a segment");
    assert!(segment.is_some());
    let encoder = session.encoder().expect("an encoder");
    assert!(["libx264", "h264_qsv"].contains(&encoder), "{encoder}");
}

#[test]
fn a_stopped_session_reports_the_stop() {
    let source = build(&Spec::h264());
    let probed = demuxer(&source);
    let info = probed.info();
    let output = encode_plan(Segments::Ts, false, 320, 240);
    let cancel = Arc::new(AtomicBool::new(false));
    let mut session = Session::start(
        probed,
        &info,
        Plan {
            output: &output,
            starts: &[Duration::ZERO],
            first: 0,
            encoder: Encoder::Software,
            burn: None,
            cancel: Arc::clone(&cancel),
        },
    )
    .expect("a session");
    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(session.next_segment(), Err(Error::Cancelled));
    assert_eq!(session.encoder(), Some("libx264"));
}

#[test]
fn playlists_list_each_segment() {
    let duration = Duration::from_millis(14_500);
    let keyframes = [0, 4_000, 7_000, 9_000, 13_000].map(Duration::from_millis);
    let starts = copy_boundaries(duration, Duration::from_secs(6), &keyframes).expect("an index");
    assert_eq!(
        starts,
        [0, 7_000, 13_000].map(Duration::from_millis).to_vec()
    );
    let even = boundaries(duration, Duration::from_secs(6));
    assert_eq!(even, [0, 6_000].map(Duration::from_millis).to_vec());
    assert_eq!(copy_boundaries(duration, Duration::from_secs(6), &[]), None);
    let long = Duration::from_secs(600);
    let sparse = [0, 1_000, 2_000].map(Duration::from_millis);
    assert_eq!(copy_boundaries(long, Duration::from_secs(6), &sparse), None);
    let text = media_playlist(&starts, duration, Segments::Fmp4, "init.mp4", |index| {
        format!("{index}.mp4")
    });
    assert_eq!(
        text,
        "#EXTM3U\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:7\n\
         #EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:7.000000,\n0.mp4\n\
         #EXTINF:6.000000,\n1.mp4\n#EXTINF:1.500000,\n2.mp4\n#EXT-X-ENDLIST\n"
    );
    let ts = media_playlist(&even, duration, Segments::Ts, "", |index| {
        format!("{index}.ts")
    });
    assert!(ts.contains("#EXT-X-VERSION:3\n"));
    assert!(!ts.contains("EXT-X-MAP"));
}

#[test]
fn variants_name_the_codecs() {
    let source = build(&Spec::h264());
    let info = demuxer(&source).info();
    let profile = crate::choice_tests::browser();
    let output = decide(&info, &Request::new(&profile))
        .expect("playable")
        .output
        .expect("an output");
    let copied = variant(&info, &output).expect("a variant");
    assert!(copied.codecs.starts_with("avc1.42"), "{}", copied.codecs);
    assert!(copied.codecs.ends_with(",mp4a.40.2"), "{}", copied.codecs);
    assert_eq!(
        (copied.width, copied.height, copied.range),
        (320, 240, None)
    );
    let encoded =
        variant(&info, &encode_plan(Segments::Fmp4, false, 1920, 1080)).expect("a variant");
    assert_eq!(encoded.codecs, "avc1.640029,mp4a.40.2");
    assert_eq!(encoded.bandwidth, 1_064_000);
    let text = master_playlist(&encoded, "main.m3u8");
    assert_eq!(
        text,
        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1064000,CODECS=\"avc1.640029,mp4a.40.2\",\
         RESOLUTION=1920x1080\nmain.m3u8\n"
    );
}

#[test]
fn sessions_move_to_a_worker_thread() {
    fn sendable<T: Send>() {}
    sendable::<Demuxer>();
    sendable::<Session>();
}

fn clip(frames: i64, format: &'static str) -> Spec {
    Spec {
        format,
        video: crate::synthetic::VideoTrack {
            width: 64,
            height: 64,
            frames,
            ..Spec::h264().video
        },
        ..Spec::h264()
    }
}

fn first_times(bytes: &[u8]) -> (f64, f64) {
    let mut source = demuxer(bytes);
    let input = source.input();
    let bases: Vec<_> = input.streams().map(|stream| stream.time_base()).collect();
    let mut first = [None, None];
    for (stream, packet) in input.packets() {
        let index = stream.index();
        if index < 2 && first[index].is_none() {
            let base = bases[index];
            let pts = packet.pts().expect("a time") as f64;
            first[index] = Some(pts * f64::from(base.numerator()) / f64::from(base.denominator()));
        }
        if first.iter().all(Option::is_some) {
            break;
        }
    }
    (
        first[0].expect("a video packet"),
        first[1].expect("an audio packet"),
    )
}

#[test]
fn a_long_matroska_file_lists_all_its_keyframes() {
    let source = build(&clip(500, "matroska"));
    let probed = demuxer(&source);
    let duration = probed.info().duration.expect("a duration");
    let keyframes = probed.keyframes();
    assert_eq!(keyframes.len(), 20, "{keyframes:?}");
    let starts = copy_boundaries(duration, Duration::from_secs(6), &keyframes).expect("an index");
    assert_eq!(starts, [0, 6, 12, 18].map(Duration::from_secs).to_vec());
}

#[test]
fn a_copy_without_a_keyframe_index_is_refused() {
    let source = build(&clip(100, "mpegts"));
    let probed = demuxer(&source);
    let info = probed.info();
    let duration = info.duration.expect("a duration");
    assert_eq!(copy_boundaries(duration, SECOND, &probed.keyframes()), None);
    let starts = boundaries(duration, SECOND);
    let output = Output {
        video: VideoPlan::Copy,
        audio: Some((1, AudioPlan::Copy)),
        ..encode_plan(Segments::Ts, false, 64, 64)
    };
    let refused = Session::start(
        probed,
        &info,
        Plan {
            output: &output,
            starts: &starts,
            first: 0,
            encoder: Encoder::Software,
            burn: None,
            cancel: Arc::new(AtomicBool::new(false)),
        },
    );
    assert!(matches!(refused, Err(Error::Unsupported(_))));
    let fmp4 = Output {
        segments: Segments::Fmp4,
        ..output
    };
    let source = demuxer(&build(&clip(100, "mpegts")));
    let info = source.info();
    let refused = Session::start(
        source,
        &info,
        Plan {
            output: &fmp4,
            starts: &[Duration::ZERO],
            first: 0,
            encoder: Encoder::Software,
            burn: None,
            cancel: Arc::new(AtomicBool::new(false)),
        },
    );
    assert!(matches!(refused, Err(Error::Unsupported(_))));
}

#[test]
fn fmp4_segments_keep_the_source_time_after_a_seek() {
    let spec = Spec {
        video: crate::synthetic::VideoTrack {
            b_frames: 2,
            ..clip(75, "matroska").video
        },
        ..clip(75, "matroska")
    };
    let source = build(&spec);
    let duration = demuxer(&source).info().duration.expect("a duration");
    let starts = boundaries(duration, SECOND);
    let output = encode_plan(Segments::Fmp4, false, 64, 64);
    let (init, all) = run(&source, &output, &starts, 0);
    let (video, audio) = first_times(&joined(init, &all));
    assert!((video - audio).abs() < SYNC_TOLERANCE, "{video} {audio}");
    let (init, later) = run(&source, &output, &starts, 2);
    let (later_video, later_audio) = first_times(&joined(init, &later));
    assert!(
        (later_video - video - 2.0).abs() < SYNC_TOLERANCE,
        "{video} {later_video}"
    );
    assert!(
        (later_video - later_audio).abs() < SYNC_TOLERANCE * 2.0,
        "{later_video} {later_audio}"
    );
}

#[test]
fn a_matroska_copy_with_b_frames_keeps_audio_in_sync() {
    let spec = Spec {
        video: crate::synthetic::VideoTrack {
            b_frames: 2,
            ..clip(75, "matroska").video
        },
        ..clip(75, "matroska")
    };
    let source = build(&spec);
    let probed = demuxer(&source);
    let duration = probed.info().duration.expect("a duration");
    let starts = copy_boundaries(duration, SECOND, &probed.keyframes()).expect("a keyframe index");
    let output = Output {
        video: VideoPlan::Copy,
        audio: Some((1, AudioPlan::Copy)),
        ..encode_plan(Segments::Fmp4, false, 64, 64)
    };
    let (init, all) = run(&source, &output, &starts, 0);
    let (video, audio) = first_times(&joined(init, &all));
    assert!((video - audio).abs() < SYNC_TOLERANCE, "{video} {audio}");
    let (init, later) = run(&source, &output, &starts, 1);
    let (later_video, later_audio) = first_times(&joined(init, &later));
    assert!(
        (later_video - later_audio).abs() < SYNC_TOLERANCE * 2.0,
        "{later_video} {later_audio}"
    );
}

#[test]
fn written_decoding_times_always_increase() {
    assert_eq!(monotonic(Some(10), 5, None), (Some(10), 5));
    assert_eq!(monotonic(Some(10), 5, Some(4)), (Some(10), 5));
    assert_eq!(
        monotonic(Some(75_619_350), 75_619_350, Some(75_619_530)),
        (Some(75_619_531), 75_619_531)
    );
    assert_eq!(monotonic(Some(900), 100, Some(100)), (Some(900), 101));
    assert_eq!(monotonic(None, 100, Some(100)), (None, 101));
}

#[test]
fn a_matroska_copy_with_open_gops_starts_at_every_segment() {
    let spec = Spec {
        video: crate::synthetic::VideoTrack {
            b_frames: 3,
            open_gop: true,
            ..clip(OPEN_GOP_FRAMES, "matroska").video
        },
        ..clip(OPEN_GOP_FRAMES, "matroska")
    };
    let source = build(&spec);
    let probed = demuxer(&source);
    let duration = probed.info().duration.expect("a duration");
    let starts = copy_boundaries(duration, SECOND, &probed.keyframes()).expect("a keyframe index");
    assert!(starts.len() > 2, "{starts:?}");
    for segments in [Segments::Fmp4, Segments::Ts] {
        let output = Output {
            video: VideoPlan::Copy,
            audio: Some((1, AudioPlan::Copy)),
            ..encode_plan(segments, false, 64, 64)
        };
        for first in 0..starts.len() {
            let (init, parts) = run(&source, &output, &starts, first);
            assert!(!parts.is_empty(), "{first}");
            if segments == Segments::Fmp4 {
                let (video, audio) = first_times(&joined(init, &parts));
                assert!(
                    (video - audio).abs() < SYNC_TOLERANCE * 2.0,
                    "{first} {video} {audio}"
                );
            }
        }
    }
}

#[test]
fn hevc_fmp4_and_anamorphic_sources_keep_their_tags() {
    let spec = Spec {
        video: crate::synthetic::VideoTrack {
            aspect: (4, 3),
            ..clip(25, "matroska").video
        },
        ..clip(25, "matroska")
    };
    let source = build(&spec);
    let anamorphic = |info: &MediaInfo| match &info.streams[0].kind {
        Kind::Video(video) => (video.anamorphic, video.codec_tag.clone()),
        _ => (None, None),
    };
    assert_eq!(anamorphic(&demuxer(&source).info()).0, Some(true));
    let mut output = encode_plan(Segments::Fmp4, false, 64, 64);
    if let VideoPlan::Encode(plan) = &mut output.video {
        plan.codec = VideoCodec::Hevc;
        plan.max_level = None;
    }
    let (init, segments) = run(&source, &output, &[Duration::ZERO], 0);
    let encoded = demuxer(&joined(init, &segments)).info();
    assert_eq!(kinds(&encoded), vec!["hevc", "aac"]);
    assert_eq!(anamorphic(&encoded), (Some(true), Some("hvc1".to_owned())));
}

#[test]
fn the_decision_and_the_plan_use_the_hardware_encoders_that_open() {
    use crate::session::{decision_encoder, plan_encoder};
    let cases = [
        (true, true, Encoder::Qsv, Encoder::Qsv, Encoder::Qsv),
        (
            true,
            false,
            Encoder::Software,
            Encoder::Qsv,
            Encoder::Software,
        ),
        (
            false,
            true,
            Encoder::Software,
            Encoder::Software,
            Encoder::Qsv,
        ),
        (
            false,
            false,
            Encoder::Software,
            Encoder::Software,
            Encoder::Software,
        ),
    ];
    for (h264, hevc, decision, plan_h264, plan_hevc) in cases {
        let found = || Hardware { h264, hevc };
        assert_eq!(
            decision_encoder(Encoder::Qsv, found),
            decision,
            "{h264} {hevc}"
        );
        assert_eq!(
            plan_encoder(Encoder::Qsv, VideoCodec::H264, found),
            plan_h264
        );
        assert_eq!(
            plan_encoder(Encoder::Qsv, VideoCodec::Hevc, found),
            plan_hevc
        );
    }
    let unused = || -> Hardware { panic!("a probe for the software encoder") };
    assert_eq!(
        decision_encoder(Encoder::Software, unused),
        Encoder::Software
    );
    assert_eq!(
        plan_encoder(Encoder::Software, VideoCodec::Hevc, unused),
        Encoder::Software
    );
}

const MUXER_CHUNK_BYTES: usize = 64 * 1024;
const SEGMENT_BYTES: usize = 1_000_000;
const SLIGHTLY_MORE_BYTES: usize = 700;
const DOUBLED: usize = 2;
const SMALL_SEGMENT_BYTES: usize = 100_000;
const RECENT_TAKES: usize = 4;

fn write_segment(sink: &Sink, length: usize) {
    let mut writer = sink.clone();
    for chunk in vec![1_u8; length].chunks(MUXER_CHUNK_BYTES) {
        writer.write_all(chunk).expect("a write");
    }
}

#[test]
fn a_taken_segment_owns_exactly_its_bytes() {
    let sink = Sink::default();
    write_segment(&sink, SEGMENT_BYTES);
    let first = sink.take();
    write_segment(&sink, SEGMENT_BYTES + SLIGHTLY_MORE_BYTES);
    let second = sink.take();
    for segment in [first, second] {
        let length = segment.len();
        let owned = segment.try_into_mut().expect("the only reference");
        assert_eq!(owned.capacity(), length);
    }
}

#[test]
fn a_slightly_larger_segment_fits_without_a_bigger_buffer() {
    let sink = Sink::default();
    write_segment(&sink, SEGMENT_BYTES);
    drop(sink.take());
    write_segment(&sink, MUXER_CHUNK_BYTES);
    let reserved = sink.capacity();
    write_segment(
        &sink,
        SEGMENT_BYTES + SLIGHTLY_MORE_BYTES - MUXER_CHUNK_BYTES,
    );
    assert_eq!(sink.capacity(), reserved);
    assert!(reserved < DOUBLED * SEGMENT_BYTES);
}

#[test]
fn a_take_with_nothing_written_reserves_no_buffer() {
    let sink = Sink::default();
    write_segment(&sink, SEGMENT_BYTES);
    drop(sink.take());
    assert!(sink.take().is_empty());
    assert_eq!(sink.capacity(), 0);
    write_segment(&sink, MUXER_CHUNK_BYTES);
    assert!(sink.capacity() >= SEGMENT_BYTES);
}

#[test]
fn a_large_segment_stops_sizing_the_buffer_after_four_smaller_ones() {
    let sink = Sink::default();
    write_segment(&sink, SEGMENT_BYTES);
    drop(sink.take());
    for _ in 0..RECENT_TAKES {
        write_segment(&sink, SMALL_SEGMENT_BYTES);
        drop(sink.take());
    }
    write_segment(&sink, MUXER_CHUNK_BYTES);
    assert!(sink.capacity() < SEGMENT_BYTES);
    assert!(sink.capacity() >= SMALL_SEGMENT_BYTES);
}

const BOX_HEADER_BYTES: usize = 8;

fn top_level_boxes(data: &[u8]) -> Vec<&[u8]> {
    let mut boxes = Vec::new();
    let mut rest = data;
    while rest.len() >= BOX_HEADER_BYTES {
        let size = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
        boxes.push(box_type(rest));
        if size < BOX_HEADER_BYTES || size > rest.len() {
            break;
        }
        rest = &rest[size..];
    }
    boxes
}

#[test]
fn a_long_fmp4_segment_is_written_as_several_fragments() {
    let source = build(&Spec::h264());
    let info = demuxer(&source).info();
    let profile = crate::choice_tests::browser();
    let decision = decide(&info, &Request::new(&profile)).expect("playable");
    let output = decision.output.expect("an output");
    let (init, segments) = run(&source, &output, &[Duration::ZERO], 0);
    assert_eq!(segments.len(), 1);
    let boxes = top_level_boxes(&segments[0].data);
    let fragments = boxes.iter().filter(|kind| **kind == b"moof").count();
    assert!(fragments >= 2, "{fragments} fragments");
    assert_eq!(boxes.first().copied(), Some(&b"moof"[..]));
    let remuxed = demuxer(&joined(init, &segments)).info();
    assert_eq!(kinds(&remuxed), vec!["h264", "aac"]);
    let played = remuxed.duration.expect("a duration");
    let expected = info.duration.expect("a duration");
    assert!(played.abs_diff(expected) < DURATION_TOLERANCE, "{played:?}");
}

const DURATION_TOLERANCE: Duration = Duration::from_millis(100);

#[test]
fn x264_uses_its_own_thread_count_up_to_sixteen_threads() {
    assert_eq!(x264_threads(1), 1);
    assert_eq!(x264_threads(4), 6);
    assert_eq!(x264_threads(10), 15);
    assert_eq!(x264_threads(11), 16);
    assert_eq!(x264_threads(32), 16);
}

const LAYOUT_CLIP_FRAMES: i64 = 100;
const LATE_CLIP_FRAMES: i64 = 200;
const LATE_AUDIO_SECONDS: i64 = 6;
const PACKET_STEP_TOLERANCE: f64 = 0.002;
const REORDER_SECONDS: f64 = 0.08;
const REORDER_AND_START_SECONDS: f64 = 0.12;
const WINDOW_SAMPLES: usize = 1200;
const QUIET_PEAK: f32 = 0.05;
const CD_SAMPLE_RATE: i32 = 44_100;
const ROUNDED_SAMPLES: f64 = 4.0;

fn eac3_clip(frames: i64, delay_seconds: i64, parts: &[(i32, ChannelLayout)]) -> Vec<u8> {
    build(&Spec {
        audio: vec![AudioTrack {
            codec: codec::Id::EAC3,
            delay_seconds,
            parts: parts.to_vec(),
            ..AudioTrack::stereo("eng", true)
        }],
        ..clip(frames, "matroska")
    })
}

fn probed_layout(bytes: &[u8]) -> Option<String> {
    demuxer(bytes)
        .info()
        .streams
        .into_iter()
        .find_map(|stream| match stream.kind {
            Kind::Audio(audio) => audio.layout,
            _ => None,
        })
}

fn transcoded(bytes: &[u8], frames: i64, first: usize) -> Vec<u8> {
    let seconds = u32::try_from(frames / i64::from(FRAME_RATE)).expect("a length");
    let starts: Vec<Duration> = (0..seconds).map(|second| SECOND * second).collect();
    let (init, segments) = run(
        bytes,
        &encode_plan(Segments::Fmp4, false, 64, 64),
        &starts,
        first,
    );
    assert_eq!(segments.len(), starts.len() - first);
    joined(init, &segments)
}

fn heard(bytes: &[u8]) -> (f64, f64) {
    let mut source = demuxer(bytes);
    let input = source.input();
    let stream = input.stream(1).expect("an audio stream");
    let base = f64::from(stream.time_base());
    let mut decoder = codec::context::Context::from_parameters(stream.parameters())
        .expect("a context")
        .decoder()
        .audio()
        .expect("a decoder");
    let mut times: Vec<(f64, f64)> = Vec::new();
    let mut samples = Vec::new();
    let mut decoded = frame::Audio::empty();
    for (stream, packet) in input.packets() {
        if stream.index() != 1 {
            continue;
        }
        let start = packet.pts().expect("a time") as f64 * base;
        if let Some((_, end)) = times.last() {
            assert!((start - end).abs() < PACKET_STEP_TOLERANCE, "{end} {start}");
        }
        times.push((start, start + packet.duration() as f64 * base));
        decoder.send_packet(&packet).expect("a packet");
        while decoder.receive_frame(&mut decoded).is_ok() {
            samples.extend_from_slice(decoded.plane::<f32>(0));
        }
    }
    let (windows, _) = samples.as_chunks::<WINDOW_SAMPLES>();
    for (number, window) in windows[2..windows.len() - 1].iter().enumerate() {
        let peak = window
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        assert!(peak > QUIET_PEAK, "window {number} has the peak {peak}");
    }
    (
        times.first().expect("audio").0,
        times.last().expect("audio").1,
    )
}

fn sample_count(bytes: &[u8]) -> f64 {
    let mut source = demuxer(bytes);
    let input = source.input();
    let parameters = input.stream(1).expect("an audio stream").parameters();
    let mut decoder = codec::context::Context::from_parameters(parameters)
        .expect("a context")
        .decoder()
        .audio()
        .expect("a decoder");
    let mut decoded = frame::Audio::empty();
    let mut samples = 0.0;
    for (stream, packet) in input.packets() {
        if stream.index() != 1 {
            continue;
        }
        decoder.send_packet(&packet).expect("a packet");
        while decoder.receive_frame(&mut decoded).is_ok() {
            samples +=
                decoded.samples() as f64 * f64::from(SAMPLE_RATE) / f64::from(decoded.rate());
        }
    }
    samples
}

#[test]
fn a_transcode_continues_when_the_audio_layout_or_rate_changes() {
    let source = eac3_clip(
        LAYOUT_CLIP_FRAMES,
        0,
        &[
            (SAMPLE_RATE, ChannelLayout::STEREO),
            (SAMPLE_RATE, ChannelLayout::_5POINT1),
            (CD_SAMPLE_RATE, ChannelLayout::STEREO),
            (SAMPLE_RATE, ChannelLayout::MONO),
        ],
    );
    assert_eq!(probed_layout(&source).as_deref(), Some("stereo"));
    let length = (LAYOUT_CLIP_FRAMES / i64::from(FRAME_RATE)) as f64;
    for first in 0..4_u8 {
        let output = transcoded(&source, LAYOUT_CLIP_FRAMES, usize::from(first));
        let (start, end) = heard(&output);
        assert!(
            (start - f64::from(first)).abs() < REORDER_AND_START_SECONDS,
            "{start}"
        );
        assert!((end - length).abs() < REORDER_AND_START_SECONDS, "{end}");
    }
}

#[test]
fn a_transcode_keeps_all_samples_when_the_audio_rate_changes() {
    let source = eac3_clip(
        LAYOUT_CLIP_FRAMES,
        0,
        &[
            (CD_SAMPLE_RATE, ChannelLayout::STEREO),
            (SAMPLE_RATE, ChannelLayout::_5POINT1),
            (CD_SAMPLE_RATE, ChannelLayout::STEREO),
        ],
    );
    let mut output = encode_plan(Segments::Fmp4, false, 64, 64);
    output.audio = Some((
        1,
        AudioPlan::Encode {
            codec: AudioCodec::Flac,
            channels: 2,
            bit_rate: 0,
        },
    ));
    let (init, segments) = run(&source, &output, &[Duration::ZERO], 0);
    let written = sample_count(&joined(init, &segments));
    let expected = sample_count(&source);
    assert!(
        (written - expected).abs() <= ROUNDED_SAMPLES,
        "{written} {expected}"
    );
}

#[test]
fn a_transcode_plays_audio_that_starts_after_the_probe() {
    let source = eac3_clip(
        LATE_CLIP_FRAMES,
        LATE_AUDIO_SECONDS,
        &[(SAMPLE_RATE, ChannelLayout::_5POINT1)],
    );
    assert_eq!(probed_layout(&source).as_deref(), Some("6 channels"));
    let (start, end) = heard(&transcoded(&source, LATE_CLIP_FRAMES, 0));
    let delay = LATE_AUDIO_SECONDS as f64;
    let length = (LATE_CLIP_FRAMES / i64::from(FRAME_RATE)) as f64;
    assert!((start - delay).abs() < REORDER_AND_START_SECONDS, "{start}");
    assert!((end - length).abs() < REORDER_AND_START_SECONDS, "{end}");
}

fn copy_clip(id: codec::Id, delay_seconds: i64, quiet_end_seconds: i64) -> Vec<u8> {
    build(&Spec {
        audio: vec![AudioTrack {
            codec: id,
            delay_seconds,
            quiet_end_seconds,
            ..AudioTrack::stereo("eng", true)
        }],
        ..clip(LAYOUT_CLIP_FRAMES, "matroska")
    })
}

fn copied(bytes: &[u8], first: usize) -> (bytes::Bytes, Vec<Segment>) {
    let mut output = encode_plan(Segments::Fmp4, false, 64, 64);
    output.audio = Some((1, AudioPlan::Copy));
    let starts: Vec<Duration> = (0..4).map(|second| SECOND * second).collect();
    let (init, segments) = run(bytes, &output, &starts, first);
    assert_eq!(segments.len(), starts.len() - first);
    (init.expect("an init segment"), segments)
}

fn audio_packets(bytes: &[u8]) -> Vec<Vec<u8>> {
    demuxer(bytes)
        .input()
        .packets()
        .filter(|(stream, _)| stream.index() == 1)
        .map(|(_, packet)| packet.data().expect("data").to_vec())
        .collect()
}

fn audio_times(bytes: &[u8]) -> Vec<f64> {
    let mut source = demuxer(bytes);
    let input = source.input();
    let base = f64::from(input.stream(1).expect("an audio stream").time_base());
    input
        .packets()
        .filter(|(stream, _)| stream.index() == 1)
        .map(|(_, packet)| packet.pts().expect("a time") as f64 * base)
        .collect()
}

fn video_times(bytes: &[u8]) -> Vec<(Option<i64>, Option<i64>)> {
    demuxer(bytes)
        .input()
        .packets()
        .filter(|(stream, _)| stream.index() == 0)
        .map(|(_, packet)| (packet.pts(), packet.dts()))
        .collect()
}

fn aac_video_times(first: usize) -> Vec<(Option<i64>, Option<i64>)> {
    let source = copy_clip(codec::Id::AAC, 0, 0);
    let (init, segments) = copied(&source, first);
    video_times(&joined(Some(init), &segments))
}

#[test]
fn fmp4_segments_copy_dolby_and_mp3_audio() {
    for id in [codec::Id::AC3, codec::Id::EAC3, codec::Id::MP3] {
        let source = copy_clip(id, 0, 0);
        let packets = audio_packets(&source);
        let (first_init, _) = copied(&source, 0);
        for first in 0..4_u8 {
            let (init, segments) = copied(&source, usize::from(first));
            assert_eq!(init, first_init, "{id:?} {first}");
            assert_eq!(box_type(&init), b"ftyp");
            let output = joined(Some(init), &segments);
            let written = audio_packets(&output);
            assert!(!written.is_empty());
            assert!(packets.ends_with(&written), "{id:?} {first}");
            assert_eq!(video_times(&output), aac_video_times(usize::from(first)));
            let times = audio_times(&source);
            let expected = &times[times.len() - written.len()..];
            for (time, expected) in audio_times(&output).iter().zip(expected) {
                assert!(
                    (time - expected - REORDER_SECONDS).abs() < PACKET_STEP_TOLERANCE,
                    "{id:?} {first} {time} {expected}"
                );
            }
        }
        assert_eq!(audio_packets(&joined_copy(&source)), packets, "{id:?}");
    }
}

fn damage(source: &mut [u8], packet: &[u8]) {
    let at = source
        .windows(packet.len())
        .position(|window| window == packet)
        .expect("the packet");
    source[at..at + 2].fill(0);
}

#[test]
fn fmp4_segments_leave_out_damaged_dolby_packets() {
    const DAMAGED: [usize; 3] = [0, 1, 70];
    for id in [codec::Id::AC3, codec::Id::EAC3] {
        let mut source = copy_clip(id, 0, 0);
        let (init, _) = copied(&source, 0);
        let packets = audio_packets(&source);
        for number in DAMAGED {
            damage(&mut source, &packets[number]);
        }
        let mut expected = packets;
        for number in DAMAGED.iter().rev() {
            expected.remove(*number);
        }
        let (damaged_init, segments) = copied(&source, 0);
        assert_eq!(damaged_init, init, "{id:?}");
        let output = joined(Some(damaged_init), &segments);
        assert_eq!(audio_packets(&output).len(), expected.len(), "{id:?}");
        assert_eq!(audio_packets(&output), expected, "{id:?}");
        assert_eq!(video_times(&output), aac_video_times(0), "{id:?}");
    }
}

#[test]
fn a_dolby_init_segment_does_not_depend_on_the_start() {
    for (id, rate) in [
        (codec::Id::AC3, CD_SAMPLE_RATE),
        (codec::Id::EAC3, SAMPLE_RATE),
    ] {
        let source = build(&Spec {
            audio: vec![AudioTrack {
                codec: id,
                quiet_end_seconds: 2,
                parts: vec![(rate, ChannelLayout::STEREO)],
                ..AudioTrack::stereo("eng", true)
            }],
            ..clip(LAYOUT_CLIP_FRAMES, "matroska")
        });
        assert_eq!(copied(&source, 0).0, copied(&source, 3).0, "{id:?}");
    }
}

fn joined_copy(source: &[u8]) -> Vec<u8> {
    let (init, segments) = copied(source, 0);
    joined(Some(init), &segments)
}

#[test]
fn fmp4_segments_carry_encoded_dolby_audio() {
    let source = copy_clip(codec::Id::AAC, 0, 0);
    let starts: Vec<Duration> = (0..4).map(|second| SECOND * second).collect();
    for codec in [AudioCodec::Ac3, AudioCodec::Eac3] {
        let mut output = encode_plan(Segments::Fmp4, false, 64, 64);
        output.audio = Some((
            1,
            AudioPlan::Encode {
                codec,
                channels: 6,
                bit_rate: 384_000,
            },
        ));
        let (first_init, _) = run(&source, &output, &starts, 0);
        for first in 0..4_u8 {
            let (init, segments) = run(&source, &output, &starts, usize::from(first));
            assert_eq!(init, first_init);
            let bytes = joined(init, &segments);
            assert_eq!(probed_layout(&bytes).as_deref(), Some("5.1(side)"));
            assert_eq!(video_times(&bytes), aac_video_times(usize::from(first)));
            let (start, end) = heard(&bytes);
            assert!(
                (start - f64::from(first)).abs() < REORDER_AND_START_SECONDS,
                "{codec:?} {first} {start}"
            );
            assert!((end - 4.0).abs() < REORDER_AND_START_SECONDS, "{end}");
        }
    }
}

#[test]
fn fmp4_segments_copy_dolby_audio_that_starts_late_or_ends_early() {
    for id in [codec::Id::AC3, codec::Id::EAC3] {
        let late = copy_clip(id, 2, 0);
        let output = joined_copy(&late);
        assert_eq!(audio_packets(&output), audio_packets(&late));
        assert_eq!(video_times(&output), aac_video_times(0));
        let (start, _) = heard(&output);
        assert!((start - 2.0).abs() < REORDER_AND_START_SECONDS, "{start}");
        let short = copy_clip(id, 0, 2);
        let (init, segments) = copied(&short, 3);
        let output = joined(Some(init), &segments);
        assert!(audio_packets(&output).is_empty());
        assert_eq!(video_times(&output), aac_video_times(3));
    }
}

fn encoded_layout(
    source: &[u8],
    segments: Segments,
    codec: AudioCodec,
    channels: u16,
) -> Option<String> {
    let mut output = encode_plan(segments, false, 64, 64);
    output.audio = Some((
        1,
        AudioPlan::Encode {
            codec,
            channels,
            bit_rate: u64::from(channels) * 64_000,
        },
    ));
    let (init, segments) = run(source, &output, &[Duration::ZERO], 0);
    probed_layout(&joined(init, &segments))
}

#[test]
fn each_channel_count_has_a_standard_layout() {
    let source = eac3_clip(
        i64::from(FRAME_RATE),
        0,
        &[(SAMPLE_RATE, ChannelLayout::_5POINT1)],
    );
    let expected = [
        (
            AudioCodec::Aac,
            Segments::Ts,
            vec!["mono", "stereo", "3.0", "4.0", "5.0", "5.1"],
        ),
        (
            AudioCodec::Aac,
            Segments::Fmp4,
            vec!["mono", "stereo", "3.0", "4.0", "5.0", "5.1"],
        ),
        (
            AudioCodec::Ac3,
            Segments::Ts,
            vec![
                "mono",
                "stereo",
                "3.0",
                "quad(side)",
                "5.0(side)",
                "5.1(side)",
            ],
        ),
        (
            AudioCodec::Eac3,
            Segments::Ts,
            vec![
                "mono",
                "stereo",
                "3.0",
                "quad(side)",
                "5.0(side)",
                "5.1(side)",
            ],
        ),
        (
            AudioCodec::Ac3,
            Segments::Fmp4,
            vec![
                "mono",
                "stereo",
                "3.0",
                "quad(side)",
                "5.0(side)",
                "5.1(side)",
            ],
        ),
        (
            AudioCodec::Eac3,
            Segments::Fmp4,
            vec![
                "mono",
                "stereo",
                "3.0",
                "quad(side)",
                "5.0(side)",
                "5.1(side)",
            ],
        ),
        (
            AudioCodec::Opus,
            Segments::Fmp4,
            vec!["mono", "stereo", "3.0", "quad", "5.0", "5.1", "6.1", "7.1"],
        ),
        (
            AudioCodec::Flac,
            Segments::Fmp4,
            vec![
                "mono",
                "stereo",
                "3.0",
                "quad",
                "5.0(side)",
                "5.1(side)",
                "6.1",
                "7.1",
            ],
        ),
    ];
    for (codec, segments, layouts) in expected {
        for (channels, layout) in (1..).zip(layouts) {
            assert_eq!(
                encoded_layout(&source, segments, codec, channels).as_deref(),
                Some(layout),
                "{codec:?} {segments:?} {channels}"
            );
        }
    }
}

#[test]
fn a_source_with_a_long_layout_name_is_converted() {
    let layout = joined_layout(&[
        ChannelLayout::_7POINT1POINT4_BACK,
        ChannelLayout::_7POINT1_WIDE,
        ChannelLayout::_6POINT1,
    ]);
    let mut source = frame::Audio::new(Sample::F32(sample::Type::Planar), WINDOW_SAMPLES, layout);
    source.set_rate(SAMPLE_RATE.unsigned_abs());
    let name = AudioFormat::of(&source)
        .expect("a format")
        .layout()
        .expect("a layout");
    assert_eq!(
        name,
        "15 channels (FL+FR+FC+LFE+BL+BR+FLC+FRC+BC+SL+SR+TFL+TFR+TBL+TBR)"
    );
    let opened = Converter::open(
        &source,
        Rational(1, SAMPLE_RATE),
        "aformat=channel_layouts=stereo",
    );
    assert!(opened.is_ok());
}
