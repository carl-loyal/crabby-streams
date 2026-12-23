use std::io::{self, Cursor, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex};

use ffmpeg::codec::{self, encoder};
use ffmpeg::format::context::{Output, StreamIo};
use ffmpeg::format::{Pixel, Sample, sample};
use ffmpeg::util::channel_layout::ChannelLayout;
use ffmpeg::util::color;
use ffmpeg::util::frame;
use ffmpeg::{Dictionary, Packet, Rational};
use ffmpeg_next as ffmpeg;

use crate::ffi::testing;
use crate::info::Dovi;

pub const FRAME_RATE: i32 = 25;
pub const SAMPLE_RATE: i32 = 48_000;
const KEYFRAME_INTERVAL: u32 = FRAME_RATE as u32;
const MILLISECONDS: Rational = Rational(1, 1000);
const AUDIO_BIT_RATE: usize = 96_000;
const TEN_BIT_MAX: u16 = 1023;
const EIGHT_BIT_MAX: u8 = 255;
const TONE_HERTZ: f32 = 440.0;
const TONE_LEVEL: f32 = 0.2;
const DISPOSITION_DEFAULT: i32 = 1;
const DISPOSITION_FORCED: i32 = 0x40;

#[derive(Clone, Default)]
pub struct Shared(Arc<Mutex<Cursor<Vec<u8>>>>);

impl Shared {
    pub fn bytes(&self) -> Vec<u8> {
        self.0.lock().expect("the buffer").get_ref().clone()
    }
}

impl Write for Shared {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("the buffer").write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Shared {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.0.lock().expect("the buffer").seek(position)
    }
}

#[derive(Clone)]
pub struct VideoTrack {
    pub encoder: &'static str,
    pub width: u32,
    pub height: u32,
    pub frames: i64,
    pub hdr: bool,
    pub dovi: Option<Dovi>,
    pub aspect: (i32, i32),
    pub b_frames: usize,
    pub open_gop: bool,
}

#[derive(Clone)]
pub struct AudioTrack {
    pub language: &'static str,
    pub default: bool,
    pub codec: codec::Id,
    pub delay_seconds: i64,
    pub quiet_end_seconds: i64,
    pub parts: Vec<(i32, ChannelLayout)>,
}

impl AudioTrack {
    pub fn stereo(language: &'static str, default: bool) -> Self {
        Self {
            language,
            default,
            codec: codec::Id::AAC,
            delay_seconds: 0,
            quiet_end_seconds: 0,
            parts: vec![(SAMPLE_RATE, ChannelLayout::STEREO)],
        }
    }
}

#[derive(Clone)]
pub struct SubtitleTrack {
    pub language: &'static str,
    pub title: &'static str,
    pub forced: bool,
    pub lines: Vec<(i64, i64, &'static str)>,
}

#[derive(Clone)]
pub struct ScriptTrack {
    pub header: &'static str,
    pub events: Vec<(i64, i64, &'static str)>,
}

#[derive(Clone)]
pub struct ImageTrack {
    pub codec: codec::Id,
    pub extradata: Vec<u8>,
    pub packets: Vec<(i64, i64, Vec<u8>)>,
}

#[derive(Clone)]
pub struct Spec {
    pub format: &'static str,
    pub video: VideoTrack,
    pub audio: Vec<AudioTrack>,
    pub subtitles: Vec<SubtitleTrack>,
    pub scripts: Vec<ScriptTrack>,
    pub images: Vec<ImageTrack>,
    pub chapters: Vec<(i64, i64, &'static str)>,
    pub attachment: Option<(&'static str, &'static str, Vec<u8>)>,
}

impl Spec {
    pub fn h264() -> Self {
        Self {
            format: "matroska",
            video: VideoTrack {
                encoder: "libx264",
                width: 320,
                height: 240,
                frames: 50,
                hdr: false,
                dovi: None,
                aspect: (1, 1),
                b_frames: 0,
                open_gop: false,
            },
            audio: vec![AudioTrack::stereo("jpn", true)],
            subtitles: Vec::new(),
            scripts: Vec::new(),
            images: Vec::new(),
            chapters: Vec::new(),
            attachment: None,
        }
    }

    pub fn hevc_hdr(dovi: Option<Dovi>) -> Self {
        Self {
            video: VideoTrack {
                encoder: "libx265",
                width: 128,
                height: 128,
                frames: 10,
                hdr: true,
                dovi,
                aspect: (1, 1),
                b_frames: 0,
                open_gop: false,
            },
            audio: Vec::new(),
            ..Self::h264()
        }
    }
}

fn language(stream: &mut ffmpeg::format::stream::StreamMut<'_>, language: &str, title: &str) {
    let mut metadata = Dictionary::new();
    metadata.set("language", language);
    if !title.is_empty() {
        metadata.set("title", title);
    }
    stream.set_metadata(metadata);
}

fn drain_video(encoder: &mut encoder::Video, output: &mut Output, index: usize, base: Rational) {
    let mut packet = Packet::empty();
    while encoder.receive_packet(&mut packet).is_ok() {
        packet.set_stream(index);
        packet.rescale_ts(base, output.stream(index).expect("a stream").time_base());
        packet.write_interleaved(output).expect("a packet");
    }
}

fn drain_audio(encoder: &mut encoder::Audio, output: &mut Output, index: usize, base: Rational) {
    let mut packet = Packet::empty();
    while encoder.receive_packet(&mut packet).is_ok() {
        packet.set_stream(index);
        packet.rescale_ts(base, output.stream(index).expect("a stream").time_base());
        packet.write_interleaved(output).expect("a packet");
    }
}

fn picture(track: &VideoTrack, number: i64) -> frame::Video {
    let pixel = if track.hdr {
        Pixel::YUV420P10LE
    } else {
        Pixel::YUV420P
    };
    let mut picture = frame::Video::new(pixel, track.width, track.height);
    let shift = usize::try_from(number).expect("a frame number");
    for plane in 0..3 {
        let stride = picture.stride(plane);
        let rows = if plane == 0 {
            track.height
        } else {
            track.height / 2
        };
        let columns = if plane == 0 {
            track.width
        } else {
            track.width / 2
        };
        let data = picture.data_mut(plane);
        for row in 0..rows as usize {
            for column in 0..columns as usize {
                let value = (row + column + shift * 3 + plane * 40) % 256;
                if track.hdr {
                    let sample = u16::try_from(value * 4)
                        .unwrap_or(TEN_BIT_MAX)
                        .min(TEN_BIT_MAX);
                    let at = row * stride + column * 2;
                    data[at..at + 2].copy_from_slice(&sample.to_le_bytes());
                } else {
                    data[row * stride + column] = u8::try_from(value).unwrap_or(EIGHT_BIT_MAX);
                }
            }
        }
    }
    picture.set_pts(Some(number));
    picture
}

fn audio_encoder(
    codec: ffmpeg::Codec,
    rate: i32,
    layout: ChannelLayout,
    global: bool,
) -> encoder::Audio {
    let mut context = codec::context::Context::new_with_codec(codec)
        .encoder()
        .audio()
        .expect("an audio encoder");
    context.set_rate(rate);
    context.set_channel_layout(layout);
    context.set_format(Sample::F32(sample::Type::Planar));
    context.set_time_base(Rational(1, rate));
    context.set_bit_rate(AUDIO_BIT_RATE);
    if global {
        context.set_flags(codec::Flags::GLOBAL_HEADER);
    }
    context.open_as(codec).expect("an open audio encoder")
}

fn tone(rate: i32, samples: i64) -> Vec<f32> {
    (0..samples)
        .map(|sample| {
            let time = sample as f32 / rate as f32;
            (time * TONE_HERTZ * std::f32::consts::TAU).sin() * TONE_LEVEL
        })
        .collect()
}

fn encode_tone(
    encoder: &mut encoder::Audio,
    (rate, layout): (i32, ChannelLayout),
    first_sample: i64,
    tone: &[f32],
    mut drain: impl FnMut(&mut encoder::Audio),
) {
    let size = usize::try_from(encoder.frame_size()).expect("a frame size");
    for (number, chunk) in tone.chunks(size).enumerate() {
        let mut samples = frame::Audio::new(Sample::F32(sample::Type::Planar), chunk.len(), layout);
        samples.set_rate(rate.unsigned_abs());
        for channel in 0..samples.planes() {
            samples.plane_mut::<f32>(channel)[..chunk.len()].copy_from_slice(chunk);
        }
        let position = i64::try_from(number * size).expect("a position");
        samples.set_pts(Some(first_sample + position));
        encoder.send_frame(&samples).expect("samples");
        drain(encoder);
    }
    encoder.send_eof().expect("the end of the audio");
    drain(encoder);
}

pub fn build(spec: &Spec) -> Vec<u8> {
    crate::init().expect("FFmpeg");
    let target = Shared::default();
    let io = StreamIo::from_write_seek(target.clone()).expect("an output");
    let mut output =
        ffmpeg::format::output_to_stream(io, None, Some(spec.format)).expect("a muxer");
    let global = output
        .format()
        .flags()
        .contains(ffmpeg::format::Flags::GLOBAL_HEADER);
    let video_base = Rational(1, FRAME_RATE);
    let codec = encoder::find_by_name(spec.video.encoder).expect("the video encoder");
    let mut context = codec::context::Context::new_with_codec(codec)
        .encoder()
        .video()
        .expect("a video encoder");
    context.set_width(spec.video.width);
    context.set_height(spec.video.height);
    context.set_time_base(video_base);
    context.set_frame_rate(Some(Rational(FRAME_RATE, 1)));
    context.set_gop(KEYFRAME_INTERVAL);
    context.set_aspect_ratio(Rational(spec.video.aspect.0, spec.video.aspect.1));
    context.set_max_b_frames(spec.video.b_frames);
    if spec.video.hdr {
        context.set_format(Pixel::YUV420P10LE);
        context.set_color_transfer_characteristic(color::TransferCharacteristic::SMPTE2084);
        context.set_color_primaries(color::Primaries::BT2020);
        context.set_colorspace(color::Space::BT2020NCL);
        context.set_color_range(color::Range::MPEG);
    } else {
        context.set_format(Pixel::YUV420P);
    }
    if global {
        context.set_flags(codec::Flags::GLOBAL_HEADER);
    }
    let mut options = Dictionary::new();
    options.set("preset", "ultrafast");
    if spec.video.open_gop {
        options.set(
            "x264-params",
            "open-gop=1:bluray-compat=1:nal-hrd=vbr:vbv-maxrate=8000:vbv-bufsize=8000:\
             keyint=48:min-keyint=1:b-pyramid=strict:bframes=3",
        );
    }
    if spec.video.encoder == "libx265" {
        options.set("x265-params", "log-level=error");
    }
    let mut video = context
        .open_as_with(codec, options)
        .expect("an open video encoder");
    let video_index = {
        let mut stream = output.add_stream(codec).expect("a video stream");
        stream.set_parameters(&video);
        stream.set_time_base(video_base);
        if let Some(dovi) = spec.video.dovi {
            testing::add_dovi(&mut stream, dovi);
        }
        stream.index()
    };
    let mut audio = Vec::new();
    for track in &spec.audio {
        let codec = encoder::find(track.codec).expect("the audio encoder");
        let encoders: Vec<_> = track
            .parts
            .iter()
            .map(|(rate, layout)| audio_encoder(codec, *rate, *layout, global))
            .collect();
        let mut stream = output.add_stream(codec).expect("an audio stream");
        stream.set_parameters(encoders.first().expect("an audio part"));
        stream.set_time_base(Rational(1, SAMPLE_RATE));
        language(&mut stream, track.language, "");
        testing::set_disposition(
            &mut stream,
            if track.default {
                DISPOSITION_DEFAULT
            } else {
                0
            },
        );
        audio.push((stream.index(), track, encoders));
    }
    let mut subtitles = Vec::new();
    for track in &spec.subtitles {
        let mut stream = output
            .add_stream(codec::Id::SUBRIP)
            .expect("a subtitle stream");
        let mut parameters = codec::Parameters::new();
        parameters.set_medium(ffmpeg::media::Type::Subtitle);
        parameters.set_id(codec::Id::SUBRIP);
        stream.set_parameters(parameters);
        stream.set_time_base(MILLISECONDS);
        language(&mut stream, track.language, track.title);
        testing::set_disposition(
            &mut stream,
            if track.forced { DISPOSITION_FORCED } else { 0 },
        );
        subtitles.push((stream.index(), track.lines.clone()));
    }
    let mut packets: Vec<(usize, i64, i64, Vec<u8>)> = Vec::new();
    for (index, lines) in &subtitles {
        for (start, end, line) in lines {
            packets.push((*index, *start, *end, line.as_bytes().to_vec()));
        }
    }
    for track in &spec.scripts {
        let mut stream = output.add_stream(codec::Id::ASS).expect("a script stream");
        let mut parameters = codec::Parameters::new();
        parameters.set_medium(ffmpeg::media::Type::Subtitle);
        parameters.set_id(codec::Id::ASS);
        stream.set_parameters(parameters);
        stream.set_time_base(MILLISECONDS);
        testing::set_extradata(&mut stream, track.header.as_bytes());
        let index = stream.index();
        for (order, (start, end, event)) in track.events.iter().enumerate() {
            packets.push((index, *start, *end, format!("{order},{event}").into_bytes()));
        }
    }
    for track in &spec.images {
        let mut stream = output.add_stream(track.codec).expect("an image stream");
        let mut parameters = codec::Parameters::new();
        parameters.set_medium(ffmpeg::media::Type::Subtitle);
        parameters.set_id(track.codec);
        stream.set_parameters(parameters);
        stream.set_time_base(MILLISECONDS);
        if !track.extradata.is_empty() {
            testing::set_extradata(&mut stream, &track.extradata);
        }
        let index = stream.index();
        for (start, end, data) in &track.packets {
            packets.push((index, *start, *end, data.clone()));
        }
    }
    if let Some((name, mime, data)) = &spec.attachment {
        let mut stream = output
            .add_stream(codec::Id::TTF)
            .expect("an attachment stream");
        let mut parameters = codec::Parameters::new();
        parameters.set_medium(ffmpeg::media::Type::Attachment);
        parameters.set_id(codec::Id::TTF);
        stream.set_parameters(parameters);
        let mut metadata = Dictionary::new();
        metadata.set("filename", name);
        metadata.set("mimetype", mime);
        stream.set_metadata(metadata);
        testing::set_extradata(&mut stream, data);
    }
    for (id, (start, end, title)) in spec.chapters.iter().enumerate() {
        output
            .add_chapter(
                i64::try_from(id).expect("an id"),
                MILLISECONDS,
                *start,
                *end,
                title,
            )
            .expect("a chapter");
    }
    output.write_header().expect("a header");
    for (index, start, end, data) in &packets {
        let mut packet = Packet::copy(data);
        let base = output.stream(*index).expect("a stream").time_base();
        packet.set_stream(*index);
        packet.set_pts(Some(*start));
        packet.set_dts(Some(*start));
        packet.set_duration(end - start);
        packet.rescale_ts(MILLISECONDS, base);
        packet
            .write_interleaved(&mut output)
            .expect("a subtitle packet");
    }
    for number in 0..spec.video.frames {
        video
            .send_frame(&picture(&spec.video, number))
            .expect("a frame");
        drain_video(&mut video, &mut output, video_index, video_base);
    }
    video.send_eof().expect("the end of the video");
    drain_video(&mut video, &mut output, video_index, video_base);
    for (index, track, encoders) in &mut audio {
        let quiet_seconds = track.delay_seconds + track.quiet_end_seconds;
        let sounding = spec.video.frames - quiet_seconds * i64::from(FRAME_RATE);
        let part_frames = sounding / i64::try_from(encoders.len()).expect("a count");
        let mut first_frame = track.delay_seconds * i64::from(FRAME_RATE);
        for ((rate, layout), encoder) in track.parts.iter().zip(encoders) {
            let samples_per_frame = i64::from(rate / FRAME_RATE);
            let first_sample = first_frame * samples_per_frame;
            let tone = tone(*rate, part_frames * samples_per_frame);
            encode_tone(encoder, (*rate, *layout), first_sample, &tone, |encoder| {
                drain_audio(encoder, &mut output, *index, Rational(1, *rate));
            });
            first_frame += part_frames;
        }
    }
    output.write_trailer().expect("a trailer");
    drop(output);
    target.bytes()
}
