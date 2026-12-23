use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};

use bytes::Bytes;
use ffmpeg::format::context::Output as Muxer;
use ffmpeg::format::{Sample, sample};
use ffmpeg::util::mathematics::Rescale;
use ffmpeg::{Packet, Rational, codec, frame};
use ffmpeg_next as ffmpeg;

use crate::decide::AudioCodec;
use crate::session::{Sink, open_audio_encoder};
use crate::{Demuxer, Error, ffi};

const LAST_AC3_BITSTREAM_ID: u8 = 8;
const MAX_CANDIDATES: usize = 16;
const READ_AHEAD_BYTES: usize = 32 * 1024 * 1024;
const PACKETS_OF_WHOLE_SYNC_FRAMES: i64 = 6;
const SECONDS: Rational = Rational(1, 1);
const LEAD_SECONDS: i64 = 2;

pub(crate) const fn needs_packet(codec: codec::Id) -> bool {
    matches!(codec, codec::Id::AC3 | codec::Id::EAC3)
}

pub(crate) const fn needs_extradata(codec: codec::Id) -> bool {
    !needs_packet(codec) && !matches!(codec, codec::Id::MP3)
}

fn is_usable(codec: codec::Id, data: &[u8]) -> bool {
    if codec == codec::Id::AC3 {
        return ffi::dolby_frame(data)
            .is_some_and(|frame| frame.bitstream_id <= LAST_AC3_BITSTREAM_ID);
    }
    let mut rest = data;
    while !rest.is_empty() {
        let Some(frame) = ffi::dolby_frame(rest) else {
            return false;
        };
        rest = &rest[frame.size..];
    }
    !data.is_empty()
}

pub(crate) struct ReadAhead {
    pub packets: VecDeque<Packet>,
    pub usable: Option<Packet>,
}

pub(crate) fn read_ahead(
    demuxer: &mut Demuxer,
    (stream, codec): (usize, codec::Id),
    cancel: &AtomicBool,
) -> Result<ReadAhead, Error> {
    let mut packets = VecDeque::new();
    let mut usable = None;
    let mut bytes = 0;
    let mut candidates = 0;
    while usable.is_none() && bytes < READ_AHEAD_BYTES && candidates < MAX_CANDIDATES {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let mut packet = Packet::empty();
        match packet.read(demuxer.input()) {
            Ok(()) => {}
            Err(ffmpeg::Error::Eof) => break,
            Err(_) if cancel.load(Ordering::Relaxed) => return Err(Error::Cancelled),
            Err(error) => return Err(Error::from(error)),
        }
        bytes += packet.size();
        if packet.stream() == stream {
            candidates += 1;
            if packet.data().is_some_and(|data| is_usable(codec, data)) {
                usable = Some(packet.clone());
            }
        }
        packets.push_back(packet);
    }
    Ok(ReadAhead { packets, usable })
}

pub(crate) fn silent_packet(
    codec: AudioCodec,
    channels: u16,
    bit_rate: u64,
    rate: i32,
) -> Result<Packet, Error> {
    let (mut encoder, format, layout) = open_audio_encoder(codec, channels, bit_rate, rate, false)?;
    if format != Sample::F32(sample::Type::Planar) {
        return Err(Error::Unsupported("a silent frame in this sample format"));
    }
    let samples = usize::try_from(encoder.frame_size()).unwrap_or(0);
    let mut silence = frame::Audio::new(format, samples, layout);
    silence.set_rate(encoder.rate());
    for plane in 0..silence.planes() {
        silence.plane_mut::<f32>(plane).fill(0.0);
    }
    silence.set_pts(Some(0));
    encoder.send_frame(&silence)?;
    encoder.send_eof()?;
    let mut packet = Packet::empty();
    encoder.receive_packet(&mut packet)?;
    Ok(packet)
}

pub(crate) fn write_header(
    muxer: &mut Muxer,
    sink: &Sink,
    (output, base): (usize, Rational),
    packet: &Packet,
) -> Result<Bytes, Error> {
    let output_base = muxer.stream(output).ok_or(Error::NoStreams)?.time_base();
    let step = packet.duration().rescale(base, output_base).max(1);
    let start = -LEAD_SECONDS.rescale(SECONDS, output_base);
    for number in 0..PACKETS_OF_WHOLE_SYNC_FRAMES {
        let mut packet = packet.clone();
        let at = start + number * step;
        packet.set_stream(output);
        packet.set_position(-1);
        packet.set_pts(Some(at));
        packet.set_dts(Some(at));
        packet.set_duration(step);
        packet.write(muxer)?;
    }
    ffi::flush(muxer)?;
    let header = sink.take();
    ffi::flush(muxer)?;
    let fragment = sink.take();
    ffi::expect_time_jump(muxer);
    if header.is_empty() || fragment.is_empty() {
        return Err(Error::Unsupported("this audio in fMP4"));
    }
    Ok(header)
}
