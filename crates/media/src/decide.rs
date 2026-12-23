use std::iter::once;

use crabby_config::{Encoder, media};

use crate::info::{Audio, Kind, MediaInfo, Range, StreamInfo, Subtitle, Video};
use crate::profile::{
    CodecType, ConditionType, Context, DeliveryMethod, DeviceProfile, ProfileCondition,
    ProfileType, Property, Protocol, TranscodingProfile, listed,
};

pub(crate) const IMAGE_CODECS: [&str; 5] = ["mjpeg", "png", "bmp", "gif", "webp"];
const EFFICIENT_CODECS: [&str; 3] = ["hevc", "av1", "vp9"];
const EFFICIENCY_NUMERATOR: u64 = 3;
const EFFICIENCY_DENOMINATOR: u64 = 2;
const MINIMUM_VIDEO_BITRATE: u64 = 400_000;
const AUDIO_BITRATE_PER_CHANNEL: u64 = 96_000;
const STEREO: u16 = 2;
const TS_VIDEO: [&str; 3] = ["h264", "hevc", "mpeg2video"];
const FMP4_VIDEO: [&str; 4] = ["h264", "hevc", "av1", "vp9"];
const TS_AUDIO: [&str; 4] = ["aac", "ac3", "eac3", "mp3"];
const FMP4_AUDIO: [&str; 7] = ["aac", "ac3", "eac3", "mp3", "opus", "flac", "alac"];
const TEXT_FORMATS: [&str; 6] = ["vtt", "webvtt", "srt", "subrip", "ass", "ssa"];

struct Rung {
    height: u32,
    minimum: u64,
    typical: u64,
}

const LADDER: [Rung; 5] = [
    Rung {
        height: 2160,
        minimum: 12_000_000,
        typical: 25_000_000,
    },
    Rung {
        height: 1440,
        minimum: 7_000_000,
        typical: 14_000_000,
    },
    Rung {
        height: 1080,
        minimum: 3_500_000,
        typical: 8_000_000,
    },
    Rung {
        height: 720,
        minimum: 1_500_000,
        typical: 4_000_000,
    },
    Rung {
        height: 480,
        minimum: 0,
        typical: 1_500_000,
    },
];

struct AudioEncoder {
    codec: AudioCodec,
    max_channels: u16,
    max_bitrate: u64,
}

const AAC_CHANNELS_WITHOUT_LAYOUT: u16 = 7;

const AUDIO_ENCODERS: [AudioEncoder; 6] = [
    AudioEncoder {
        codec: AudioCodec::Aac,
        max_channels: 8,
        max_bitrate: 640_000,
    },
    AudioEncoder {
        codec: AudioCodec::Ac3,
        max_channels: 6,
        max_bitrate: 640_000,
    },
    AudioEncoder {
        codec: AudioCodec::Eac3,
        max_channels: 6,
        max_bitrate: 1_536_000,
    },
    AudioEncoder {
        codec: AudioCodec::Mp3,
        max_channels: 2,
        max_bitrate: 320_000,
    },
    AudioEncoder {
        codec: AudioCodec::Opus,
        max_channels: 8,
        max_bitrate: 512_000,
    },
    AudioEncoder {
        codec: AudioCodec::Flac,
        max_channels: 8,
        max_bitrate: u64::MAX,
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    ContainerNotSupported,
    VideoCodecNotSupported,
    AudioCodecNotSupported,
    SubtitleCodecNotSupported,
    SecondaryAudioNotSupported,
    VideoProfileNotSupported,
    VideoLevelNotSupported,
    VideoResolutionNotSupported,
    VideoBitDepthNotSupported,
    VideoFramerateNotSupported,
    RefFramesNotSupported,
    AnamorphicVideoNotSupported,
    InterlacedVideoNotSupported,
    AudioChannelsNotSupported,
    AudioProfileNotSupported,
    AudioSampleRateNotSupported,
    AudioBitDepthNotSupported,
    ContainerBitrateExceedsLimit,
    VideoBitrateNotSupported,
    AudioBitrateNotSupported,
    UnknownVideoStreamInfo,
    UnknownAudioStreamInfo,
    VideoRangeTypeNotSupported,
    VideoCodecTagNotSupported,
    StreamCountExceedsLimit,
    VideoRotationNotSupported,
}

impl Reason {
    pub const fn name(self) -> &'static str {
        match self {
            Self::ContainerNotSupported => "ContainerNotSupported",
            Self::VideoCodecNotSupported => "VideoCodecNotSupported",
            Self::AudioCodecNotSupported => "AudioCodecNotSupported",
            Self::SubtitleCodecNotSupported => "SubtitleCodecNotSupported",
            Self::SecondaryAudioNotSupported => "SecondaryAudioNotSupported",
            Self::VideoProfileNotSupported => "VideoProfileNotSupported",
            Self::VideoLevelNotSupported => "VideoLevelNotSupported",
            Self::VideoResolutionNotSupported => "VideoResolutionNotSupported",
            Self::VideoBitDepthNotSupported => "VideoBitDepthNotSupported",
            Self::VideoFramerateNotSupported => "VideoFramerateNotSupported",
            Self::RefFramesNotSupported => "RefFramesNotSupported",
            Self::AnamorphicVideoNotSupported => "AnamorphicVideoNotSupported",
            Self::InterlacedVideoNotSupported => "InterlacedVideoNotSupported",
            Self::AudioChannelsNotSupported => "AudioChannelsNotSupported",
            Self::AudioProfileNotSupported => "AudioProfileNotSupported",
            Self::AudioSampleRateNotSupported => "AudioSampleRateNotSupported",
            Self::AudioBitDepthNotSupported => "AudioBitDepthNotSupported",
            Self::ContainerBitrateExceedsLimit => "ContainerBitrateExceedsLimit",
            Self::VideoBitrateNotSupported => "VideoBitrateNotSupported",
            Self::AudioBitrateNotSupported => "AudioBitrateNotSupported",
            Self::UnknownVideoStreamInfo => "UnknownVideoStreamInfo",
            Self::UnknownAudioStreamInfo => "UnknownAudioStreamInfo",
            Self::VideoRangeTypeNotSupported => "VideoRangeTypeNotSupported",
            Self::VideoCodecTagNotSupported => "VideoCodecTagNotSupported",
            Self::StreamCountExceedsLimit => "StreamCountExceedsLimit",
            Self::VideoRotationNotSupported => "VideoRotationNotSupported",
        }
    }

    const fn of(property: Property) -> Self {
        match property {
            Property::AudioChannels => Self::AudioChannelsNotSupported,
            Property::AudioBitrate => Self::AudioBitrateNotSupported,
            Property::AudioProfile => Self::AudioProfileNotSupported,
            Property::AudioSampleRate => Self::AudioSampleRateNotSupported,
            Property::AudioBitDepth => Self::AudioBitDepthNotSupported,
            Property::IsSecondaryAudio => Self::SecondaryAudioNotSupported,
            Property::Width | Property::Height => Self::VideoResolutionNotSupported,
            Property::VideoBitDepth => Self::VideoBitDepthNotSupported,
            Property::VideoBitrate => Self::VideoBitrateNotSupported,
            Property::VideoFramerate => Self::VideoFramerateNotSupported,
            Property::VideoLevel => Self::VideoLevelNotSupported,
            Property::VideoProfile => Self::VideoProfileNotSupported,
            Property::VideoRangeType => Self::VideoRangeTypeNotSupported,
            Property::IsAnamorphic => Self::AnamorphicVideoNotSupported,
            Property::IsInterlaced => Self::InterlacedVideoNotSupported,
            Property::RefFrames => Self::RefFramesNotSupported,
            Property::VideoCodecTag => Self::VideoCodecTagNotSupported,
            Property::VideoRotation => Self::VideoRotationNotSupported,
            Property::NumAudioStreams | Property::NumVideoStreams | Property::NumStreams => {
                Self::StreamCountExceedsLimit
            }
            Property::IsAvc => Self::VideoCodecNotSupported,
            Property::Has64BitOffsets
            | Property::PacketLength
            | Property::VideoTimestamp
            | Property::Other => Self::ContainerNotSupported,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    DirectPlay,
    DirectStream,
    Transcode,
}

impl Method {
    pub const fn name(self) -> &'static str {
        match self {
            Self::DirectPlay => "DirectPlay",
            Self::DirectStream => "DirectStream",
            Self::Transcode => "Transcode",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Segments {
    Ts,
    Fmp4,
}

impl Segments {
    fn of(container: &str) -> Option<Self> {
        match container.trim().to_ascii_lowercase().as_str() {
            "ts" | "mpegts" => Some(Self::Ts),
            "mp4" | "fmp4" => Some(Self::Fmp4),
            _ => None,
        }
    }

    const fn video(self) -> &'static [&'static str] {
        match self {
            Self::Ts => &TS_VIDEO,
            Self::Fmp4 => &FMP4_VIDEO,
        }
    }

    const fn audio(self) -> &'static [&'static str] {
        match self {
            Self::Ts => &TS_AUDIO,
            Self::Fmp4 => &FMP4_AUDIO,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoCodec {
    H264,
    Hevc,
}

impl VideoCodec {
    pub const fn name(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioCodec {
    Aac,
    Ac3,
    Eac3,
    Mp3,
    Opus,
    Flac,
}

impl AudioCodec {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Aac => "aac",
            Self::Ac3 => "ac3",
            Self::Eac3 => "eac3",
            Self::Mp3 => "mp3",
            Self::Opus => "opus",
            Self::Flac => "flac",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Allow {
    pub direct_play: bool,
    pub direct_stream: bool,
    pub transcode: bool,
    pub video_copy: bool,
    pub audio_copy: bool,
}

impl Default for Allow {
    fn default() -> Self {
        Self {
            direct_play: true,
            direct_stream: true,
            transcode: true,
            video_copy: true,
            audio_copy: true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Request<'a> {
    pub profile: &'a DeviceProfile,
    pub audio: Option<usize>,
    pub subtitle: Option<usize>,
    pub max_bitrate: Option<u64>,
    pub max_audio_channels: Option<u16>,
    pub burn_in: bool,
    pub allow: Allow,
    pub encoder: Encoder,
    pub max_text_reads: Option<u32>,
}

impl<'a> Request<'a> {
    pub fn new(profile: &'a DeviceProfile) -> Self {
        Self {
            profile,
            audio: None,
            subtitle: None,
            max_bitrate: None,
            max_audio_channels: None,
            burn_in: false,
            allow: Allow::default(),
            encoder: media::ENCODER,
            max_text_reads: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct VideoEncode {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub bit_rate: u64,
    pub max_level: Option<i32>,
    pub max_frame_rate: Option<f64>,
    pub tone_map: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum VideoPlan {
    Copy,
    Encode(VideoEncode),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioPlan {
    Copy,
    Encode {
        codec: AudioCodec,
        channels: u16,
        bit_rate: u64,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    pub segments: Segments,
    pub video: VideoPlan,
    pub audio: Option<(usize, AudioPlan)>,
    pub segment_seconds: u32,
    pub min_segments: u32,
    pub break_on_non_key_frames: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubtitleDelivery {
    pub index: usize,
    pub method: DeliveryMethod,
    pub format: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    pub method: Method,
    pub reasons: Vec<Reason>,
    pub audio: Option<usize>,
    pub output: Option<Output>,
    pub subtitle: Option<SubtitleDelivery>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unplayable {
    pub reasons: Vec<Reason>,
}

#[derive(Clone, Copy, Debug)]
enum Value<'a> {
    Number(f64),
    Text(&'a str),
    Flag(bool),
    Range(Range),
}

fn number(text: &str) -> Option<f64> {
    text.trim().parse().ok()
}

fn flag(text: &str) -> Option<bool> {
    let text = text.trim();
    if text.eq_ignore_ascii_case("true") {
        Some(true)
    } else if text.eq_ignore_ascii_case("false") {
        Some(false)
    } else {
        None
    }
}

const fn fallback(range: Range) -> Option<Range> {
    match range {
        Range::DoviWithHdr10 => Some(Range::Hdr10),
        Range::DoviWithHlg => Some(Range::Hlg),
        Range::DoviWithSdr => Some(Range::Sdr),
        _ => None,
    }
}

impl Value<'_> {
    fn equals(self, text: &str) -> bool {
        let text = text.trim();
        match self {
            Self::Number(value) => number(text) == Some(value),
            Self::Text(value) => value.eq_ignore_ascii_case(text),
            Self::Flag(value) => flag(text) == Some(value),
            Self::Range(range) => once(range)
                .chain(fallback(range))
                .any(|range| range.name().eq_ignore_ascii_case(text)),
        }
    }

    const fn number(self) -> Option<f64> {
        match self {
            Self::Number(value) => Some(value),
            _ => None,
        }
    }
}

fn holds(condition: &ProfileCondition, value: Option<Value>) -> bool {
    let Some(value) = value else {
        return !condition.is_required;
    };
    let expected = condition.value.as_deref().unwrap_or_default();
    let compare = |order: fn(f64, f64) -> bool| {
        value
            .number()
            .zip(number(expected))
            .is_some_and(|(value, limit)| order(value, limit))
    };
    match condition.condition {
        ConditionType::Equals => value.equals(expected),
        ConditionType::NotEquals => !value.equals(expected),
        ConditionType::EqualsAny => expected.split('|').any(|item| value.equals(item)),
        ConditionType::LessThanEqual => compare(|value, limit| value <= limit),
        ConditionType::GreaterThanEqual => compare(|value, limit| value >= limit),
        ConditionType::Other => true,
    }
}

fn aliases(codec: &str) -> &'static [&'static str] {
    match codec {
        "hevc" => &["h265"],
        "h264" => &["avc"],
        "mpeg2video" => &["mpeg2"],
        "subrip" => &["srt"],
        "webvtt" => &["vtt"],
        "hdmv_pgs_subtitle" => &["pgssub", "pgs"],
        "dvd_subtitle" => &["dvdsub"],
        "dvb_subtitle" => &["dvbsub"],
        _ => &[],
    }
}

fn codec_names(codec: &str) -> impl Iterator<Item = &str> + Clone {
    once(codec).chain(aliases(codec).iter().copied())
}

pub fn container_names(format: &str) -> Vec<&str> {
    let parts: Vec<&str> = format.split(',').map(str::trim).collect();
    if parts.contains(&"matroska") {
        return vec!["mkv", "matroska"];
    }
    let mut names = parts.clone();
    if parts.contains(&"mpegts") {
        names.extend(["ts", "m2ts"]);
    }
    if parts.contains(&"mp4") {
        names.push("m4v");
    }
    names
}

pub fn primary_audio(info: &MediaInfo) -> Option<usize> {
    let audio = || {
        info.streams
            .iter()
            .filter(|stream| matches!(stream.kind, Kind::Audio(_)))
    };
    audio()
        .find(|stream| stream.default)
        .or_else(|| audio().next())
        .map(|stream| stream.index)
}

struct Source<'a> {
    info: &'a MediaInfo,
    containers: Vec<&'a str>,
    video_stream: &'a StreamInfo,
    video: &'a Video,
    audio: Option<(&'a StreamInfo, &'a Audio)>,
    secondary_audio: bool,
}

fn count(info: &MediaInfo, wanted: fn(&Kind) -> bool) -> f64 {
    f64::from(
        u32::try_from(
            info.streams
                .iter()
                .filter(|stream| wanted(&stream.kind))
                .count(),
        )
        .unwrap_or(u32::MAX),
    )
}

impl<'a> Source<'a> {
    fn new(info: &'a MediaInfo, audio: Option<usize>) -> Option<Self> {
        let (video_stream, video) = info.streams.iter().find_map(|stream| match &stream.kind {
            Kind::Video(video) if !IMAGE_CODECS.contains(&stream.codec.as_str()) => {
                Some((stream, video))
            }
            _ => None,
        })?;
        let primary = primary_audio(info);
        let chosen = audio.or(primary);
        let audio = chosen.and_then(|index| {
            info.streams.iter().find_map(|stream| match &stream.kind {
                Kind::Audio(audio) if stream.index == index => Some((stream, audio)),
                _ => None,
            })
        });
        Some(Self {
            info,
            containers: container_names(&info.format),
            video_stream,
            video,
            secondary_audio: audio.is_some_and(|(stream, _)| Some(stream.index) != primary),
            audio,
        })
    }

    fn bit_rate(&self) -> Option<u64> {
        self.info.bit_rate.or_else(|| {
            let sum: u64 = self
                .info
                .streams
                .iter()
                .filter_map(|stream| stream.bit_rate)
                .sum();
            (sum > 0).then_some(sum)
        })
    }

    fn video_bit_rate(&self) -> Option<u64> {
        self.video_stream.bit_rate.or_else(|| {
            let audio: u64 = self
                .info
                .streams
                .iter()
                .filter(|stream| matches!(stream.kind, Kind::Audio(_)))
                .filter_map(|stream| stream.bit_rate)
                .sum();
            self.info
                .bit_rate
                .map(|total| total.saturating_sub(audio))
                .filter(|rate| *rate > 0)
        })
    }

    fn value(&self, property: Property) -> Option<Value<'a>> {
        let audio = self.audio;
        let video = self.video;
        let wide = |value: u64| Value::Number(value as f64);
        match property {
            Property::AudioChannels => {
                audio.map(|(_, audio)| Value::Number(f64::from(audio.channels)))
            }
            Property::AudioBitrate => audio.and_then(|(stream, _)| stream.bit_rate).map(wide),
            Property::AudioProfile => audio
                .and_then(|(stream, _)| stream.profile.as_deref())
                .map(Value::Text),
            Property::AudioSampleRate => audio
                .map(|(_, audio)| audio.sample_rate)
                .filter(|rate| *rate > 0)
                .map(|rate| Value::Number(f64::from(rate))),
            Property::AudioBitDepth => audio
                .and_then(|(_, audio)| audio.bit_depth)
                .map(|depth| Value::Number(f64::from(depth))),
            Property::IsSecondaryAudio => audio.map(|_| Value::Flag(self.secondary_audio)),
            Property::Width => (video.width > 0).then(|| Value::Number(f64::from(video.width))),
            Property::Height => (video.height > 0).then(|| Value::Number(f64::from(video.height))),
            Property::VideoBitDepth => video.bit_depth.map(|depth| Value::Number(f64::from(depth))),
            Property::VideoBitrate => self.video_bit_rate().map(wide),
            Property::VideoFramerate => video.frame_rate.map(Value::Number),
            Property::VideoLevel => video.level.map(|level| Value::Number(f64::from(level))),
            Property::VideoProfile => self.video_stream.profile.as_deref().map(Value::Text),
            Property::VideoRangeType => Some(Value::Range(video.range)),
            Property::IsInterlaced => Some(Value::Flag(video.interlaced)),
            Property::IsAnamorphic => video.anamorphic.map(Value::Flag),
            Property::VideoCodecTag => video.codec_tag.as_deref().map(Value::Text),
            Property::NumAudioStreams => Some(Value::Number(count(self.info, |kind| {
                matches!(kind, Kind::Audio(_))
            }))),
            Property::NumVideoStreams => Some(Value::Number(count(self.info, |kind| {
                matches!(kind, Kind::Video(_))
            }))),
            Property::NumStreams => Some(Value::Number(count(self.info, |kind| {
                matches!(kind, Kind::Video(_) | Kind::Audio(_) | Kind::Subtitle(_))
            }))),
            _ => None,
        }
    }

    fn check(&self, conditions: &[ProfileCondition], reasons: &mut Vec<Reason>) -> bool {
        let mut ok = true;
        for condition in conditions {
            if !holds(condition, self.value(condition.property)) {
                ok = false;
                add(reasons, Reason::of(condition.property));
            }
        }
        ok
    }

    fn all(&self, conditions: &[ProfileCondition]) -> bool {
        conditions
            .iter()
            .all(|condition| holds(condition, self.value(condition.property)))
    }

    fn codec_conditions(
        &self,
        profile: &DeviceProfile,
        kind: CodecType,
        codec: &str,
        containers: &[&str],
        reasons: &mut Vec<Reason>,
    ) -> bool {
        let mut ok = true;
        for codec_profile in &profile.codec_profiles {
            if codec_profile.kind == kind
                && listed(codec_profile.codec.as_deref(), codec_names(codec))
                && listed(
                    codec_profile.container.as_deref(),
                    containers.iter().copied(),
                )
                && self.all(&codec_profile.apply_conditions)
            {
                ok &= self.check(&codec_profile.conditions, reasons);
            }
        }
        ok
    }

    fn cap(
        &self,
        profile: &DeviceProfile,
        kind: CodecType,
        codec: &str,
        container: &str,
        property: Property,
    ) -> Option<f64> {
        profile
            .codec_profiles
            .iter()
            .filter(|codec_profile| {
                codec_profile.kind == kind
                    && listed(codec_profile.codec.as_deref(), codec_names(codec))
                    && listed(codec_profile.container.as_deref(), once(container))
                    && self.all(&codec_profile.apply_conditions)
            })
            .flat_map(|codec_profile| &codec_profile.conditions)
            .filter(|condition| {
                condition.property == property
                    && matches!(
                        condition.condition,
                        ConditionType::LessThanEqual | ConditionType::Equals
                    )
            })
            .filter_map(|condition| number(condition.value.as_deref().unwrap_or_default()))
            .reduce(f64::min)
    }
}

fn add(reasons: &mut Vec<Reason>, reason: Reason) {
    if !reasons.contains(&reason) {
        reasons.push(reason);
    }
}

fn limit(request: &Request) -> Option<u64> {
    [request.max_bitrate, request.profile.max_streaming_bitrate]
        .into_iter()
        .flatten()
        .filter(|limit| *limit > 0)
        .min()
}

enum Target<'a> {
    Source(&'a [&'a str]),
    Hls { manifest: bool, container: &'a str },
}

fn too_slow(stream: &StreamInfo, max_reads: Option<u32>) -> bool {
    matches!(
        (&stream.kind, max_reads),
        (Kind::Subtitle(Subtitle { reads: Some(reads), .. }), Some(max)) if *reads > max
    )
}

fn deliver(request: &Request<'_>, stream: &StreamInfo, target: &Target) -> SubtitleDelivery {
    let profile = request.profile;
    let text = matches!(stream.kind, Kind::Subtitle(subtitle) if subtitle.text);
    let encode = SubtitleDelivery {
        index: stream.index,
        method: DeliveryMethod::Encode,
        format: stream.codec.clone(),
    };
    if request.burn_in {
        return encode;
    }
    let containers: Vec<&str> = match target {
        Target::Source(containers) => containers.to_vec(),
        Target::Hls { container, .. } => vec![container],
    };
    let usable: Vec<_> = profile
        .subtitle_profiles
        .iter()
        .filter(|subtitle| {
            listed(
                subtitle.language.as_deref(),
                stream.language.as_deref().into_iter(),
            ) && listed(subtitle.container.as_deref(), containers.iter().copied())
        })
        .filter_map(|subtitle| {
            let format = subtitle.format.as_deref()?.trim();
            (!format.is_empty()).then(|| (subtitle.method, format.to_ascii_lowercase()))
        })
        .collect();
    let exact =
        |format: &str| codec_names(&stream.codec).any(|name| name.eq_ignore_ascii_case(format));
    let convertible = |format: &str| text && TEXT_FORMATS.contains(&format);
    let found = |method: DeliveryMethod, accept: &dyn Fn(&str) -> bool| {
        usable
            .iter()
            .find(|(candidate, format)| *candidate == method && accept(format))
            .map(|(method, format)| SubtitleDelivery {
                index: stream.index,
                method: *method,
                format: format.clone(),
            })
    };
    let manifest = matches!(target, Target::Hls { manifest: true, .. });
    let embedded = matches!(target, Target::Source(_))
        .then(|| found(DeliveryMethod::Embed, &exact))
        .flatten();
    if too_slow(stream, request.max_text_reads) {
        return embedded.unwrap_or(encode);
    }
    embedded
        .or_else(|| found(DeliveryMethod::External, &exact))
        .or_else(|| {
            manifest
                .then(|| found(DeliveryMethod::Hls, &convertible))
                .flatten()
        })
        .or_else(|| found(DeliveryMethod::External, &convertible))
        .unwrap_or(encode)
}

fn direct_play(source: &Source, request: &Request, reasons: &mut Vec<Reason>) -> bool {
    let profile = request.profile;
    let video_codec = source.video_stream.codec.as_str();
    let audio_codec = source.audio.map(|(stream, _)| stream.codec.as_str());
    let containers = source.containers.as_slice();
    let in_container: Vec<_> = profile
        .direct_play_profiles
        .iter()
        .filter(|play| play.kind == ProfileType::Video)
        .filter(|play| listed(Some(&play.container), containers.iter().copied()))
        .collect();
    let with_video: Vec<_> = in_container
        .iter()
        .filter(|play| listed(play.video_codec.as_deref(), codec_names(video_codec)))
        .collect();
    let mut ok = true;
    if in_container.is_empty() {
        ok = false;
        add(reasons, Reason::ContainerNotSupported);
    } else if with_video.is_empty() {
        ok = false;
        add(reasons, Reason::VideoCodecNotSupported);
    } else if let Some(audio_codec) = audio_codec
        && !with_video
            .iter()
            .any(|play| listed(play.audio_codec.as_deref(), codec_names(audio_codec)))
    {
        ok = false;
        add(reasons, Reason::AudioCodecNotSupported);
    }
    for container in &profile.container_profiles {
        if container.kind == ProfileType::Video
            && listed(container.container.as_deref(), containers.iter().copied())
        {
            ok &= source.check(&container.conditions, reasons);
        }
    }
    ok &= source.codec_conditions(profile, CodecType::Video, video_codec, containers, reasons);
    if let Some(audio_codec) = audio_codec {
        ok &= source.codec_conditions(
            profile,
            CodecType::VideoAudio,
            audio_codec,
            containers,
            reasons,
        );
    }
    if let (Some(limit), Some(rate)) = (limit(request), source.bit_rate())
        && rate > limit
    {
        ok = false;
        add(reasons, Reason::ContainerBitrateExceedsLimit);
    }
    ok
}

fn transcoding<'a>(
    source: &Source,
    profile: &'a DeviceProfile,
) -> Option<(&'a TranscodingProfile, Segments)> {
    profile.transcoding_profiles.iter().find_map(|transcoding| {
        let segments = Segments::of(&transcoding.container)?;
        (transcoding.kind == ProfileType::Video
            && transcoding.context == Context::Streaming
            && transcoding.protocol == Protocol::Hls
            && source.all(&transcoding.conditions))
        .then_some((transcoding, segments))
    })
}

fn listed_items(list: &str) -> impl Iterator<Item = &str> {
    list.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
}

fn video_encoder(list: &str, encoder: Encoder) -> Option<VideoCodec> {
    let mut listed =
        listed_items(list).filter_map(|item| match item.to_ascii_lowercase().as_str() {
            "h264" | "avc" => Some(VideoCodec::H264),
            "hevc" | "h265" => Some(VideoCodec::Hevc),
            _ => None,
        });
    let first = listed.next()?;
    let software_h264 =
        encoder == Encoder::Software && listed.any(|codec| codec == VideoCodec::H264);
    Some(if software_h264 {
        VideoCodec::H264
    } else {
        first
    })
}

fn audio_encoder(list: &str) -> Option<&'static AudioEncoder> {
    listed_items(list).find_map(|item| {
        AUDIO_ENCODERS
            .iter()
            .find(|encoder| encoder.codec.name().eq_ignore_ascii_case(item))
    })
}

fn typical(height: u32) -> u64 {
    LADDER
        .iter()
        .find(|rung| rung.height <= height)
        .unwrap_or(&LADDER[LADDER.len() - 1])
        .typical
}

fn height_for(bit_rate: u64) -> u32 {
    LADDER
        .iter()
        .find(|rung| bit_rate >= rung.minimum)
        .unwrap_or(&LADDER[LADDER.len() - 1])
        .height
}

fn even(value: f64) -> u32 {
    let rounded = (value / 2.0).round() * 2.0;
    if rounded < 2.0 { 2 } else { rounded as u32 }
}

fn scaled(width: u32, height: u32, max_width: Option<f64>, max_height: Option<f64>) -> (u32, u32) {
    let (width, height) = (f64::from(width), f64::from(height));
    let scale = [
        max_width.map(|max| max / width),
        max_height.map(|max| max / height),
    ]
    .into_iter()
    .flatten()
    .fold(1.0_f64, f64::min);
    (even(width * scale), even(height * scale))
}

fn audio_channel_limit(request: &Request, transcoding: &TranscodingProfile) -> Option<u16> {
    let from_profile = transcoding
        .max_audio_channels
        .as_deref()
        .and_then(|text| text.trim().parse::<u16>().ok());
    [from_profile, request.max_audio_channels]
        .into_iter()
        .flatten()
        .filter(|channels| *channels > 0)
        .min()
}

pub fn decide(info: &MediaInfo, request: &Request) -> Result<Decision, Unplayable> {
    let decided = decide_once(info, request);
    match (&decided, request.max_text_reads) {
        (Err(_), Some(_)) => decide_once(
            info,
            &Request {
                max_text_reads: None,
                ..request.clone()
            },
        ),
        _ => decided,
    }
}

fn decide_once(info: &MediaInfo, request: &Request) -> Result<Decision, Unplayable> {
    let Some(mut source) = Source::new(info, request.audio) else {
        return Err(Unplayable {
            reasons: vec![Reason::UnknownVideoStreamInfo],
        });
    };
    let profile = request.profile;
    let audio_index = source.audio.map(|(stream, _)| stream.index);
    let subtitle = request.subtitle.and_then(|index| {
        info.streams
            .iter()
            .find(|stream| stream.index == index && matches!(stream.kind, Kind::Subtitle(_)))
    });
    let mut reasons = Vec::new();
    if request.allow.direct_play {
        let delivery =
            subtitle.map(|stream| deliver(request, stream, &Target::Source(&source.containers)));
        let subtitle_ok = delivery
            .as_ref()
            .is_none_or(|delivery| delivery.method != DeliveryMethod::Encode);
        if !subtitle_ok {
            add(&mut reasons, Reason::SubtitleCodecNotSupported);
        }
        if direct_play(&source, request, &mut reasons) && subtitle_ok {
            return Ok(Decision {
                method: Method::DirectPlay,
                reasons: Vec::new(),
                audio: audio_index,
                output: None,
                subtitle: delivery,
            });
        }
    }
    source.secondary_audio = false;
    let Some((transcoding, segments)) = transcoding(&source, profile) else {
        return Err(Unplayable { reasons });
    };
    let container = transcoding.container.trim();
    let delivery = subtitle.map(|stream| {
        deliver(
            request,
            stream,
            &Target::Hls {
                manifest: transcoding.enable_subtitles_in_manifest,
                container,
            },
        )
    });
    let burn = delivery
        .as_ref()
        .is_some_and(|delivery| delivery.method == DeliveryMethod::Encode);
    if burn && !request.burn_in {
        add(&mut reasons, Reason::SubtitleCodecNotSupported);
    }
    let limit = limit(request);
    let copy_allowed = request.allow.direct_stream && !burn;
    let video_copy = copy_allowed
        && request.allow.video_copy
        && video_copyable(&source, request, transcoding, segments, limit, &mut reasons);
    let channel_limit = audio_channel_limit(request, transcoding);
    let audio_copy = source.audio.map(|(stream, audio)| {
        request.allow.direct_stream
            && request.allow.audio_copy
            && audio_copyable(
                &source,
                profile,
                transcoding,
                segments,
                (stream, audio),
                channel_limit,
                &mut reasons,
            )
    });
    let needs_encode = !video_copy || audio_copy == Some(false);
    if needs_encode && !request.allow.transcode {
        return Err(Unplayable { reasons });
    }
    let audio = match (source.audio, audio_copy) {
        (Some((stream, _)), Some(true)) => Some((stream.index, AudioPlan::Copy)),
        (Some((stream, audio)), _) => {
            let Some(plan) = audio_plan(&source, profile, transcoding, audio, channel_limit) else {
                add(&mut reasons, Reason::AudioCodecNotSupported);
                return Err(Unplayable { reasons });
            };
            Some((stream.index, plan))
        }
        (None, _) => None,
    };
    let video = if video_copy {
        VideoPlan::Copy
    } else {
        let audio_bit_rate = match audio {
            Some((_, AudioPlan::Encode { bit_rate, .. })) => Some(bit_rate),
            Some((_, AudioPlan::Copy)) => source.audio.and_then(|(stream, _)| stream.bit_rate),
            None => None,
        };
        let Some(encode) = video_plan(
            &source,
            profile,
            transcoding,
            limit,
            audio_bit_rate,
            request.encoder,
        ) else {
            add(&mut reasons, Reason::VideoCodecNotSupported);
            return Err(Unplayable { reasons });
        };
        VideoPlan::Encode(encode)
    };
    let method = if video_copy && audio_copy != Some(false) {
        Method::DirectStream
    } else {
        Method::Transcode
    };
    Ok(Decision {
        method,
        reasons,
        audio: audio_index,
        output: Some(Output {
            segments,
            video,
            audio,
            segment_seconds: if transcoding.segment_length > 0 {
                transcoding.segment_length
            } else {
                media::SEGMENT_SECONDS
            },
            min_segments: transcoding.min_segments,
            break_on_non_key_frames: transcoding.break_on_non_key_frames.unwrap_or(false),
        }),
        subtitle: delivery,
    })
}

fn video_copyable(
    source: &Source,
    request: &Request,
    transcoding: &TranscodingProfile,
    segments: Segments,
    limit: Option<u64>,
    reasons: &mut Vec<Reason>,
) -> bool {
    let codec = source.video_stream.codec.as_str();
    if !listed(Some(&transcoding.video_codec), codec_names(codec))
        || !segments.video().contains(&codec)
    {
        add(reasons, Reason::VideoCodecNotSupported);
        return false;
    }
    let mut ok = source.codec_conditions(
        request.profile,
        CodecType::Video,
        codec,
        &[transcoding.container.trim()],
        reasons,
    );
    if let (Some(limit), Some(rate)) = (limit, source.bit_rate())
        && rate > limit
    {
        ok = false;
        add(reasons, Reason::ContainerBitrateExceedsLimit);
    }
    ok
}

fn audio_copyable(
    source: &Source,
    profile: &DeviceProfile,
    transcoding: &TranscodingProfile,
    segments: Segments,
    (stream, audio): (&StreamInfo, &Audio),
    channel_limit: Option<u16>,
    reasons: &mut Vec<Reason>,
) -> bool {
    let codec = stream.codec.as_str();
    if !listed(Some(&transcoding.audio_codec), codec_names(codec))
        || !segments.audio().contains(&codec)
    {
        add(reasons, Reason::AudioCodecNotSupported);
        return false;
    }
    let mut ok = source.codec_conditions(
        profile,
        CodecType::VideoAudio,
        codec,
        &[transcoding.container.trim()],
        reasons,
    );
    if channel_limit.is_some_and(|limit| audio.channels > limit) {
        ok = false;
        add(reasons, Reason::AudioChannelsNotSupported);
    }
    ok
}

fn audio_plan(
    source: &Source,
    profile: &DeviceProfile,
    transcoding: &TranscodingProfile,
    audio: &Audio,
    channel_limit: Option<u16>,
) -> Option<AudioPlan> {
    let encoder = audio_encoder(&transcoding.audio_codec)?;
    let container = transcoding.container.trim();
    let name = encoder.codec.name();
    let condition_limit = source
        .cap(
            profile,
            CodecType::VideoAudio,
            name,
            container,
            Property::AudioChannels,
        )
        .map(|channels| channels as u16);
    let channels = [
        Some(audio.channels.max(1)),
        channel_limit,
        condition_limit,
        Some(encoder.max_channels),
    ]
    .into_iter()
    .flatten()
    .min()
    .unwrap_or(STEREO)
    .max(1);
    let channels = if encoder.codec == AudioCodec::Aac && channels == AAC_CHANNELS_WITHOUT_LAYOUT {
        AAC_CHANNELS_WITHOUT_LAYOUT - 1
    } else {
        channels
    };
    let bit_rate_cap = source
        .cap(
            profile,
            CodecType::VideoAudio,
            name,
            container,
            Property::AudioBitrate,
        )
        .map(|rate| rate as u64);
    let bit_rate = [
        Some(u64::from(channels) * AUDIO_BITRATE_PER_CHANNEL),
        bit_rate_cap,
        Some(encoder.max_bitrate),
    ]
    .into_iter()
    .flatten()
    .min()
    .unwrap_or(AUDIO_BITRATE_PER_CHANNEL);
    Some(AudioPlan::Encode {
        codec: encoder.codec,
        channels,
        bit_rate,
    })
}

fn video_plan(
    source: &Source,
    profile: &DeviceProfile,
    transcoding: &TranscodingProfile,
    limit: Option<u64>,
    audio_bit_rate: Option<u64>,
    encoder: Encoder,
) -> Option<VideoEncode> {
    let codec = video_encoder(&transcoding.video_codec, encoder)?;
    let video = source.video;
    if video.width == 0 || video.height == 0 {
        return None;
    }
    let container = transcoding.container.trim();
    let cap = |property| source.cap(profile, CodecType::Video, codec.name(), container, property);
    let mut estimate = source
        .video_bit_rate()
        .unwrap_or_else(|| typical(video.height));
    if codec == VideoCodec::H264 && EFFICIENT_CODECS.contains(&source.video_stream.codec.as_str()) {
        estimate = estimate.saturating_mul(EFFICIENCY_NUMERATOR) / EFFICIENCY_DENOMINATOR;
    }
    let budget = limit.map(|limit| {
        limit
            .saturating_sub(audio_bit_rate.unwrap_or_default())
            .max(MINIMUM_VIDEO_BITRATE)
    });
    let bit_rate = [
        Some(estimate),
        budget,
        cap(Property::VideoBitrate).map(|rate| rate as u64),
    ]
    .into_iter()
    .flatten()
    .min()
    .unwrap_or(estimate)
    .max(MINIMUM_VIDEO_BITRATE);
    let ladder_height = f64::from(height_for(bit_rate));
    let max_height =
        cap(Property::Height).map_or(ladder_height, |height| height.min(ladder_height));
    let (width, height) = scaled(
        video.width,
        video.height,
        cap(Property::Width),
        Some(max_height),
    );
    Some(VideoEncode {
        codec,
        width,
        height,
        bit_rate,
        max_level: cap(Property::VideoLevel).map(|level| level as i32),
        max_frame_rate: cap(Property::VideoFramerate),
        tone_map: video.range.is_hdr(),
    })
}
