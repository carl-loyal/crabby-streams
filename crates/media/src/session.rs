use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use crabby_config::Encoder;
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
use crate::{Demuxer, Error, ffi};

const MICROSECONDS: Rational = Rational(1, 1_000_000);
const IO_BUFFER_BYTES: usize = 64 * 1024;
const AUDIO_SAMPLE_RATE: i32 = 48_000;
const MAX_QUEUED_PACKETS: usize = 512;
const SOFTWARE_PRESET: &str = "veryfast";
const QSV_PRESET: &str = "veryfast";
const BUFFER_SECONDS: usize = 2;
const DEFAULT_FRAME_RATE: Rational = Rational(24, 1);
const TONEMAP: &str = "tonemapx=tonemap=bt2390:desat=0:peak=100:t=bt709:m=bt709:p=bt709";
const SOFTWARE_PIXELS: (&str, format::Pixel) = ("yuv420p", format::Pixel::YUV420P);
const QSV_PIXELS: (&str, format::Pixel) = ("nv12", format::Pixel::NV12);
const HEVC_TAG: [u8; 4] = *b"hvc1";
const NO_TAG: [u8; 4] = [0; 4];
const MP4_FLAGS: &str = "frag_custom+empty_moov+default_base_moof+skip_trailer";
const H264_LEVEL_DIGITS: i32 = 10;

#[derive(Clone, Default)]
struct Sink(Arc<Mutex<BytesMut>>);

impl Write for Sink {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Sink {
    fn take(&self) -> Bytes {
        let mut buffer = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let taken = buffer.split().freeze();
        buffer.reserve(taken.len());
        taken
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub index: usize,
    pub data: Bytes,
}

struct VideoWork {
    decoder: decoder::Video,
    graph: filter::Graph,
    encoder: encoder::Video,
    decoded: frame::Video,
    filtered: frame::Video,
    sink_base: Rational,
    forced: Vec<i64>,
    next_forced: usize,
}

struct AudioWork {
    decoder: decoder::Audio,
    graph: filter::Graph,
    encoder: encoder::Audio,
    decoded: frame::Audio,
    filtered: frame::Audio,
    sink_base: Rational,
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

pub struct Session {
    demuxer: Demuxer,
    muxer: Muxer,
    sink: Sink,
    cancel: Arc<AtomicBool>,
    starts: Vec<i64>,
    current: usize,
    first: i64,
    lanes: Vec<Lane>,
    segments: Segments,
    init: Option<Bytes>,
    encoder: Option<&'static str>,
    finished: bool,
}

fn micros(duration: Duration) -> i64 {
    i64::try_from(duration.as_micros()).unwrap_or(i64::MAX)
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

const fn layout_name(channels: u16) -> &'static str {
    match channels {
        1 => "mono",
        3 => "2.1",
        4 => "quad",
        5 => "5.0",
        6 => "5.1",
        7 => "6.1",
        8 => "7.1",
        _ => "stereo",
    }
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
    plan: &VideoEncode,
    interlaced: bool,
    source_rate: Option<f64>,
    pixels: &str,
) -> Result<(filter::Graph, Rational), Error> {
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
    let mut chain = Vec::new();
    if interlaced {
        chain.push("bwdif=mode=send_frame".to_owned());
    }
    if let (Some(limit), Some(rate)) = (plan.max_frame_rate, source_rate)
        && rate > limit
    {
        chain.push(format!("fps={limit}"));
    }
    if (plan.width, plan.height) != (decoder.width(), decoder.height()) {
        chain.push(format!("scale={}:{}", plan.width, plan.height));
    }
    if plan.tone_map {
        chain.push(format!("{TONEMAP}:format={pixels}"));
    }
    chain.push(format!("format={pixels}"));
    graph
        .output("in", 0)?
        .input("out", 0)?
        .parse(&chain.join(","))?;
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
        let (graph, sink_base) = video_graph(
            &decoder,
            stream.time_base(),
            plan,
            interlaced,
            source_rate,
            pixels,
        )?;
        let mut video = codec::context::Context::new_with_codec(codec)
            .encoder()
            .video()?;
        video.set_width(plan.width);
        video.set_height(plan.height);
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

fn open_audio(
    stream: &ffmpeg::format::stream::Stream,
    layout: Option<&str>,
    codec: AudioCodec,
    channels: u16,
    bit_rate: u64,
    global_header: bool,
) -> Result<AudioWork, Error> {
    let name = audio_encoder(codec);
    let found = encoder::find_by_name(name).ok_or(Error::NoEncoder(name))?;
    let mut context = codec::context::Context::from_parameters(stream.parameters())?;
    context.set_threading(threaded());
    let decoder = context.decoder().audio()?;
    let format = found
        .audio()?
        .formats()
        .and_then(|mut formats| formats.next())
        .ok_or(Error::NoEncoder(name))?;
    let mut audio = codec::context::Context::new_with_codec(found)
        .encoder()
        .audio()?;
    audio.set_rate(AUDIO_SAMPLE_RATE);
    audio.set_channel_layout(ChannelLayout::default(i32::from(channels)));
    audio.set_format(format);
    audio.set_bit_rate(usize::try_from(bit_rate).unwrap_or(usize::MAX));
    audio.set_time_base(Rational(1, AUDIO_SAMPLE_RATE));
    if global_header {
        audio.set_flags(codec::Flags::GLOBAL_HEADER);
    }
    let encoder = audio.open_as_with(found, Dictionary::new())?;
    let input_base = stream.time_base();
    let source_layout = layout.map_or_else(
        || format!("0x{:x}", decoder.channel_layout().bits()),
        str::to_owned,
    );
    let arguments = format!(
        "time_base={}/{}:sample_rate={}:sample_fmt={}:channel_layout={}",
        input_base.numerator(),
        input_base.denominator(),
        decoder.rate(),
        decoder.format().name(),
        source_layout
    );
    let mut graph = filter::Graph::new();
    let abuffer = filter::find("abuffer").ok_or(Error::NoEncoder("abuffer"))?;
    let abuffersink = filter::find("abuffersink").ok_or(Error::NoEncoder("abuffersink"))?;
    graph.add(&abuffer, "in", &arguments)?;
    graph.add(&abuffersink, "out", "")?;
    graph.output("in", 0)?.input("out", 0)?.parse(&format!(
        "aformat=sample_fmts={}:sample_rates={AUDIO_SAMPLE_RATE}:channel_layouts={}",
        format.name(),
        layout_name(channels)
    ))?;
    graph.validate()?;
    let frame_size = encoder.frame_size();
    let mut sink_base = Rational(1, AUDIO_SAMPLE_RATE);
    if let Some(mut sink) = graph.get("out") {
        let mut sink = sink.sink();
        if frame_size > 0 {
            sink.set_frame_size(frame_size);
        }
        sink_base = sink.time_base();
    }
    Ok(AudioWork {
        decoder,
        graph,
        encoder,
        decoded: frame::Audio::empty(),
        filtered: frame::Audio::empty(),
        sink_base,
    })
}

impl Session {
    pub fn start(
        mut demuxer: Demuxer,
        info: &MediaInfo,
        output: &Output,
        starts: &[Duration],
        first: usize,
        preferred: Encoder,
        cancel: Arc<AtomicBool>,
    ) -> Result<Self, Error> {
        let starts: Vec<i64> = starts.iter().copied().map(micros).collect();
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
                    && !matches!(
                        stream.codec.as_str(),
                        "mjpeg" | "png" | "bmp" | "gif" | "webp"
                    )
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
        let mut lanes = Vec::new();
        let mut used = None;
        let input = demuxer.input();
        let video_stream = input.stream(video_index).ok_or(Error::NoStreams)?;
        let video_base = video_stream.time_base();
        let (work, base) = match &output.video {
            VideoPlan::Copy => {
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
                    crabby_config::media::SEGMENT_SECONDS,
                )?;
                used = Some(name);
                work.forced = starts[first..].to_vec();
                let base = work.encoder.time_base();
                let mut stream = muxer.add_stream(encoder::find(codec::Id::None))?;
                stream.set_parameters(&work.encoder);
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
        });
        if let Some((audio_index, plan)) = output.audio {
            let audio_stream = input.stream(audio_index).ok_or(Error::NoStreams)?;
            let audio_base = audio_stream.time_base();
            let layout = info
                .streams
                .iter()
                .find(|stream| stream.index == audio_index)
                .and_then(|stream| match &stream.kind {
                    Kind::Audio(audio) => audio.layout.clone(),
                    _ => None,
                });
            let (work, base) = match plan {
                AudioPlan::Copy => {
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
                    let work = open_audio(
                        &audio_stream,
                        layout.as_deref(),
                        codec,
                        channels,
                        bit_rate,
                        global_header,
                    )?;
                    let base = work.encoder.time_base();
                    let mut stream = muxer.add_stream(encoder::find(codec::Id::None))?;
                    stream.set_parameters(&work.encoder);
                    (Work::Audio(Box::new(work)), base)
                }
            };
            lanes.push(Lane {
                input: audio_index,
                output: 1,
                input_base: audio_base,
                base,
                output_base: audio_base,
                offset: offset.rescale(MICROSECONDS, audio_base),
                video: false,
                work,
                queue: VecDeque::new(),
                done: false,
            });
        }
        let mut options = Dictionary::new();
        if output.segments == Segments::Fmp4 {
            options.set("movflags", MP4_FLAGS);
        }
        muxer.write_header_with(options)?;
        for lane in &mut lanes {
            if let Some(stream) = muxer.stream(lane.output) {
                lane.output_base = stream.time_base();
            }
        }
        ffi::flush(&mut muxer)?;
        let header = sink.take();
        let init = (output.segments == Segments::Fmp4).then_some(header);
        let target = offset.saturating_add(start);
        if start > 0 {
            demuxer.input().seek(target, ..target)?;
        }
        Ok(Self {
            demuxer,
            muxer,
            sink,
            cancel,
            starts,
            current: first,
            first: start,
            lanes,
            segments: output.segments,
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
            let mut packet = Packet::empty();
            match packet.read(self.demuxer.input()) {
                Ok(()) => self.route(packet)?,
                Err(ffmpeg::Error::Eof) => {
                    for lane in &mut self.lanes {
                        finish(lane, self.first)?;
                        lane.done = true;
                    }
                }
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
                work.decoder.send_packet(&packet)?;
                video_frames(work, start, &mut lane.queue)?;
            }
            Work::Audio(work) => {
                work.decoder.send_packet(&packet)?;
                audio_frames(work, start, &mut lane.queue)?;
            }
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
                    .is_some_and(|next| pts >= *next)
            {
                ffi::flush(&mut self.muxer)?;
                let data = self.sink.take();
                segment = Some(Segment {
                    index: self.current,
                    data,
                });
                self.current = self.starts.partition_point(|start| *start <= pts) - 1;
                if self.segments == Segments::Ts {
                    ffi::resend_headers(&mut self.muxer);
                }
            }
            packet.rescale_ts(lane.base, lane.output_base);
            packet.set_stream(lane.output);
            packet.set_position(-1);
            packet.write(&mut self.muxer)?;
            if segment.is_some() {
                return Ok(segment);
            }
        }
    }
}

fn video_frames(
    work: &mut VideoWork,
    start: i64,
    queue: &mut VecDeque<Packet>,
) -> Result<(), Error> {
    while work.decoder.receive_frame(&mut work.decoded).is_ok() {
        let timestamp = work.decoded.timestamp();
        work.decoded.set_pts(timestamp);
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
        if let Some(mut source) = work.graph.get("in") {
            source.source().add(&work.decoded)?;
        }
        filtered_audio(work, start, queue)?;
    }
    Ok(())
}

fn filtered_audio(
    work: &mut AudioWork,
    start: i64,
    queue: &mut VecDeque<Packet>,
) -> Result<(), Error> {
    let encoder_base = work.encoder.time_base();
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
        let samples = i64::try_from(work.filtered.samples()).unwrap_or(0);
        let end = (pts + samples.rescale(Rational(1, AUDIO_SAMPLE_RATE), work.sink_base))
            .rescale(work.sink_base, MICROSECONDS);
        if end <= start {
            continue;
        }
        work.filtered
            .set_pts(Some(pts.rescale(work.sink_base, encoder_base)));
        work.encoder.send_frame(&work.filtered)?;
        encoded(&mut work.encoder, queue);
    }
}

fn finish(lane: &mut Lane, start: i64) -> Result<(), Error> {
    match &mut lane.work {
        Work::Copy => {}
        Work::Video(work) => {
            work.decoder.send_eof()?;
            video_frames(work, start, &mut lane.queue)?;
            if let Some(mut source) = work.graph.get("in") {
                source.source().flush()?;
            }
            filtered_video(work, start, &mut lane.queue)?;
            work.encoder.send_eof()?;
            encoded(&mut work.encoder, &mut lane.queue);
        }
        Work::Audio(work) => {
            work.decoder.send_eof()?;
            audio_frames(work, start, &mut lane.queue)?;
            if let Some(mut source) = work.graph.get("in") {
                source.source().flush()?;
            }
            filtered_audio(work, start, &mut lane.queue)?;
            work.encoder.send_eof()?;
            encoded(&mut work.encoder, &mut lane.queue);
        }
    }
    Ok(())
}
