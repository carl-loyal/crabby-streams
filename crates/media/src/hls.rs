use std::fmt::Write;
use std::time::Duration;

use crate::decide::{AudioCodec, AudioPlan, IMAGE_CODECS, Output, Segments, VideoCodec, VideoPlan};
use crate::info::{Kind, MediaInfo, Range, StreamInfo, Video};

const MINIMUM_SEGMENT: Duration = Duration::from_secs(1);
const MAX_INDEX_GAP: Duration = Duration::from_secs(60);
const ESTIMATED_BITS_PER_PIXEL: u64 = 4;
const FMP4_VERSION: u8 = 7;
const TS_VERSION: u8 = 3;
const H264_LEVEL_720: i32 = 31;
const H264_LEVEL_1080: i32 = 41;
const H264_LEVEL_2160: i32 = 51;
const HEVC_LEVEL_1080: i32 = 120;
const HEVC_LEVEL_2160: i32 = 153;
const HEIGHT_720: u32 = 720;
const HEIGHT_1080: u32 = 1080;

pub fn boundaries(duration: Duration, length: Duration) -> Vec<Duration> {
    let length = length.max(MINIMUM_SEGMENT);
    let mut starts = vec![Duration::ZERO];
    let mut target = length;
    while target + length / 2 < duration {
        starts.push(target);
        target += length;
    }
    starts
}

pub fn copy_boundaries(
    duration: Duration,
    length: Duration,
    keyframes: &[Duration],
) -> Option<Vec<Duration>> {
    let last = keyframes.last()?;
    if duration.saturating_sub(*last) > MAX_INDEX_GAP.max(length * 2) {
        return None;
    }
    let length = length.max(MINIMUM_SEGMENT);
    let mut starts = vec![Duration::ZERO];
    let mut target = length;
    for &frame in keyframes {
        if frame >= target && frame < duration {
            starts.push(frame);
            while target <= frame {
                target += length;
            }
        }
    }
    Some(starts)
}

fn lengths(starts: &[Duration], duration: Duration) -> impl Iterator<Item = Duration> + '_ {
    starts.iter().enumerate().map(move |(index, start)| {
        starts
            .get(index + 1)
            .copied()
            .unwrap_or(duration)
            .saturating_sub(*start)
    })
}

pub fn media_playlist(
    starts: &[Duration],
    duration: Duration,
    segments: Segments,
    init: &str,
    uri: impl Fn(usize) -> String,
) -> String {
    let target = lengths(starts, duration)
        .map(|length| length.as_secs_f64().ceil() as u64)
        .max()
        .unwrap_or(1)
        .max(1);
    let version = match segments {
        Segments::Fmp4 => FMP4_VERSION,
        Segments::Ts => TS_VERSION,
    };
    let mut text = String::new();
    let _ = writeln!(text, "#EXTM3U");
    let _ = writeln!(text, "#EXT-X-PLAYLIST-TYPE:VOD");
    let _ = writeln!(text, "#EXT-X-VERSION:{version}");
    let _ = writeln!(text, "#EXT-X-TARGETDURATION:{target}");
    let _ = writeln!(text, "#EXT-X-MEDIA-SEQUENCE:0");
    if segments == Segments::Fmp4 {
        let _ = writeln!(text, "#EXT-X-MAP:URI=\"{init}\"");
    }
    for (index, length) in lengths(starts, duration).enumerate() {
        let _ = writeln!(text, "#EXTINF:{:.6},", length.as_secs_f64());
        let _ = writeln!(text, "{}", uri(index));
    }
    let _ = writeln!(text, "#EXT-X-ENDLIST");
    text
}

#[derive(Clone, Debug, PartialEq)]
pub struct Variant {
    pub bandwidth: u64,
    pub codecs: String,
    pub width: u32,
    pub height: u32,
    pub range: Option<&'static str>,
}

fn video_of(info: &MediaInfo) -> Option<(&StreamInfo, &Video)> {
    info.streams.iter().find_map(|stream| match &stream.kind {
        Kind::Video(video) if !IMAGE_CODECS.contains(&stream.codec.as_str()) => {
            Some((stream, video))
        }
        _ => None,
    })
}

fn h264_profile(profile: Option<&str>) -> (u8, u8) {
    match profile.unwrap_or_default().to_ascii_lowercase().as_str() {
        "baseline" => (66, 0x00),
        "constrained baseline" => (66, 0x40),
        "main" => (77, 0x00),
        "extended" => (88, 0x00),
        "high 10" => (110, 0x00),
        "high 4:2:2" => (122, 0x00),
        "high 4:4:4 predictive" => (244, 0x00),
        _ => (100, 0x00),
    }
}

fn h264_codec(profile: Option<&str>, level: i32) -> String {
    let (profile, constraints) = h264_profile(profile);
    format!(
        "avc1.{profile:02x}{constraints:02x}{:02x}",
        u8::try_from(level).unwrap_or(0)
    )
}

fn hevc_codec(profile: Option<&str>, level: i32) -> String {
    let main10 = profile.is_some_and(|profile| profile.eq_ignore_ascii_case("main 10"));
    if main10 {
        format!("hvc1.2.4.L{level}.B0")
    } else {
        format!("hvc1.1.6.L{level}.B0")
    }
}

fn audio_codec(codec: &str, profile: Option<&str>) -> Option<&'static str> {
    Some(match codec {
        "aac" if profile.is_some_and(|profile| profile.starts_with("HE")) => "mp4a.40.5",
        "aac" => "mp4a.40.2",
        "mp3" => "mp4a.40.34",
        "ac3" => "ac-3",
        "eac3" => "ec-3",
        "opus" => "opus",
        "flac" => "fLaC",
        "alac" => "alac",
        _ => return None,
    })
}

const fn encoded_audio(codec: AudioCodec) -> &'static str {
    match codec {
        AudioCodec::Aac => "mp4a.40.2",
        AudioCodec::Ac3 => "ac-3",
        AudioCodec::Eac3 => "ec-3",
        AudioCodec::Mp3 => "mp4a.40.34",
        AudioCodec::Opus => "opus",
        AudioCodec::Flac => "fLaC",
    }
}

fn copied_video(stream: &StreamInfo, video: &Video) -> Option<String> {
    let level = video.level.unwrap_or(H264_LEVEL_1080);
    Some(match stream.codec.as_str() {
        "h264" => h264_codec(stream.profile.as_deref(), level),
        "hevc" => hevc_codec(
            stream.profile.as_deref(),
            video.level.unwrap_or(HEVC_LEVEL_2160),
        ),
        "av1" => format!("av01.0.08M.{:02}", video.bit_depth.unwrap_or(8)),
        "vp9" => format!("vp09.00.40.{:02}", video.bit_depth.unwrap_or(8)),
        _ => return None,
    })
}

fn encoded_video(codec: VideoCodec, height: u32, max_level: Option<i32>) -> String {
    match codec {
        VideoCodec::H264 => {
            let level = if height <= HEIGHT_720 {
                H264_LEVEL_720
            } else if height <= HEIGHT_1080 {
                H264_LEVEL_1080
            } else {
                H264_LEVEL_2160
            };
            h264_codec(Some("high"), max_level.map_or(level, |max| level.min(max)))
        }
        VideoCodec::Hevc => {
            let level = if height <= HEIGHT_1080 {
                HEVC_LEVEL_1080
            } else {
                HEVC_LEVEL_2160
            };
            hevc_codec(Some("main"), max_level.map_or(level, |max| level.min(max)))
        }
    }
}

const fn range_name(range: Range) -> Option<&'static str> {
    match range {
        Range::Sdr | Range::DoviWithSdr => None,
        Range::Hlg | Range::DoviWithHlg => Some("HLG"),
        _ => Some("PQ"),
    }
}

pub fn variant(info: &MediaInfo, output: &Output) -> Option<Variant> {
    let (stream, video) = video_of(info)?;
    let audio = output.audio.and_then(|(index, plan)| {
        let stream = info.streams.iter().find(|stream| stream.index == index)?;
        match plan {
            AudioPlan::Copy => Some((
                audio_codec(&stream.codec, stream.profile.as_deref())?,
                stream.bit_rate.unwrap_or_default(),
            )),
            AudioPlan::Encode {
                codec, bit_rate, ..
            } => Some((encoded_audio(codec), bit_rate)),
        }
    });
    let (video_codec, video_rate, width, height, range) = match &output.video {
        VideoPlan::Copy => (
            copied_video(stream, video)?,
            info.bit_rate.unwrap_or_else(|| {
                u64::from(video.width)
                    .saturating_mul(u64::from(video.height))
                    .saturating_mul(ESTIMATED_BITS_PER_PIXEL)
            }),
            video.width,
            video.height,
            range_name(video.range),
        ),
        VideoPlan::Encode(encode) => (
            encoded_video(encode.codec, encode.height, encode.max_level),
            encode.bit_rate,
            encode.width,
            encode.height,
            None,
        ),
    };
    let mut codecs = video_codec;
    if let Some((name, _)) = audio {
        codecs.push(',');
        codecs.push_str(name);
    }
    let audio_rate = match output.video {
        VideoPlan::Copy => 0,
        VideoPlan::Encode(_) => audio.map_or(0, |(_, rate)| rate),
    };
    Some(Variant {
        bandwidth: video_rate.saturating_add(audio_rate).max(1),
        codecs,
        width,
        height,
        range,
    })
}

pub fn master_playlist(variant: &Variant, uri: &str) -> String {
    let mut text = String::new();
    let _ = writeln!(text, "#EXTM3U");
    let _ = write!(
        text,
        "#EXT-X-STREAM-INF:BANDWIDTH={},CODECS=\"{}\",RESOLUTION={}x{}",
        variant.bandwidth, variant.codecs, variant.width, variant.height
    );
    if let Some(range) = variant.range {
        let _ = write!(text, ",VIDEO-RANGE={range}");
    }
    let _ = writeln!(text);
    let _ = writeln!(text, "{uri}");
    text
}
