use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use crabby_config::{Encoder, media};
use ffmpeg::codec::threading;
use ffmpeg::format::context::{Output as Muxer, StreamIo};
use ffmpeg::util::color;
use ffmpeg::util::mathematics::Rescale;
use ffmpeg::{
    ChannelLayout, Dictionary, Packet, Rational, codec, decoder, encoder, filter, format, frame,
    picture,
};
use ffmpeg_next as ffmpeg;

use crate::decide::{AudioCodec, AudioPlan, Output, Segments, VideoCodec, VideoEncode, VideoPlan};
use crate::info::{Kind, MediaInfo};
use crate::overlay::{Burn, Layer, Overlay};
use crate::{Demuxer, Error, ffi, prime};

const MICROSECONDS: Rational = Rational(1, 1_000_000);
const IO_BUFFER_BYTES: usize = 64 * 1024;
const RECENT_LENGTHS: usize = 4;
const HEADROOM_DIVISOR: usize = 4;
const AUDIO_SAMPLE_RATE: i32 = 48_000;
pub(crate) const AUDIO_BASE: Rational = Rational(1, AUDIO_SAMPLE_RATE);
const AUDIO_OUTPUT: usize = 1;
const MAX_QUEUED_PACKETS: usize = 1024;
const MAX_HELD_PACKETS: usize = 4096;
const SOFTWARE_PRESET: &str = "veryfast";
const MAX_X264_THREADS: usize = 16;
const QSV_PRESET: &str = "veryfast";
const PROBE_H264: &str = "h264_qsv";
const PROBE_HEVC: &str = "hevc_qsv";
const PROBE_RETRY: Duration = Duration::from_secs(60);
const PROBE_WIDTH: u32 = 256;
const PROBE_HEIGHT: u32 = 144;
const PROBE_FRAME_RATE: i32 = 25;
const BUFFER_SECONDS: usize = 2;
const DEFAULT_FRAME_RATE: Rational = Rational(24, 1);
const TONEMAP: &str = "tonemapx=tonemap=bt2390:desat=0:peak=100:t=bt709:m=bt709:p=bt709";
const SOFTWARE_PIXELS: (&str, format::Pixel) = ("yuv420p", format::Pixel::YUV420P);
const QSV_PIXELS: (&str, format::Pixel) = ("nv12", format::Pixel::NV12);
const HEVC_TAG: [u8; 4] = *b"hvc1";
const NO_TAG: [u8; 4] = [0; 4];
const MP4_FLAGS: &str = "frag_custom+empty_moov+default_base_moof+skip_trailer+frag_discont";
const MAX_AC3_CHANNELS: u16 = 6;
const AC3_SAMPLE_RATES: [i32; 3] = [48_000, 44_100, 32_000];
const DEFAULT_AC3_BIT_RATE: u64 = 384_000;
const PRIMED_MP4_FLAGS: &str =
    "frag_custom+empty_moov+default_base_moof+skip_trailer+frag_discont+delay_moov";
const FRAGMENT_DURATION_MICROS: &str = "1000000";
const FRAGMENT_MAX_BYTES: &str = "4194304";
const CUT_TOLERANCE_MICROS: i64 = 2_000;
const H264_LEVEL_DIGITS: i32 = 10;

#[derive(Default)]
struct Written {
    data: Vec<u8>,
    recent_lengths: [usize; RECENT_LENGTHS],
    next_length: usize,
}

impl Written {
    fn expected_length(&self) -> usize {
        let largest = self
            .recent_lengths
            .iter()
            .copied()
            .max()
            .unwrap_or_default();
        largest.saturating_add(largest / HEADROOM_DIVISOR)
    }
}

#[derive(Clone, Default)]
pub(crate) struct Sink(Arc<Mutex<Written>>);

impl Write for Sink {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut written = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if written.data.capacity() == 0 {
            let expected = written.expected_length().max(data.len());
            written.data.reserve_exact(expected);
        }
        written.data.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Sink {
    pub(crate) fn take(&self) -> Bytes {
        let mut written = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let data = std::mem::take(&mut written.data);
        let slot = written.next_length;
        written.recent_lengths[slot] = data.len();
        written.next_length = (slot + 1) % RECENT_LENGTHS;
        Bytes::from(data.into_boxed_slice())
    }

    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .data
            .capacity()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub index: usize,
    pub data: Bytes,
}

#[derive(Clone)]
struct GraphSpec {
    plan: VideoEncode,
    interlaced: bool,
    source_rate: Option<f64>,
    pixels: &'static str,
}

struct VideoWork {
    decoder: decoder::Video,
    input_base: Rational,
    spec: GraphSpec,
    overlay: Option<Overlay>,
    graph: filter::Graph,
    encoder: encoder::Video,
    decoded: frame::Video,
    filtered: frame::Video,
    sink_base: Rational,
    forced: Vec<i64>,
    next_forced: usize,
}

pub(crate) struct Converter {
    graph: filter::Graph,
    sink_base: Rational,
    format: ffi::AudioFormat,
}

struct AudioWork {
    decoder: decoder::Audio,
    input_base: Rational,
    conversion: String,
    converter: Option<Converter>,
    framer: filter::Graph,
    encoder: encoder::Audio,
    decoded: frame::Audio,
    converted: frame::Audio,
    filtered: frame::Audio,
}

enum Work {
    Copy,
    Video(Box<VideoWork>),
    Audio(Box<AudioWork>),
}

struct Lane {
    input: usize,
    output: usize,
    input_base: Rational,
    base: Rational,
    output_base: Rational,
    offset: i64,
    video: bool,
    work: Work,
    queue: VecDeque<Packet>,
    done: bool,
    last_dts: Option<i64>,
}

impl Lane {
    fn micros(&self, value: i64) -> i64 {
        value.rescale(self.base, MICROSECONDS)
    }

    fn head_dts(&self) -> Option<i64> {
        self.queue
            .front()
            .map(|packet| self.micros(packet.dts().or(packet.pts()).unwrap_or(0)))
    }
}

pub struct Plan<'a> {
    pub output: &'a Output,
    pub starts: &'a [Duration],
    pub first: usize,
    pub encoder: Encoder,
    pub burn: Option<Burn>,
    pub cancel: Arc<AtomicBool>,
}

pub struct Session {
    demuxer: Demuxer,
    overlay_stream: Option<usize>,
    hold: Option<i64>,
    held: VecDeque<Packet>,
    early: VecDeque<Packet>,
    position: i64,
    offset: i64,
    bases: Vec<Rational>,
    muxer: Muxer,
    sink: Sink,
    cancel: Arc<AtomicBool>,
    starts: Vec<i64>,
    current: usize,
    first: i64,
    lanes: Vec<Lane>,
    segments: Segments,
    reorder: i64,
    video_delay: i64,
    init: Option<Bytes>,
    encoder: Option<&'static str>,
    finished: bool,
}

fn micros(duration: Duration) -> i64 {
    i64::try_from(duration.as_micros()).unwrap_or(i64::MAX)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hardware {
    pub h264: bool,
    pub hevc: bool,
}

impl Hardware {
    const ALL: Self = Self {
        h264: true,
        hevc: true,
    };

    fn probe() -> Self {
        if crate::init().is_err() {
            return Self {
                h264: false,
                hevc: false,
            };
        }
        Self {
            h264: hardware_encoder_opens(PROBE_H264),
            hevc: hardware_encoder_opens(PROBE_HEVC),
        }
    }
}

fn hardware_encoder_opens(name: &str) -> bool {
    let Some(codec) = encoder::find_by_name(name) else {
        return false;
    };
    let Ok(mut video) = codec::context::Context::new_with_codec(codec)
        .encoder()
        .video()
    else {
        return false;
    };
    if ffi::use_render_node(&mut video, crabby_config::RENDER_NODE).is_err() {
        return false;
    }
    video.set_width(PROBE_WIDTH);
    video.set_height(PROBE_HEIGHT);
    video.set_format(QSV_PIXELS.1);
    video.set_time_base(Rational(1, PROBE_FRAME_RATE));
    video.set_frame_rate(Some(Rational(PROBE_FRAME_RATE, 1)));
    video.open_as(codec).is_ok()
}

pub fn hardware() -> Hardware {
    static PROBED: Mutex<Option<(Hardware, Instant)>> = Mutex::new(None);
    let mut probed = PROBED.lock().unwrap_or_else(PoisonError::into_inner);
    match *probed {
        Some((Hardware::ALL, _)) => return Hardware::ALL,
        Some((found, at)) if at.elapsed() < PROBE_RETRY => return found,
        _ => {}
    }
    let found = Hardware::probe();
    *probed = Some((found, Instant::now()));
    found
}

pub fn usable_encoder() -> Encoder {
    decision_encoder(media::ENCODER, hardware)
}

pub fn session_encoder(output: &Output) -> Encoder {
    match &output.video {
        VideoPlan::Encode(plan) => plan_encoder(media::ENCODER, plan.codec, hardware),
        VideoPlan::Copy => media::ENCODER,
    }
}

pub(crate) fn decision_encoder(configured: Encoder, probe: impl FnOnce() -> Hardware) -> Encoder {
    if configured != Encoder::Qsv || probe() == Hardware::ALL {
        configured
    } else {
        Encoder::Software
    }
}

pub(crate) fn plan_encoder(
    configured: Encoder,
    codec: VideoCodec,
    probe: impl FnOnce() -> Hardware,
) -> Encoder {
    if configured != Encoder::Qsv {
        return configured;
    }
    let found = probe();
    let opens = match codec {
        VideoCodec::H264 => found.h264,
        VideoCodec::Hevc => found.hevc,
    };
    if opens { configured } else { Encoder::Software }
}

fn video_encoders(codec: VideoCodec, preferred: Encoder) -> Vec<(&'static str, Encoder)> {
    let software = match codec {
        VideoCodec::H264 => "libx264",
        VideoCodec::Hevc => "libx265",
    };
    let qsv = match codec {
        VideoCodec::H264 => "h264_qsv",
        VideoCodec::Hevc => "hevc_qsv",
    };
    match preferred {
        Encoder::Qsv => vec![(qsv, Encoder::Qsv), (software, Encoder::Software)],
        Encoder::Software => vec![(software, Encoder::Software)],
    }
}

const fn audio_encoder(codec: AudioCodec) -> &'static str {
    match codec {
        AudioCodec::Aac => "aac",
        AudioCodec::Ac3 => "ac3",
        AudioCodec::Eac3 => "eac3",
        AudioCodec::Mp3 => "libmp3lame",
        AudioCodec::Opus => "libopus",
        AudioCodec::Flac => "flac",
    }
}

const fn channel_layout(codec: AudioCodec, channels: u16) -> ChannelLayout {
    match (channels, codec) {
        (1, _) => ChannelLayout::MONO,
        (3, _) => ChannelLayout::SURROUND,
        (4, AudioCodec::Aac) => ChannelLayout::_4POINT0,
        (4, _) => ChannelLayout::QUAD,
        (5, _) => ChannelLayout::_5POINT0_BACK,
        (6, _) => ChannelLayout::_5POINT1_BACK,
        (7, _) => ChannelLayout::_6POINT1,
        (8, _) => ChannelLayout::_7POINT1,
        _ => ChannelLayout::STEREO,
    }
}

fn output_aspect(decoder: &decoder::Video, width: u32, height: u32) -> Rational {
    let source = decoder.aspect_ratio();
    let (numerator, denominator) = if source.numerator() > 0 && source.denominator() > 0 {
        (source.numerator(), source.denominator())
    } else {
        (1, 1)
    };
    let scaled_numerator = i64::from(numerator) * i64::from(decoder.width()) * i64::from(height);
    let scaled_denominator =
        i64::from(denominator) * i64::from(decoder.height()) * i64::from(width);
    if scaled_numerator <= 0 || scaled_denominator <= 0 {
        return Rational(1, 1);
    }
    let divisor = greatest_common_divisor(scaled_numerator, scaled_denominator);
    match (
        i32::try_from(scaled_numerator / divisor),
        i32::try_from(scaled_denominator / divisor),
    ) {
        (Ok(numerator), Ok(denominator)) => Rational(numerator, denominator),
        _ => Rational(1, 1),
    }
}

const fn greatest_common_divisor(mut left: i64, mut right: i64) -> i64 {
    while right != 0 {
        let rest = left % right;
        left = right;
        right = rest;
    }
    left
}

pub(crate) fn x264_threads(cores: usize) -> usize {
    cores.saturating_add(cores / 2).min(MAX_X264_THREADS)
}

fn threaded() -> threading::Config {
    threading::Config {
        kind: threading::Type::Frame,
        ..threading::Config::count(0)
    }
}

fn video_graph(
    decoder: &decoder::Video,
    input_base: Rational,
    spec: &GraphSpec,
    layer: Option<Layer<'_>>,
) -> Result<(filter::Graph, Rational), Error> {
    let plan = &spec.plan;
    let mut graph = filter::Graph::new();
    let aspect = decoder.aspect_ratio();
    let aspect = if aspect.numerator() > 0 && aspect.denominator() > 0 {
        aspect
    } else {
        Rational(1, 1)
    };
    let arguments = format!(
        "video_size={}x{}:pix_fmt={}:time_base={}/{}:pixel_aspect={}/{}",
        decoder.width(),
        decoder.height(),
        ffmpeg::ffi::AVPixelFormat::from(decoder.format()) as i32,
        input_base.numerator(),
        input_base.denominator(),
        aspect.numerator(),
        aspect.denominator()
    );
    let buffer = filter::find("buffer").ok_or(Error::NoEncoder("buffer"))?;
    let buffersink = filter::find("buffersink").ok_or(Error::NoEncoder("buffersink"))?;
    graph.add(&buffer, "in", &arguments)?;
    graph.add(&buffersink, "out", "")?;
    let layered = layer.is_some();
    let fps = match (plan.max_frame_rate, spec.source_rate) {
        (Some(limit), Some(rate)) if rate > limit => Some(format!("fps={limit}")),
        _ => None,
    };
    let mut early = Vec::new();
    if spec.interlaced {
        early.push("bwdif=mode=send_frame".to_owned());
    }
    if !layered {
        early.extend(fps.clone());
    }
    if (plan.width, plan.height) != (decoder.width(), decoder.height()) {
        early.push(format!("scale={}:{}", plan.width, plan.height));
    }
    let mixed_pixels = if layered {
        SOFTWARE_PIXELS.0
    } else {
        spec.pixels
    };
    if plan.tone_map {
        early.push(format!("{TONEMAP}:format={mixed_pixels}"));
    } else if layered {
        early.push(format!("format={mixed_pixels}"));
    }
    let mut late = Vec::new();
    if layered {
        late.extend(fps);
    }
    late.push(format!("format={}", spec.pixels));
    let mut two_inputs = false;
    let description = match layer {
        None => format!("[in]{}[out]", [early, late].concat().join(",")),
        Some(Layer::Text { script, fonts }) => {
            early.push(format!(
                "ass=filename={script}:fontsdir={fonts}:original_size={}x{}",
                decoder.width(),
                decoder.height()
            ));
            format!("[in]{}[out]", [early, late].concat().join(","))
        }
        Some(Layer::Image { width, height }) => {
            two_inputs = true;
            let subtitle_arguments = format!(
                "video_size={width}x{height}:pix_fmt={}:time_base={}/{}:pixel_aspect=1/1",
                ffmpeg::ffi::AVPixelFormat::from(format::Pixel::RGBA) as i32,
                input_base.numerator(),
                input_base.denominator()
            );
            graph.add(&buffer, "sub", &subtitle_arguments)?;
            let main = if early.is_empty() {
                "null".to_owned()
            } else {
                early.join(",")
            };
            format!(
                "[in]{main}[main];[sub]scale={}:{},format=rgba[subtitle];\
                 [main][subtitle]overlay=eof_action=pass:repeatlast=1:format=yuv420[mixed];\
                 [mixed]{}[out]",
                plan.width,
                plan.height,
                late.join(",")
            )
        }
    };
    let parser = graph.output("in", 0)?;
    let parser = if two_inputs {
        parser.output("sub", 0)?
    } else {
        parser
    };
    parser.input("out", 0)?.parse(&description)?;
    graph.validate()?;
    let base = graph
        .get("out")
        .map(|mut sink| sink.sink().time_base())
        .unwrap_or(input_base);
    Ok((graph, base))
}

fn open_video(
    stream: &ffmpeg::format::stream::Stream,
    plan: &VideoEncode,
    preferred: Encoder,
    global_header: bool,
    interlaced: bool,
    source_rate: Option<f64>,
    segment_seconds: u32,
) -> Result<(VideoWork, &'static str), Error> {
    let mut last = Error::NoEncoder("video");
    for (name, kind) in video_encoders(plan.codec, preferred) {
        let Some(codec) = encoder::find_by_name(name) else {
            last = Error::NoEncoder(name);
            continue;
        };
        let mut context = codec::context::Context::from_parameters(stream.parameters())?;
        context.set_threading(threaded());
        let decoder = context.decoder().video()?;
        let (pixels, pixel_format) = match kind {
            Encoder::Qsv => QSV_PIXELS,
            Encoder::Software => SOFTWARE_PIXELS,
        };
        let spec = GraphSpec {
            plan: plan.clone(),
            interlaced,
            source_rate,
            pixels,
        };
        let (graph, sink_base) = video_graph(&decoder, stream.time_base(), &spec, None)?;
        let mut video = codec::context::Context::new_with_codec(codec)
            .encoder()
            .video()?;
        if kind == Encoder::Qsv
            && let Err(error) = ffi::use_render_node(&mut video, crabby_config::RENDER_NODE)
        {
            last = Error::from(error);
            continue;
        }
        video.set_width(plan.width);
        video.set_height(plan.height);
        video.set_aspect_ratio(output_aspect(&decoder, plan.width, plan.height));
        video.set_format(pixel_format);
        video.set_time_base(sink_base);
        let rate = stream.avg_frame_rate();
        let rate = if rate.numerator() > 0 && rate.denominator() > 0 {
            rate
        } else {
            DEFAULT_FRAME_RATE
        };
        video.set_frame_rate(Some(rate));
        let frames_per_segment = (f64::from(rate) * f64::from(segment_seconds)).round();
        video.set_gop(frames_per_segment.max(1.0) as u32);
        video.set_bit_rate(usize::try_from(plan.bit_rate).unwrap_or(usize::MAX));
        video.set_max_bit_rate(usize::try_from(plan.bit_rate).unwrap_or(usize::MAX));
        if plan.tone_map {
            video.set_color_primaries(color::Primaries::BT709);
            video.set_color_transfer_characteristic(color::TransferCharacteristic::BT709);
            video.set_colorspace(color::Space::BT709);
            video.set_color_range(color::Range::MPEG);
        } else {
            video.set_color_primaries(decoder.color_primaries());
            video.set_color_transfer_characteristic(decoder.color_transfer_characteristic());
            video.set_colorspace(decoder.color_space());
            video.set_color_range(decoder.color_range());
        }
        if global_header {
            video.set_flags(codec::Flags::GLOBAL_HEADER);
        }
        let mut options = Dictionary::new();
        let buffer = plan
            .bit_rate
            .saturating_mul(BUFFER_SECONDS as u64)
            .to_string();
        options.set("bufsize", &buffer);
        match kind {
            Encoder::Software => {
                options.set("preset", SOFTWARE_PRESET);
                options.set("forced-idr", "1");
                if plan.codec == VideoCodec::H264 {
                    options.set("profile", "high");
                    if let Ok(cores) = std::thread::available_parallelism() {
                        options.set("threads", &x264_threads(cores.get()).to_string());
                    }
                    if let Some(level) = plan.max_level {
                        options.set(
                            "level",
                            &format!(
                                "{}.{}",
                                level / H264_LEVEL_DIGITS,
                                level % H264_LEVEL_DIGITS
                            ),
                        );
                    }
                } else {
                    options.set("x265-params", "log-level=error");
                }
            }
            Encoder::Qsv => {
                options.set("preset", QSV_PRESET);
                options.set("forced_idr", "1");
                options.set(
                    "profile",
                    if plan.codec == VideoCodec::H264 {
                        "high"
                    } else {
                        "main"
                    },
                );
                if let (VideoCodec::H264, Some(level)) = (plan.codec, plan.max_level) {
                    options.set("level", &level.to_string());
                }
            }
        }
        match video.open_as_with(codec, options) {
            Ok(encoder) => {
                return Ok((
                    VideoWork {
                        decoder,
                        input_base: stream.time_base(),
                        spec,
                        overlay: None,
                        graph,
                        encoder,
                        decoded: frame::Video::empty(),
                        filtered: frame::Video::empty(),
                        sink_base,
                        forced: Vec::new(),
                        next_forced: 0,
                    },
                    name,
                ));
            }
            Err(error) => last = Error::from(error),
        }
    }
    Err(last)
}

pub(crate) fn open_audio_encoder(
    codec: AudioCodec,
    channels: u16,
    bit_rate: u64,
    rate: i32,
    global_header: bool,
) -> Result<(encoder::Audio, format::Sample, ChannelLayout), Error> {
    let name = audio_encoder(codec);
    let found = encoder::find_by_name(name).ok_or(Error::NoEncoder(name))?;
    let format = found
        .audio()?
        .formats()
        .and_then(|mut formats| formats.next())
        .ok_or(Error::NoEncoder(name))?;
    let mut audio = codec::context::Context::new_with_codec(found)
        .encoder()
        .audio()?;
    audio.set_rate(rate);
    let layout = channel_layout(codec, channels);
    audio.set_channel_layout(layout);
    audio.set_format(format);
    audio.set_bit_rate(usize::try_from(bit_rate).unwrap_or(usize::MAX));
    audio.set_time_base(Rational(1, rate));
    if global_header {
        audio.set_flags(codec::Flags::GLOBAL_HEADER);
    }
    let encoder = audio.open_as_with(found, Dictionary::new())?;
    Ok((encoder, format, layout))
}

fn open_audio(
    stream: &ffmpeg::format::stream::Stream,
    codec: AudioCodec,
    channels: u16,
    bit_rate: u64,
    global_header: bool,
) -> Result<AudioWork, Error> {
    let mut context = codec::context::Context::from_parameters(stream.parameters())?;
    context.set_threading(threaded());
    let decoder = context.decoder().audio()?;
    let (encoder, format, layout) =
        open_audio_encoder(codec, channels, bit_rate, AUDIO_SAMPLE_RATE, global_header)?;
    let layout = format!("0x{:x}", layout.bits());
    let mut framer = audio_graph(
        &audio_source(
            AUDIO_BASE,
            AUDIO_SAMPLE_RATE.unsigned_abs(),
            format,
            &layout,
        ),
        "anull",
    )?;
    let frame_size = encoder.frame_size();
    if frame_size > 0
        && let Some(mut sink) = framer.get("out")
    {
        sink.sink().set_frame_size(frame_size);
    }
    Ok(AudioWork {
        decoder,
        input_base: stream.time_base(),
        conversion: format!(
            "aformat=sample_fmts={}:sample_rates={AUDIO_SAMPLE_RATE}:channel_layouts={layout}",
            format.name()
        ),
        converter: None,
        framer,
        encoder,
        decoded: frame::Audio::empty(),
        converted: frame::Audio::empty(),
        filtered: frame::Audio::empty(),
    })
}

fn audio_source(base: Rational, rate: u32, format: format::Sample, layout: &str) -> String {
    format!(
        "time_base={}/{}:sample_rate={rate}:sample_fmt={}:channel_layout={layout}",
        base.numerator(),
        base.denominator(),
        format.name()
    )
}

fn audio_graph(source: &str, filters: &str) -> Result<filter::Graph, Error> {
    let abuffer = filter::find("abuffer").ok_or(Error::NoEncoder("abuffer"))?;
    let abuffersink = filter::find("abuffersink").ok_or(Error::NoEncoder("abuffersink"))?;
    let mut graph = filter::Graph::new();
    ffi::use_one_thread(&mut graph);
    graph.add(&abuffer, "in", source)?;
    graph.add(&abuffersink, "out", "")?;
    graph.output("in", 0)?.input("out", 0)?.parse(filters)?;
    graph.validate()?;
    Ok(graph)
}

impl Converter {
    pub(crate) fn open(
        source: &frame::Audio,
        base: Rational,
        conversion: &str,
    ) -> Result<Self, Error> {
        let format = ffi::AudioFormat::of(source)?;
        let layout = format
            .layout()
            .ok_or(Error::Unsupported("audio without channels"))?;
        let mut graph = audio_graph(
            &audio_source(base, source.rate(), source.format(), &layout),
            conversion,
        )?;
        let sink_base = graph
            .get("out")
            .map_or(base, |mut sink| sink.sink().time_base());
        Ok(Self {
            graph,
            sink_base,
            format,
        })
    }
}

fn priming(
    demuxer: &mut Demuxer,
    info: &MediaInfo,
    (index, plan): (usize, AudioPlan),
    cancel: &AtomicBool,
    early: &mut VecDeque<Packet>,
) -> Result<(Rational, Packet), Error> {
    let (codec, channels, bit_rate, rate) = match plan {
        AudioPlan::Encode {
            codec,
            channels,
            bit_rate,
        } => (codec, channels, bit_rate, AUDIO_SAMPLE_RATE),
        AudioPlan::Copy => {
            let stream = demuxer.input().stream(index).ok_or(Error::NoStreams)?;
            let (base, id) = (stream.time_base(), stream.parameters().id());
            let read = prime::read_ahead(demuxer, (index, id), cancel)?;
            *early = read.packets;
            if let Some(packet) = read.usable {
                return Ok((base, packet));
            }
            let codec = if id == codec::Id::AC3 {
                AudioCodec::Ac3
            } else {
                AudioCodec::Eac3
            };
            let (channels, bit_rate, rate) = copied_audio(info, index);
            (codec, channels, bit_rate, rate)
        }
    };
    let packet = prime::silent_packet(codec, channels, bit_rate, rate)?;
    Ok((Rational(1, rate), packet))
}

fn copied_audio(info: &MediaInfo, index: usize) -> (u16, u64, i32) {
    let stream = info.streams.iter().find(|stream| stream.index == index);
    let (channels, rate) = stream
        .and_then(|stream| match &stream.kind {
            Kind::Audio(audio) => Some((audio.channels, audio.sample_rate)),
            _ => None,
        })
        .unwrap_or((MAX_AC3_CHANNELS, AUDIO_SAMPLE_RATE.unsigned_abs()));
    let rate = i32::try_from(rate)
        .ok()
        .filter(|rate| AC3_SAMPLE_RATES.contains(rate))
        .unwrap_or(AUDIO_SAMPLE_RATE);
    let bit_rate = stream
        .and_then(|stream| stream.bit_rate)
        .unwrap_or(DEFAULT_AC3_BIT_RATE);
    (channels.clamp(1, MAX_AC3_CHANNELS), bit_rate, rate)
}

impl Session {
    pub fn start(mut demuxer: Demuxer, info: &MediaInfo, plan: Plan<'_>) -> Result<Self, Error> {
        let Plan {
            output,
            starts,
            first,
            encoder: preferred,
            burn,
            cancel,
        } = plan;
        let starts: Vec<i64> = starts.iter().copied().map(micros).collect();
        if output.video == VideoPlan::Copy {
            let keyframes: Vec<i64> = demuxer.keyframes().into_iter().map(micros).collect();
            let cut_at_keyframe = |start: &i64| {
                keyframes
                    .iter()
                    .any(|frame| (frame - start).abs() <= CUT_TOLERANCE_MICROS)
            };
            if !starts.iter().skip(1).all(cut_at_keyframe) {
                return Err(Error::Unsupported("a copy that is not cut at keyframes"));
            }
        }
        let first = first.min(starts.len().saturating_sub(1));
        let start = starts.get(first).copied().unwrap_or(0);
        let offset = ffi::start_time(demuxer.input()).unwrap_or(0);
        let sink = Sink::default();
        let io = StreamIo::from_write_with_capacity(sink.clone(), IO_BUFFER_BYTES)?;
        let format_name = match output.segments {
            Segments::Fmp4 => "mp4",
            Segments::Ts => "mpegts",
        };
        let mut muxer = format::output_to_stream(io, None, Some(format_name))?;
        let global_header = muxer
            .format()
            .flags()
            .contains(format::Flags::GLOBAL_HEADER);
        let video_index = info
            .streams
            .iter()
            .find(|stream| {
                matches!(stream.kind, Kind::Video(_))
                    && !crate::decide::IMAGE_CODECS.contains(&stream.codec.as_str())
            })
            .map(|stream| stream.index)
            .ok_or(Error::NoStreams)?;
        let video_info = info
            .streams
            .iter()
            .find(|stream| stream.index == video_index)
            .and_then(|stream| match &stream.kind {
                Kind::Video(video) => Some(video.clone()),
                _ => None,
            })
            .ok_or(Error::NoStreams)?;
        let mut overlay = match &burn {
            Some(burn) => {
                if output.video == VideoPlan::Copy {
                    return Err(Error::Unsupported("a burn-in without a video encode"));
                }
                Some(Overlay::open(
                    &mut demuxer,
                    info,
                    burn,
                    offset,
                    (video_info.width, video_info.height),
                    output.segment_seconds,
                )?)
            }
            None => None,
        };
        let hold = overlay.as_ref().map(Overlay::lookahead);
        let bases = demuxer
            .input()
            .streams()
            .map(|stream| stream.time_base())
            .collect();
        let mut lanes = Vec::new();
        let mut used = None;
        let input = demuxer.input();
        let video_stream = input.stream(video_index).ok_or(Error::NoStreams)?;
        let video_base = video_stream.time_base();
        let source_rate = video_stream.avg_frame_rate();
        let frame_rate = if source_rate.numerator() > 0 && source_rate.denominator() > 0 {
            source_rate
        } else {
            DEFAULT_FRAME_RATE
        };
        let (work, base) = match &output.video {
            VideoPlan::Copy => {
                if output.segments == Segments::Fmp4 && ffi::extradata(&video_stream).is_empty() {
                    return Err(Error::Unsupported("a copy to fMP4 without codec headers"));
                }
                let mut stream = muxer.add_stream(encoder::find(codec::Id::None))?;
                stream.set_parameters(video_stream.parameters());
                let index = stream.index();
                let tag = if output.segments == Segments::Fmp4
                    && video_stream.parameters().id() == codec::Id::HEVC
                {
                    HEVC_TAG
                } else {
                    NO_TAG
                };
                ffi::set_codec_tag(&mut muxer, index, tag);
                (Work::Copy, video_base)
            }
            VideoPlan::Encode(plan) => {
                let (mut work, name) = open_video(
                    &video_stream,
                    plan,
                    preferred,
                    global_header,
                    video_info.interlaced,
                    video_info.frame_rate,
                    output.segment_seconds,
                )?;
                used = Some(name);
                work.forced = starts[first..].to_vec();
                if let Some(layer) = overlay.take() {
                    let (graph, sink_base) = video_graph(
                        &work.decoder,
                        work.input_base,
                        &work.spec,
                        Some(layer.layer()),
                    )?;
                    work.graph = graph;
                    work.sink_base = sink_base;
                    work.overlay = Some(layer);
                }
                let base = work.encoder.time_base();
                let mut stream = muxer.add_stream(encoder::find(codec::Id::None))?;
                stream.set_parameters(&work.encoder);
                let index = stream.index();
                if output.segments == Segments::Fmp4 && plan.codec == VideoCodec::Hevc {
                    ffi::set_codec_tag(&mut muxer, index, HEVC_TAG);
                }
                (Work::Video(Box::new(work)), base)
            }
        };
        lanes.push(Lane {
            input: video_index,
            output: 0,
            input_base: video_base,
            base,
            output_base: video_base,
            offset: offset.rescale(MICROSECONDS, video_base),
            video: true,
            work,
            queue: VecDeque::new(),
            done: false,
            last_dts: None,
        });
        if let Some((audio_index, plan)) = output.audio {
            let audio_stream = input.stream(audio_index).ok_or(Error::NoStreams)?;
            let audio_base = audio_stream.time_base();
            let (work, base) = match plan {
                AudioPlan::Copy => {
                    if output.segments == Segments::Fmp4
                        && prime::needs_extradata(audio_stream.parameters().id())
                        && ffi::extradata(&audio_stream).is_empty()
                    {
                        return Err(Error::Unsupported("a copy to fMP4 without codec headers"));
                    }
                    let mut stream = muxer.add_stream(encoder::find(codec::Id::None))?;
                    stream.set_parameters(audio_stream.parameters());
                    let index = stream.index();
                    ffi::set_codec_tag(&mut muxer, index, NO_TAG);
                    (Work::Copy, audio_base)
                }
                AudioPlan::Encode {
                    codec,
                    channels,
                    bit_rate,
                } => {
                    let work = open_audio(&audio_stream, codec, channels, bit_rate, global_header)?;
                    let base = work.encoder.time_base();
                    let mut stream = muxer.add_stream(encoder::find(codec::Id::None))?;
                    stream.set_parameters(&work.encoder);
                    (Work::Audio(Box::new(work)), base)
                }
            };
            lanes.push(Lane {
                input: audio_index,
                output: AUDIO_OUTPUT,
                input_base: audio_base,
                base,
                output_base: audio_base,
                offset: offset.rescale(MICROSECONDS, audio_base),
                video: false,
                work,
                queue: VecDeque::new(),
                done: false,
                last_dts: None,
            });
        }
        let primed = output.segments == Segments::Fmp4
            && muxer
                .stream(AUDIO_OUTPUT)
                .is_some_and(|stream| prime::needs_packet(stream.parameters().id()));
        let mut options = Dictionary::new();
        if output.segments == Segments::Fmp4 {
            if primed {
                options.set("movflags", PRIMED_MP4_FLAGS);
            } else {
                options.set("movflags", MP4_FLAGS);
            }
            options.set("frag_duration", FRAGMENT_DURATION_MICROS);
            options.set("frag_size", FRAGMENT_MAX_BYTES);
            options.set("avoid_negative_ts", "disabled");
        }
        muxer.write_header_with(options)?;
        let video_delay = muxer.stream(0).map_or(0, |stream| {
            ffi::video_delay(&stream).saturating_mul(1.rescale(
                Rational(frame_rate.denominator(), frame_rate.numerator()),
                MICROSECONDS,
            ))
        });
        let reorder = match output.segments {
            Segments::Fmp4 => video_delay,
            Segments::Ts => 0,
        };
        for lane in &mut lanes {
            if let Some(stream) = muxer.stream(lane.output) {
                lane.output_base = stream.time_base();
            }
        }
        let target = offset.saturating_add(start);
        if start > 0 {
            demuxer.input().seek(target, ..target)?;
        }
        let mut early = VecDeque::new();
        let header = match output.audio {
            Some(audio) if primed => {
                let (base, packet) = priming(&mut demuxer, info, audio, &cancel, &mut early)?;
                prime::write_header(&mut muxer, &sink, (AUDIO_OUTPUT, base), &packet)?
            }
            _ => {
                ffi::flush(&mut muxer)?;
                sink.take()
            }
        };
        let init = (output.segments == Segments::Fmp4).then_some(header);
        Ok(Self {
            demuxer,
            overlay_stream: burn.map(|burn| burn.stream),
            hold,
            held: VecDeque::new(),
            early,
            position: i64::MIN,
            offset,
            bases,
            muxer,
            sink,
            cancel,
            starts,
            current: first,
            first: start,
            lanes,
            segments: output.segments,
            reorder,
            video_delay,
            init,
            encoder: used,
            finished: false,
        })
    }

    pub fn init(&self) -> Option<Bytes> {
        self.init.clone()
    }

    pub fn encoder(&self) -> Option<&'static str> {
        self.encoder
    }

    pub fn next_segment(&mut self) -> Result<Option<Segment>, Error> {
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            if let Some(segment) = self.drain()? {
                return Ok(Some(segment));
            }
            if self.finished {
                return Ok(None);
            }
            if self.lanes.iter().all(|lane| lane.done) {
                self.finish_output()?;
                let data = self.sink.take();
                return Ok((!data.is_empty()).then_some(Segment {
                    index: self.current,
                    data,
                }));
            }
            if let Some(packet) = self.early.pop_front() {
                self.route(packet)?;
                continue;
            }
            let mut packet = Packet::empty();
            match packet.read(self.demuxer.input()) {
                Ok(()) => self.route(packet)?,
                Err(ffmpeg::Error::Eof) => {
                    self.position = i64::MAX;
                    self.release(true)?;
                    for lane in &mut self.lanes {
                        finish(lane, self.first)?;
                        lane.done = true;
                    }
                }
                Err(_) if self.cancel.load(Ordering::Relaxed) => return Err(Error::Cancelled),
                Err(error) => return Err(Error::from(error)),
            }
        }
    }

    fn finish_output(&mut self) -> Result<(), Error> {
        self.finished = true;
        ffi::flush(&mut self.muxer)?;
        self.muxer.write_trailer()?;
        Ok(())
    }

    fn route(&mut self, mut packet: Packet) -> Result<(), Error> {
        let index = packet.stream();
        if let (Some(time), Some(base)) = (packet.dts().or(packet.pts()), self.bases.get(index)) {
            let at = time.rescale(*base, MICROSECONDS) - self.offset;
            self.position = self.position.max(at);
        }
        if self.overlay_stream == Some(index) {
            if let Some(Work::Video(work)) = self.lanes.first_mut().map(|lane| &mut lane.work)
                && let Some(overlay) = work.overlay.as_mut()
            {
                overlay.read(&packet)?;
            }
            return self.release(false);
        }
        let Some(lane) = self.lanes.iter_mut().find(|lane| lane.input == index) else {
            return Ok(());
        };
        packet.set_pts(packet.pts().map(|pts| pts - lane.offset));
        packet.set_dts(packet.dts().map(|dts| dts - lane.offset));
        let start = self.first;
        match &mut lane.work {
            Work::Copy => {
                if !lane.video {
                    let end = packet
                        .pts()
                        .map(|pts| pts + packet.duration())
                        .map(|end| end.rescale(lane.input_base, MICROSECONDS));
                    if end.is_some_and(|end| end <= start) {
                        return Ok(());
                    }
                }
                lane.queue.push_back(packet);
            }
            Work::Video(work) => {
                if self.hold.is_some() {
                    self.held.push_back(packet);
                } else {
                    work.decoder.send_packet(&packet)?;
                    video_frames(work, start, self.position, &mut lane.queue)?;
                }
            }
            Work::Audio(work) => {
                work.decoder.send_packet(&packet)?;
                audio_frames(work, start, &mut lane.queue)?;
            }
        }
        self.release(false)
    }

    fn release(&mut self, all: bool) -> Result<(), Error> {
        let Some(lookahead) = self.hold else {
            return Ok(());
        };
        let Some(lane) = self.lanes.first_mut() else {
            return Ok(());
        };
        let Work::Video(work) = &mut lane.work else {
            return Ok(());
        };
        while let Some(front) = self.held.front() {
            let at = front
                .dts()
                .or(front.pts())
                .map_or(i64::MIN, |time| time.rescale(lane.input_base, MICROSECONDS));
            let ready = all
                || self.held.len() > MAX_HELD_PACKETS
                || at.saturating_add(lookahead) <= self.position;
            if !ready {
                break;
            }
            let Some(packet) = self.held.pop_front() else {
                break;
            };
            work.decoder.send_packet(&packet)?;
            video_frames(work, self.first, self.position, &mut lane.queue)?;
        }
        Ok(())
    }

    fn drain(&mut self) -> Result<Option<Segment>, Error> {
        loop {
            let waiting = self
                .lanes
                .iter()
                .any(|lane| !lane.done && lane.queue.is_empty());
            let crowded = self
                .lanes
                .iter()
                .any(|lane| lane.queue.len() >= MAX_QUEUED_PACKETS);
            if waiting && !crowded {
                return Ok(None);
            }
            let Some(position) = self
                .lanes
                .iter()
                .enumerate()
                .filter_map(|(position, lane)| lane.head_dts().map(|dts| (position, dts)))
                .min_by_key(|(_, dts)| *dts)
                .map(|(position, _)| position)
            else {
                return Ok(None);
            };
            let lane = &mut self.lanes[position];
            let Some(mut packet) = lane.queue.pop_front() else {
                return Ok(None);
            };
            let pts = packet.pts().map(|pts| lane.micros(pts));
            let mut segment = None;
            if lane.video
                && packet.is_key()
                && let Some(pts) = pts
                && self
                    .starts
                    .get(self.current + 1)
                    .is_some_and(|next| pts + CUT_TOLERANCE_MICROS >= *next)
            {
                ffi::flush(&mut self.muxer)?;
                let data = self.sink.take();
                segment = Some(Segment {
                    index: self.current,
                    data,
                });
                self.current = self
                    .starts
                    .partition_point(|start| *start <= pts + CUT_TOLERANCE_MICROS)
                    - 1;
                if self.segments == Segments::Ts {
                    ffi::resend_headers(&mut self.muxer);
                }
            }
            if !lane.video && self.reorder > 0 {
                let delay = self.reorder.rescale(MICROSECONDS, lane.base);
                packet.set_pts(packet.pts().map(|pts| pts.saturating_add(delay)));
                packet.set_dts(packet.dts().map(|dts| dts.saturating_add(delay)));
            }
            let guessed = lane.video && matches!(lane.work, Work::Copy) && packet.dts().is_none();
            if guessed {
                let delay = self.video_delay.rescale(MICROSECONDS, lane.base);
                packet.set_dts(packet.pts().map(|pts| pts.saturating_sub(delay)));
            }
            packet.rescale_ts(lane.base, lane.output_base);
            if let Some(dts) = packet.dts() {
                let (written_pts, written_dts) = monotonic(packet.pts(), dts, lane.last_dts);
                packet.set_pts(written_pts);
                packet.set_dts(Some(written_dts));
                lane.last_dts = Some(written_dts);
            }
            packet.set_stream(lane.output);
            packet.set_position(-1);
            let copied_audio = !lane.video && matches!(lane.work, Work::Copy);
            match packet.write(&mut self.muxer) {
                Err(ffmpeg::Error::InvalidData) if copied_audio => {}
                written => {
                    written?;
                }
            }
            if segment.is_some() {
                return Ok(segment);
            }
        }
    }
}

pub(crate) fn monotonic(pts: Option<i64>, dts: i64, last: Option<i64>) -> (Option<i64>, i64) {
    let Some(lowest) = last.map(|last| last.saturating_add(1)) else {
        return (pts, dts);
    };
    if dts >= lowest {
        return (pts, dts);
    }
    let pts = pts.map(|pts| if pts >= dts { pts.max(lowest) } else { pts });
    (pts, lowest)
}

fn prepare(
    work: &mut VideoWork,
    at: i64,
    position: i64,
    start: i64,
    queue: &mut VecDeque<Packet>,
) -> Result<(), Error> {
    let rebuild = match work.overlay.as_mut() {
        None => false,
        Some(Overlay::Image(image)) => {
            let frame = image.heartbeat(at, work.decoded.pts());
            if let Some(mut source) = work.graph.get("sub") {
                source.source().add(frame)?;
            }
            false
        }
        Some(Overlay::Text(text)) => text.needs_build(at, position),
    };
    if !rebuild {
        return Ok(());
    }
    if let Some(mut source) = work.graph.get("in") {
        source.source().flush()?;
    }
    filtered_video(work, start, queue)?;
    let Some(overlay) = work.overlay.as_mut() else {
        return Ok(());
    };
    if let Overlay::Text(text) = overlay {
        text.write()?;
    }
    let (graph, sink_base) = video_graph(
        &work.decoder,
        work.input_base,
        &work.spec,
        Some(overlay.layer()),
    )?;
    work.graph = graph;
    work.sink_base = sink_base;
    Ok(())
}

fn video_frames(
    work: &mut VideoWork,
    start: i64,
    position: i64,
    queue: &mut VecDeque<Packet>,
) -> Result<(), Error> {
    while work.decoder.receive_frame(&mut work.decoded).is_ok() {
        let timestamp = work.decoded.timestamp();
        work.decoded.set_pts(timestamp);
        if let Some(at) = timestamp.map(|pts| pts.rescale(work.input_base, MICROSECONDS)) {
            prepare(work, at, position, start, queue)?;
        }
        if let Some(mut source) = work.graph.get("in") {
            source.source().add(&work.decoded)?;
        }
        filtered_video(work, start, queue)?;
    }
    Ok(())
}

fn filtered_video(
    work: &mut VideoWork,
    start: i64,
    queue: &mut VecDeque<Packet>,
) -> Result<(), Error> {
    loop {
        let received = match work.graph.get("out") {
            Some(mut sink) => sink.sink().frame(&mut work.filtered).is_ok(),
            None => false,
        };
        if !received {
            return Ok(());
        }
        let Some(pts) = work.filtered.pts() else {
            continue;
        };
        let at = pts.rescale(work.sink_base, MICROSECONDS);
        if at < start {
            continue;
        }
        let mut force = false;
        while work
            .forced
            .get(work.next_forced)
            .is_some_and(|boundary| at >= *boundary)
        {
            force = true;
            work.next_forced += 1;
        }
        work.filtered.set_kind(if force {
            picture::Type::I
        } else {
            picture::Type::None
        });
        work.encoder.send_frame(&work.filtered)?;
        encoded(&mut work.encoder, queue);
    }
}

fn encoded(encoder: &mut encoder::Encoder, queue: &mut VecDeque<Packet>) {
    loop {
        let mut packet = Packet::empty();
        if encoder.receive_packet(&mut packet).is_err() {
            return;
        }
        queue.push_back(packet);
    }
}

fn audio_frames(
    work: &mut AudioWork,
    start: i64,
    queue: &mut VecDeque<Packet>,
) -> Result<(), Error> {
    while work.decoder.receive_frame(&mut work.decoded).is_ok() {
        let timestamp = work.decoded.timestamp();
        work.decoded.set_pts(timestamp);
        let fits = work
            .converter
            .as_ref()
            .is_some_and(|converter| converter.format.matches(&work.decoded));
        if !fits {
            finish_conversion(work)?;
            work.converter = Some(Converter::open(
                &work.decoded,
                work.input_base,
                &work.conversion,
            )?);
        }
        if let Some(converter) = &mut work.converter
            && let Some(mut source) = converter.graph.get("in")
        {
            source.source().add(&work.decoded)?;
        }
        converted_audio(work)?;
        framed_audio(work, start, queue)?;
    }
    Ok(())
}

fn finish_conversion(work: &mut AudioWork) -> Result<(), Error> {
    if let Some(converter) = &mut work.converter
        && let Some(mut source) = converter.graph.get("in")
    {
        source.source().flush()?;
    }
    converted_audio(work)
}

fn converted_audio(work: &mut AudioWork) -> Result<(), Error> {
    let Some(converter) = &mut work.converter else {
        return Ok(());
    };
    loop {
        let received = match converter.graph.get("out") {
            Some(mut sink) => sink.sink().frame(&mut work.converted).is_ok(),
            None => false,
        };
        if !received {
            return Ok(());
        }
        let pts = work.converted.pts();
        work.converted
            .set_pts(pts.map(|pts| pts.rescale(converter.sink_base, AUDIO_BASE)));
        if let Some(mut source) = work.framer.get("in") {
            source.source().add(&work.converted)?;
        }
    }
}

fn framed_audio(
    work: &mut AudioWork,
    start: i64,
    queue: &mut VecDeque<Packet>,
) -> Result<(), Error> {
    let encoder_base = work.encoder.time_base();
    loop {
        let received = match work.framer.get("out") {
            Some(mut sink) => sink.sink().frame(&mut work.filtered).is_ok(),
            None => false,
        };
        if !received {
            return Ok(());
        }
        let Some(pts) = work.filtered.pts() else {
            continue;
        };
        let samples = i64::try_from(work.filtered.samples()).unwrap_or(0);
        let end = pts
            .saturating_add(samples)
            .rescale(AUDIO_BASE, MICROSECONDS);
        if end <= start {
            continue;
        }
        work.filtered
            .set_pts(Some(pts.rescale(AUDIO_BASE, encoder_base)));
        work.encoder.send_frame(&work.filtered)?;
        encoded(&mut work.encoder, queue);
    }
}

fn finish(lane: &mut Lane, start: i64) -> Result<(), Error> {
    match &mut lane.work {
        Work::Copy => {}
        Work::Video(work) => {
            work.decoder.send_eof()?;
            video_frames(work, start, i64::MAX, &mut lane.queue)?;
            if let Some(mut source) = work.graph.get("in") {
                source.source().flush()?;
            }
            if let Some(mut source) = work.graph.get("sub") {
                source.source().flush()?;
            }
            filtered_video(work, start, &mut lane.queue)?;
            work.encoder.send_eof()?;
            encoded(&mut work.encoder, &mut lane.queue);
        }
        Work::Audio(work) => {
            work.decoder.send_eof()?;
            audio_frames(work, start, &mut lane.queue)?;
            finish_conversion(work)?;
            if let Some(mut source) = work.framer.get("in") {
                source.source().flush()?;
            }
            framed_audio(work, start, &mut lane.queue)?;
            work.encoder.send_eof()?;
            encoded(&mut work.encoder, &mut lane.queue);
        }
    }
    Ok(())
}
