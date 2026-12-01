use std::collections::HashMap;
use std::fmt::{self, Write as _};
use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::Bytes;
use ffmpeg::format::context::StreamIo;
use ffmpeg::format::stream::Stream;
use ffmpeg::util::mathematics::Rescale;
use ffmpeg::{Packet, Rational, codec, decoder, encoder, format};
use ffmpeg_next as ffmpeg;

use crate::ffi::{self, Piece};
use crate::info::{Attachment, Kind, MediaInfo};
use crate::probe::TEXT_SUBTITLES;
use crate::session::Sink;
use crate::{Demuxer, Error};

const MICROSECONDS: Rational = Rational(1, 1_000_000);
const MICROSECONDS_PER_MILLISECOND: i64 = 1000;
const MILLISECONDS_PER_CENTISECOND: u128 = 10;
const SECONDS_PER_MINUTE: u64 = 60;
const MINUTES_PER_HOUR: u64 = 60;
const DEFAULT_CUE: Duration = Duration::from_secs(5);
const TOUCHING_GAP: Duration = Duration::from_millis(50);
const OPEN_END: u32 = u32::MAX;
const IO_BUFFER_BYTES: usize = 64 * 1024;
const EVENT_FIELDS_BEFORE_TEXT: usize = 7;
const EVENTS_SECTION: &str = "[Events]";
const EVENT_FORMAT: &str =
    "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text";
const DEFAULT_HEADER: &str = "[Script Info]\nScriptType: v4.00+\nPlayResX: 384\n\
     PlayResY: 288\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, \
     SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, \
     ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, \
     MarginV, Encoding\nStyle: Default,Arial,16,&Hffffff,&Hffffff,&H0,&H0,0,0,0,0,100,100,\
     0,0,1,1,0,2,10,10,10,0\n\n";
const PLAIN_EVENT_PREFIX: &str = "0,Default,,0,0,0,,";
const VTT_HEADER: &str = "WEBVTT\n\n";
const STYLE_TAGS: [char; 3] = ['i', 'b', 'u'];
const DRAWING_TAG: char = 'p';
const RESET_TAG: char = 'r';
const FONT_EXTENSIONS: [&str; 4] = ["ttf", "otf", "ttc", "otc"];
const FONT_MIME_WORDS: [&str; 3] = ["font", "truetype", "opentype"];
const DEFAULT_FONT_EXTENSION: &str = "ttf";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextFormat {
    Vtt,
    Srt,
    Ass,
    Json,
}

const TICKS_PER_MICROSECOND: u64 = 10;

impl TextFormat {
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "vtt" | "webvtt" => Some(Self::Vtt),
            "srt" | "subrip" => Some(Self::Srt),
            "ass" | "ssa" => Some(Self::Ass),
            "js" | "json" => Some(Self::Json),
            _ => None,
        }
    }

    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Vtt => "text/vtt",
            Self::Srt => "application/x-subrip",
            Self::Ass => "text/x-ssa",
            Self::Json => "application/json",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cue {
    pub start: Duration,
    pub end: Duration,
    pub event: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Script {
    pub header: String,
    pub cues: Vec<Cue>,
}

fn time(micros: i64) -> Duration {
    Duration::from_micros(u64::try_from(micros).unwrap_or(0))
}

fn micros(duration: Duration) -> i64 {
    i64::try_from(duration.as_micros()).unwrap_or(i64::MAX)
}

pub(crate) struct TextReader {
    decoder: decoder::Subtitle,
    decoded: ffi::Decoded,
    base: Rational,
    offset: i64,
}

impl TextReader {
    pub(crate) fn open(stream: &Stream, offset: i64) -> Result<Self, Error> {
        let name = stream.parameters().id().name();
        if !TEXT_SUBTITLES.contains(&name) {
            return Err(Error::Unsupported("a text conversion of an image subtitle"));
        }
        let context = codec::context::Context::from_parameters(stream.parameters())?;
        Ok(Self {
            decoder: context.decoder().subtitle()?,
            decoded: ffi::Decoded::default(),
            base: stream.time_base(),
            offset,
        })
    }

    pub(crate) fn header(&self) -> String {
        ffi::subtitle_header(&self.decoder)
    }

    pub(crate) fn read(&mut self, packet: &Packet, cues: &mut Vec<Cue>) -> Result<(), Error> {
        let Some(pts) = packet.pts() else {
            return Ok(());
        };
        if !ffi::decode_subtitle(&mut self.decoder, packet, &mut self.decoded).unwrap_or(false) {
            return Ok(());
        }
        let at = pts.rescale(self.base, MICROSECONDS) - self.offset;
        let shown = i64::from(self.decoded.start()) * MICROSECONDS_PER_MILLISECOND;
        let hidden = self.decoded.end();
        let start = at + shown;
        let end = if packet.duration() > 0 {
            at + packet.duration().rescale(self.base, MICROSECONDS)
        } else if hidden > self.decoded.start() && hidden != OPEN_END {
            at + i64::from(hidden) * MICROSECONDS_PER_MILLISECOND
        } else {
            start + micros(DEFAULT_CUE)
        };
        if end <= start.max(0) {
            return Ok(());
        }
        for piece in self.decoded.pieces() {
            let event = match piece {
                Piece::Ass(text) => text
                    .split_once(',')
                    .map_or(text, |(_, rest)| rest)
                    .to_owned(),
                Piece::Text(text) => format!(
                    "{PLAIN_EVENT_PREFIX}{}",
                    text.trim_end().replace('\n', "\\N")
                ),
                Piece::Bitmap(_) => continue,
            };
            cues.push(Cue {
                start: time(start),
                end: time(end),
                event,
            });
        }
        Ok(())
    }
}

fn subtitle_stream(demuxer: &mut Demuxer, index: usize) -> Result<Stream<'_>, Error> {
    demuxer
        .input()
        .stream(index)
        .filter(|stream| stream.parameters().medium() == ffmpeg::media::Type::Subtitle)
        .ok_or(Error::NoStreams)
}

pub fn read_subtitle_text(text: Bytes) -> Result<Script, Error> {
    let cancel = Arc::new(AtomicBool::new(false));
    let mut demuxer = crate::probe::open(Cursor::new(text), Arc::clone(&cancel))?;
    let index = demuxer
        .input()
        .streams()
        .find(|stream| stream.parameters().medium() == ffmpeg::media::Type::Subtitle)
        .map(|stream| stream.index())
        .ok_or(Error::NoStreams)?;
    read_text(&mut demuxer, index, &cancel)
}

pub fn read_text(
    demuxer: &mut Demuxer,
    index: usize,
    cancel: &AtomicBool,
) -> Result<Script, Error> {
    let offset = ffi::start_time(demuxer.input()).unwrap_or(0);
    let mut reader = TextReader::open(&subtitle_stream(demuxer, index)?, offset)?;
    let mut cues = Vec::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let mut packet = Packet::empty();
        match packet.read(demuxer.input()) {
            Ok(()) if packet.stream() == index => reader.read(&packet, &mut cues)?,
            Ok(()) => {}
            Err(ffmpeg::Error::Eof) => break,
            Err(_) if cancel.load(Ordering::Relaxed) => return Err(Error::Cancelled),
            Err(error) => return Err(Error::from(error)),
        }
    }
    cues.sort_by_key(|cue| cue.start);
    Ok(Script {
        header: reader.header(),
        cues,
    })
}

struct Clock(Duration, char);

impl fmt::Display for Clock {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let seconds = self.0.as_secs();
        write!(
            formatter,
            "{:02}:{:02}:{:02}{}{:03}",
            seconds / (SECONDS_PER_MINUTE * MINUTES_PER_HOUR),
            seconds / SECONDS_PER_MINUTE % MINUTES_PER_HOUR,
            seconds % SECONDS_PER_MINUTE,
            self.1,
            self.0.subsec_millis()
        )
    }
}

struct AssClock(Duration);

impl fmt::Display for AssClock {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let seconds = self.0.as_secs();
        write!(
            formatter,
            "{}:{:02}:{:02}.{:02}",
            seconds / (SECONDS_PER_MINUTE * MINUTES_PER_HOUR),
            seconds / SECONDS_PER_MINUTE % MINUTES_PER_HOUR,
            seconds % SECONDS_PER_MINUTE,
            u128::from(self.0.subsec_millis()) / MILLISECONDS_PER_CENTISECOND
        )
    }
}

fn apply_tag(
    tag: &str,
    styles: &mut [bool; STYLE_TAGS.len()],
    drawing: &mut bool,
    out: &mut String,
) {
    let digits = |value: &str| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit());
    if tag.starts_with(RESET_TAG) {
        for (slot, name) in STYLE_TAGS.iter().enumerate().rev() {
            if styles[slot] {
                styles[slot] = false;
                let _ = write!(out, "</{name}>");
            }
        }
        return;
    }
    if let Some(level) = tag.strip_prefix(DRAWING_TAG)
        && digits(level)
    {
        *drawing = level.bytes().any(|byte| byte != b'0');
        return;
    }
    for (slot, name) in STYLE_TAGS.iter().enumerate() {
        let Some(value) = tag.strip_prefix(*name) else {
            continue;
        };
        if !digits(value) {
            continue;
        }
        let on = value.bytes().any(|byte| byte != b'0');
        if on != styles[slot] {
            styles[slot] = on;
            let _ = write!(out, "<{}{name}>", if on { "" } else { "/" });
        }
        return;
    }
}

fn escape(character: char, format: TextFormat, out: &mut String) {
    match (format, character) {
        (TextFormat::Vtt | TextFormat::Json, '&') => out.push_str("&amp;"),
        (TextFormat::Vtt | TextFormat::Json, '<') => out.push_str("&lt;"),
        (TextFormat::Vtt | TextFormat::Json, '>') => out.push_str("&gt;"),
        _ => out.push(character),
    }
}

fn plain(event: &str, format: TextFormat) -> String {
    let text = event
        .splitn(EVENT_FIELDS_BEFORE_TEXT + 1, ',')
        .nth(EVENT_FIELDS_BEFORE_TEXT)
        .unwrap_or_default();
    let mut out = String::with_capacity(text.len());
    let mut styles = [false; STYLE_TAGS.len()];
    let mut drawing = false;
    let mut visible = false;
    let mut rest = text;
    while let Some(character) = rest.chars().next() {
        if character == '{'
            && let Some(close) = rest.find('}')
        {
            for tag in rest[1..close].split('\\').skip(1) {
                apply_tag(tag, &mut styles, &mut drawing, &mut out);
            }
            rest = &rest[close + 1..];
            continue;
        }
        if character == '\\' {
            let replacement = match rest.as_bytes().get(1) {
                Some(b'N' | b'n') => Some('\n'),
                Some(b'h') => Some(' '),
                _ => None,
            };
            if let Some(replacement) = replacement {
                if !drawing {
                    out.push(replacement);
                    visible |= !replacement.is_whitespace();
                }
                rest = &rest[2..];
                continue;
            }
        }
        if !drawing {
            escape(character, format, &mut out);
            visible |= !character.is_whitespace();
        }
        rest = &rest[character.len_utf8()..];
    }
    for (slot, name) in STYLE_TAGS.iter().enumerate().rev() {
        if styles[slot] {
            let _ = write!(out, "</{name}>");
        }
    }
    if !visible {
        return String::new();
    }
    let mut lines = String::with_capacity(out.len());
    for line in out.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if !lines.is_empty() {
            lines.push('\n');
        }
        lines.push_str(line);
    }
    lines
}

fn ass_header(header: &str) -> String {
    let mut text = if header.trim().is_empty() {
        DEFAULT_HEADER.to_owned()
    } else {
        header.to_owned()
    };
    if !text.ends_with('\n') {
        text.push('\n');
    }
    if !text.contains(EVENTS_SECTION) {
        let _ = write!(text, "\n{EVENTS_SECTION}\n{EVENT_FORMAT}\n");
    }
    text
}

fn ticks(time: Duration) -> u64 {
    u64::try_from(time.as_micros())
        .unwrap_or(u64::MAX)
        .saturating_mul(TICKS_PER_MICROSECOND)
}

fn plain_cues<'a>(
    cues: impl Iterator<Item = (Duration, Duration, &'a Cue)>,
    format: TextFormat,
) -> Vec<(Duration, Duration, String)> {
    let mut merged: Vec<(Duration, Duration, String)> = Vec::new();
    let mut latest: HashMap<String, usize> = HashMap::new();
    for (start, end, cue) in cues {
        let text = plain(&cue.event, format);
        if text.is_empty() {
            continue;
        }
        if let Some(shown) = latest.get(&text).and_then(|&index| merged.get_mut(index))
            && start <= shown.1.saturating_add(TOUCHING_GAP)
            && end.saturating_add(TOUCHING_GAP) >= shown.0
        {
            shown.0 = shown.0.min(start);
            shown.1 = shown.1.max(end);
            continue;
        }
        latest.insert(text.clone(), merged.len());
        merged.push((start, end, text));
    }
    merged
}

pub fn render(script: &Script, format: TextFormat, shift: Duration) -> Bytes {
    let mut out = String::new();
    let cues = script
        .cues
        .iter()
        .filter(|cue| cue.end > shift)
        .map(|cue| (cue.start.saturating_sub(shift), cue.end - shift, cue));
    match format {
        TextFormat::Json => {
            let events: Vec<serde_json::Value> = plain_cues(cues, format)
                .into_iter()
                .enumerate()
                .map(|(number, (start, end, text))| {
                    serde_json::json!({
                        "Id": (number + 1).to_string(),
                        "Text": text,
                        "StartPositionTicks": ticks(start),
                        "EndPositionTicks": ticks(end),
                    })
                })
                .collect();
            return Bytes::from(serde_json::json!({ "TrackEvents": events }).to_string());
        }
        TextFormat::Ass => {
            out.push_str(&ass_header(&script.header));
            for (start, end, cue) in cues {
                let (layer, rest) = cue.event.split_once(',').unwrap_or(("0", &cue.event));
                let _ = writeln!(
                    out,
                    "Dialogue: {layer},{},{},{rest}",
                    AssClock(start),
                    AssClock(end)
                );
            }
        }
        TextFormat::Srt | TextFormat::Vtt => {
            let (separator, mut number) = if format == TextFormat::Vtt {
                out.push_str(VTT_HEADER);
                ('.', None)
            } else {
                (',', Some(0_usize))
            };
            for (start, end, text) in plain_cues(cues, format) {
                if let Some(count) = number.as_mut() {
                    *count += 1;
                    let _ = writeln!(out, "{count}");
                }
                let _ = writeln!(
                    out,
                    "{} --> {}\n{text}\n",
                    Clock(start, separator),
                    Clock(end, separator)
                );
            }
        }
    }
    Bytes::from(out)
}

pub fn extract_sup(
    demuxer: &mut Demuxer,
    index: usize,
    cancel: &AtomicBool,
) -> Result<Bytes, Error> {
    let offset = ffi::start_time(demuxer.input()).unwrap_or(0);
    let (parameters, base) = {
        let stream = subtitle_stream(demuxer, index)?;
        if stream.parameters().id() != codec::Id::HDMV_PGS_SUBTITLE {
            return Err(Error::Unsupported("a .sup file of this image subtitle"));
        }
        (stream.parameters(), stream.time_base())
    };
    let sink = Sink::default();
    let io = StreamIo::from_write_with_capacity(sink.clone(), IO_BUFFER_BYTES)?;
    let mut muxer = format::output_to_stream(io, None, Some("sup"))?;
    muxer
        .add_stream(encoder::find(codec::Id::None))?
        .set_parameters(parameters);
    muxer.write_header()?;
    let output_base = muxer
        .stream(0)
        .map(|stream| stream.time_base())
        .ok_or(Error::NoStreams)?;
    let shift = offset.rescale(MICROSECONDS, base);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let mut packet = Packet::empty();
        match packet.read(demuxer.input()) {
            Ok(()) if packet.stream() == index => {
                packet.set_pts(packet.pts().map(|pts| (pts - shift).max(0)));
                packet.set_dts(packet.dts().map(|dts| (dts - shift).max(0)));
                packet.rescale_ts(base, output_base);
                packet.set_stream(0);
                packet.set_position(-1);
                packet.write(&mut muxer)?;
            }
            Ok(()) => {}
            Err(ffmpeg::Error::Eof) => break,
            Err(_) if cancel.load(Ordering::Relaxed) => return Err(Error::Cancelled),
            Err(error) => return Err(Error::from(error)),
        }
    }
    muxer.write_trailer()?;
    drop(muxer);
    Ok(sink.take())
}

pub fn font_extension(attachment: &Attachment) -> Option<&'static str> {
    let named = attachment
        .file_name
        .as_deref()
        .and_then(|name| name.rsplit_once('.'))
        .and_then(|(_, extension)| {
            FONT_EXTENSIONS
                .iter()
                .find(|known| known.eq_ignore_ascii_case(extension))
                .copied()
        });
    named.or_else(|| {
        attachment
            .mime_type
            .as_deref()
            .map(str::to_ascii_lowercase)
            .is_some_and(|mime| FONT_MIME_WORDS.iter().any(|word| mime.contains(word)))
            .then_some(DEFAULT_FONT_EXTENSION)
    })
}

pub fn write_fonts(demuxer: &Demuxer, info: &MediaInfo, directory: &Path) -> Result<usize, Error> {
    fs::create_dir_all(directory)?;
    let mut written = 0;
    for stream in &info.streams {
        let Kind::Attachment(attachment) = &stream.kind else {
            continue;
        };
        let Some(extension) = font_extension(attachment) else {
            continue;
        };
        let Some(data) = demuxer.attachment(stream.index) else {
            continue;
        };
        fs::write(
            directory.join(format!("{}.{extension}", stream.index)),
            data,
        )?;
        written += 1;
    }
    Ok(written)
}
