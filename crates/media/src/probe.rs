use std::collections::HashMap;
use std::io::{Read, Seek};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use bytes::Bytes;
use crabby_config::media;
use ffmpeg::format::context::{Input, StreamIo};
use ffmpeg::format::stream::{Disposition, Stream};
use ffmpeg::media::Type;
use ffmpeg::util::color::TransferCharacteristic;
use ffmpeg::util::mathematics::Rescale;
use ffmpeg::{Dictionary, Rational};
use ffmpeg_next as ffmpeg;

use crate::Error;
use crate::ffi;
use crate::info::{
    Attachment, Audio, Chapter, Dovi, Kind, MediaInfo, Range, StreamInfo, Subtitle, Video,
};

const IO_BUFFER_BYTES: usize = 64 * 1024;
const MICROSECONDS: Rational = Rational(1, 1_000_000);
const MICROSECONDS_PER_MILLISECOND: i64 = 1000;
const SMALLEST_PROBE_BYTES: u64 = 32;
const SHORTEST_PROBE_DURATION: Duration = Duration::from_millis(1);
const DOVI_SDR_COMPATIBLE: u8 = 2;
const DOVI_HDR10_COMPATIBLE: u8 = 1;
const MAX_REORDER_MICROS: i64 = 1_000_000;
const MAX_CUE_STARTS: usize = 65_536;
const MATROSKA: &str = "matroska";
const DOVI_HLG_COMPATIBLE: u8 = 4;
const DOVI_PROFILE_WITH_ENHANCEMENT: u8 = 7;
pub(crate) const TEXT_SUBTITLES: [&str; 8] = [
    "subrip", "ass", "ssa", "webvtt", "mov_text", "text", "srt", "microdvd",
];

pub struct Demuxer {
    input: Input,
}

pub fn init() -> Result<(), Error> {
    static READY: std::sync::OnceLock<Result<(), Error>> = std::sync::OnceLock::new();
    READY
        .get_or_init(|| {
            ffmpeg::init()?;
            ffmpeg::util::log::set_level(ffmpeg::util::log::Level::Error);
            Ok(())
        })
        .clone()
}

pub fn open<R: Read + Seek + Send + 'static>(
    reader: R,
    cancel: Arc<AtomicBool>,
) -> Result<Demuxer, Error> {
    let mut input = input(reader, cancel, (media::PROBE_BYTES, media::PROBE_DURATION))?;
    if input.format().name().contains(MATROSKA) {
        let start = ffi::start_time(&input).unwrap_or(0);
        let _ = input.seek(start, ..start);
    }
    Ok(Demuxer { input })
}

pub fn open_header<R: Read + Seek + Send + 'static>(
    reader: R,
    cancel: Arc<AtomicBool>,
) -> Result<Demuxer, Error> {
    let input = input(
        reader,
        cancel,
        (SMALLEST_PROBE_BYTES, SHORTEST_PROBE_DURATION),
    )?;
    Ok(Demuxer { input })
}

fn micros(duration: Duration) -> i64 {
    let millis = i64::try_from(duration.as_millis()).unwrap_or(i64::MAX);
    millis.saturating_mul(MICROSECONDS_PER_MILLISECOND)
}

fn input<R: Read + Seek + Send + 'static>(
    reader: R,
    cancel: Arc<AtomicBool>,
    (probe_bytes, probe_duration): (u64, Duration),
) -> Result<Input, Error> {
    init()?;
    let io = StreamIo::from_read_seek_with_capacity(reader, IO_BUFFER_BYTES)?;
    let mut options = Dictionary::new();
    options.set("probesize", &probe_bytes.to_string());
    options.set("analyzeduration", &micros(probe_duration).to_string());
    let input = ffi::open_input(io, options, cancel)?;
    if input.nb_streams() == 0 {
        return Err(Error::NoStreams);
    }
    Ok(input)
}

fn seconds(value: i64, base: Rational) -> Option<Duration> {
    if value == ffmpeg::ffi::AV_NOPTS_VALUE || base.denominator() == 0 {
        return None;
    }
    let seconds = value as f64 * f64::from(base.numerator()) / f64::from(base.denominator());
    (seconds.is_finite() && seconds >= 0.0).then(|| Duration::from_secs_f64(seconds))
}

fn rate(value: Rational) -> Option<f64> {
    (value.numerator() > 0 && value.denominator() > 0)
        .then(|| f64::from(value.numerator()) / f64::from(value.denominator()))
}

fn range(transfer: TransferCharacteristic, dovi: Option<Dovi>) -> Range {
    match dovi {
        Some(dovi) if dovi.profile == DOVI_PROFILE_WITH_ENHANCEMENT && dovi.enhancement_layer => {
            Range::DoviWithEl
        }
        Some(dovi) if dovi.base_layer || dovi.rpu => match dovi.compatibility {
            DOVI_HDR10_COMPATIBLE => Range::DoviWithHdr10,
            DOVI_HLG_COMPATIBLE => Range::DoviWithHlg,
            DOVI_SDR_COMPATIBLE => Range::DoviWithSdr,
            _ => Range::Dovi,
        },
        _ => match transfer {
            TransferCharacteristic::SMPTE2084 => Range::Hdr10,
            TransferCharacteristic::ARIB_STD_B67 => Range::Hlg,
            _ => Range::Sdr,
        },
    }
}

fn name(value: Option<&'static str>) -> Option<String> {
    value
        .filter(|name| !name.is_empty() && *name != "unknown" && *name != "reserved")
        .map(str::to_owned)
}

impl Demuxer {
    pub fn info(&self) -> MediaInfo {
        let matroska = self
            .input
            .format()
            .name()
            .split(',')
            .any(|name| name == MATROSKA);
        let streams = self
            .input
            .streams()
            .map(|stream| {
                let mut info = describe(&stream);
                if let Kind::Subtitle(subtitle) = &mut info.kind
                    && subtitle.text
                    && matroska
                {
                    subtitle.reads = crate::indexed::planned_reads(ffi::index_positions(&stream));
                }
                info
            })
            .collect();
        let chapters = self
            .input
            .chapters()
            .filter_map(|chapter| {
                let base = chapter.time_base();
                Some(Chapter {
                    start: seconds(chapter.start(), base)?,
                    end: seconds(chapter.end(), base)?,
                    title: chapter.metadata().get("title").map(str::to_owned),
                })
            })
            .collect();
        let duration = self.input.duration();
        MediaInfo {
            format: self.input.format().name().to_owned(),
            duration: seconds(duration, Rational::new(1, ffmpeg::ffi::AV_TIME_BASE)),
            bit_rate: u64::try_from(self.input.bit_rate())
                .ok()
                .filter(|rate| *rate > 0),
            streams,
            chapters,
        }
    }

    pub fn input(&mut self) -> &mut Input {
        &mut self.input
    }

    pub fn cue_starts(&self) -> Vec<Duration> {
        let offset = ffi::start_time(&self.input).unwrap_or(0);
        let mut starts: Vec<Duration> = self
            .input
            .streams()
            .filter(|stream| {
                stream.parameters().medium() == Type::Subtitle
                    && TEXT_SUBTITLES.contains(&stream.parameters().id().name())
            })
            .flat_map(|stream| {
                let base = stream.time_base();
                ffi::keyframes(&stream)
                    .0
                    .into_iter()
                    .map(move |(timestamp, _)| {
                        let micros = timestamp.rescale(base, MICROSECONDS).saturating_sub(offset);
                        Duration::from_micros(u64::try_from(micros).unwrap_or(0))
                    })
            })
            .collect();
        starts.sort_unstable();
        starts.dedup();
        starts.truncate(MAX_CUE_STARTS);
        starts
    }

    pub fn keyframes(&self) -> Vec<Duration> {
        let mut frames: Vec<Duration> = self
            .keyframe_entries()
            .into_iter()
            .map(|(time, _)| time)
            .collect();
        frames.sort_unstable();
        frames.dedup();
        frames
    }

    pub fn seek_points(&self) -> Vec<(Duration, u64)> {
        let mut points: Vec<(Duration, u64)> = self
            .keyframe_entries()
            .into_iter()
            .filter_map(|(time, position)| Some((time, u64::try_from(position).ok()?)))
            .collect();
        points.sort_unstable();
        points.dedup_by_key(|(time, _)| *time);
        points
    }

    fn keyframe_entries(&self) -> Vec<(Duration, i64)> {
        let Some(stream) = self.input.streams().find(|stream| {
            stream.parameters().medium() == Type::Video
                && !stream.disposition().contains(Disposition::ATTACHED_PIC)
        }) else {
            return Vec::new();
        };
        let base = stream.time_base();
        let offset = ffi::start_time(&self.input).unwrap_or(0);
        let (entries, earliest) = ffi::keyframes(&stream);
        let presentation = stream.start_time();
        let reorder = earliest
            .filter(|_| presentation != ffmpeg::ffi::AV_NOPTS_VALUE)
            .map(|earliest| presentation.saturating_sub(earliest))
            .filter(|shift| *shift >= 0 && shift.rescale(base, MICROSECONDS) <= MAX_REORDER_MICROS)
            .unwrap_or(0);
        entries
            .into_iter()
            .map(|(timestamp, position)| {
                let micros = timestamp
                    .saturating_add(reorder)
                    .rescale(base, MICROSECONDS)
                    .saturating_sub(offset);
                (
                    Duration::from_micros(u64::try_from(micros).unwrap_or(0)),
                    position,
                )
            })
            .collect()
    }

    pub fn attachment(&self, index: usize) -> Option<Vec<u8>> {
        let stream = self.input.stream(index)?;
        (stream.parameters().medium() == Type::Attachment).then(|| ffi::extradata(&stream).to_vec())
    }

    pub fn attachments(&self) -> HashMap<usize, Bytes> {
        self.input
            .streams()
            .filter(|stream| stream.parameters().medium() == Type::Attachment)
            .map(|stream| {
                (
                    stream.index(),
                    Bytes::copy_from_slice(ffi::extradata(&stream)),
                )
            })
            .collect()
    }
}

fn describe(stream: &Stream) -> StreamInfo {
    let parameters = stream.parameters();
    let details = ffi::details(stream);
    let metadata = stream.metadata();
    let codec = parameters.id().name().to_owned();
    let kind = match parameters.medium() {
        Type::Video => {
            let dovi = details.dovi;
            Kind::Video(Video {
                width: details.width,
                height: details.height,
                level: details.level,
                bit_depth: details.bit_depth,
                pixel_format: details.pixel_format,
                frame_rate: rate(stream.avg_frame_rate()).or_else(|| rate(stream.rate())),
                interlaced: details.interlaced,
                color_transfer: name(details.transfer.name()),
                color_primaries: name(details.primaries.name()),
                color_space: name(details.space.name()),
                range: range(details.transfer, dovi),
                dovi,
                codec_tag: details.tag,
                anamorphic: details.anamorphic,
            })
        }
        Type::Audio => Kind::Audio(Audio {
            channels: details.channels,
            layout: details.layout,
            sample_rate: details.sample_rate,
            bit_depth: details.raw_bits,
        }),
        Type::Subtitle => Kind::Subtitle(Subtitle {
            text: TEXT_SUBTITLES.contains(&codec.as_str()),
            reads: None,
        }),
        Type::Attachment => Kind::Attachment(Attachment {
            file_name: metadata.get("filename").map(str::to_owned),
            mime_type: metadata.get("mimetype").map(str::to_owned),
            size: details.extradata_size,
        }),
        _ => Kind::Other,
    };
    let disposition = stream.disposition();
    StreamInfo {
        index: stream.index(),
        codec,
        profile: details.profile,
        language: metadata
            .get("language")
            .filter(|language| *language != "und")
            .map(str::to_owned),
        title: metadata.get("title").map(str::to_owned),
        default: disposition.contains(Disposition::DEFAULT),
        forced: disposition.contains(Disposition::FORCED),
        hearing_impaired: disposition.contains(Disposition::HEARING_IMPAIRED),
        bit_rate: u64::try_from(parameters.bit_rate())
            .ok()
            .filter(|rate| *rate > 0),
        kind,
    }
}
