use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ffmpeg::util::mathematics::Rescale;
use ffmpeg::{Packet, Rational, codec, decoder, format, frame};
use ffmpeg_next as ffmpeg;

use crate::ffi::{self, Bitmap, Piece};
use crate::info::{Kind, MediaInfo};
use crate::subtitle::{Script, TextFormat, TextReader, render, write_fonts};
use crate::{Demuxer, Error};

const MICROSECONDS: Rational = Rational(1, 1_000_000);
const MICROSECONDS_PER_MILLISECOND: i64 = 1000;
const MICROSECONDS_PER_SECOND: i64 = 1_000_000;
const TEXT_SLACK_SECONDS: i64 = 2;
const COVER_SLACK: i64 = MICROSECONDS_PER_SECOND;
const IMAGE_LOOKAHEAD: i64 = 2 * MICROSECONDS_PER_SECOND;
const OPEN_END: u32 = u32::MAX;
const SCRIPT_FILE: &str = "subtitle.ass";
const FONTS_DIRECTORY: &str = "fonts";
const RGBA_BYTES: usize = 4;
const PALETTE_ENTRY_BYTES: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Burn {
    pub stream: usize,
    pub directory: PathBuf,
}

pub(crate) enum Layer<'a> {
    Text { script: &'a str, fonts: &'a str },
    Image { width: u32, height: u32 },
}

pub(crate) struct TextOverlay {
    reader: TextReader,
    content: Script,
    script: String,
    fonts: String,
    built: usize,
    cover: i64,
    lookahead: i64,
}

struct Event {
    start: i64,
    end: Option<i64>,
    canvas: Option<frame::Video>,
}

pub(crate) struct ImageOverlay {
    decoder: decoder::Subtitle,
    decoded: ffi::Decoded,
    base: Rational,
    offset: i64,
    width: u32,
    height: u32,
    events: VecDeque<Event>,
    current: Option<frame::Video>,
    until: Option<i64>,
    clear: frame::Video,
}

pub(crate) enum Overlay {
    Text(TextOverlay),
    Image(ImageOverlay),
}

fn filter_path(path: &Path) -> Result<String, Error> {
    let text = path
        .to_str()
        .filter(|text| {
            !text.is_empty()
                && text
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte))
        })
        .ok_or(Error::Unsupported(
            "a subtitle directory with special characters",
        ))?;
    Ok(text.to_owned())
}

fn blank(width: u32, height: u32) -> frame::Video {
    let mut canvas = frame::Video::new(format::Pixel::RGBA, width, height);
    canvas.data_mut(0).fill(0);
    canvas
}

fn paint(canvas: &mut frame::Video, bitmap: &Bitmap<'_>) {
    let width = canvas.width() as usize;
    let height = canvas.height() as usize;
    let stride = canvas.stride(0);
    let data = canvas.data_mut(0);
    for row in 0..bitmap.height {
        let y = bitmap.y + row;
        if y >= height {
            break;
        }
        for column in 0..bitmap.width {
            let x = bitmap.x + column;
            if x >= width {
                break;
            }
            let index = usize::from(bitmap.indices[row * bitmap.stride + column]);
            let Some(entry) = bitmap
                .palette
                .get(index * PALETTE_ENTRY_BYTES..(index + 1) * PALETTE_ENTRY_BYTES)
                .and_then(|entry| <[u8; PALETTE_ENTRY_BYTES]>::try_from(entry).ok())
            else {
                continue;
            };
            let [blue, green, red, alpha] = u32::from_ne_bytes(entry).to_le_bytes();
            let at = y * stride + x * RGBA_BYTES;
            data[at..at + RGBA_BYTES].copy_from_slice(&[red, green, blue, alpha]);
        }
    }
}

impl TextOverlay {
    pub(crate) fn write(&mut self) -> Result<(), Error> {
        fs::write(
            &self.script,
            render(&self.content, TextFormat::Ass, Duration::ZERO),
        )?;
        self.built = self.content.cues.len();
        Ok(())
    }

    pub(crate) fn needs_build(&mut self, at: i64, position: i64) -> bool {
        if at <= self.cover {
            return false;
        }
        self.cover = position.saturating_sub(COVER_SLACK).max(at);
        self.content.cues.len() != self.built
    }
}

impl ImageOverlay {
    fn read(&mut self, packet: &Packet) -> Result<(), Error> {
        let Some(pts) = packet.pts() else {
            return Ok(());
        };
        if !ffi::decode_subtitle(&mut self.decoder, packet, &mut self.decoded).unwrap_or(false) {
            return Ok(());
        }
        let at = pts.rescale(self.base, MICROSECONDS) - self.offset;
        let start = at + i64::from(self.decoded.start()) * MICROSECONDS_PER_MILLISECOND;
        let hidden = self.decoded.end();
        let end = if packet.duration() > 0 {
            Some(at + packet.duration().rescale(self.base, MICROSECONDS))
        } else if hidden > self.decoded.start() && hidden != OPEN_END {
            Some(at + i64::from(hidden) * MICROSECONDS_PER_MILLISECOND)
        } else {
            None
        };
        let mut canvas = None;
        for piece in self.decoded.pieces() {
            if let Piece::Bitmap(bitmap) = piece {
                let target = canvas.get_or_insert_with(|| blank(self.width, self.height));
                paint(target, &bitmap);
            }
        }
        self.events.push_back(Event { start, end, canvas });
        Ok(())
    }

    pub(crate) fn heartbeat(&mut self, at: i64, pts: Option<i64>) -> &frame::Video {
        while self.events.front().is_some_and(|event| event.start <= at) {
            if let Some(event) = self.events.pop_front() {
                self.current = event.canvas;
                self.until = event.end;
            }
        }
        if self.until.is_some_and(|end| end <= at) {
            self.current = None;
            self.until = None;
        }
        let frame = self.current.as_mut().unwrap_or(&mut self.clear);
        frame.set_pts(pts);
        frame
    }
}

impl Overlay {
    pub(crate) fn open(
        demuxer: &mut Demuxer,
        info: &MediaInfo,
        burn: &Burn,
        offset: i64,
        video_size: (u32, u32),
        segment_seconds: u32,
    ) -> Result<Self, Error> {
        let Some(Kind::Subtitle(kind)) = info
            .streams
            .iter()
            .find(|stream| stream.index == burn.stream)
            .map(|stream| &stream.kind)
        else {
            return Err(Error::Unsupported(
                "a burn-in of a stream that is not a subtitle",
            ));
        };
        if kind.text {
            let fonts = burn.directory.join(FONTS_DIRECTORY);
            let script = burn.directory.join(SCRIPT_FILE);
            let fonts_text = filter_path(&fonts)?;
            let script_text = filter_path(&script)?;
            write_fonts(demuxer, info, &fonts)?;
            let stream = demuxer
                .input()
                .stream(burn.stream)
                .ok_or(Error::NoStreams)?;
            let reader = TextReader::open(&stream, offset)?;
            let header = reader.header();
            let mut text = TextOverlay {
                reader,
                content: Script {
                    header,
                    cues: Vec::new(),
                },
                script: script_text,
                fonts: fonts_text,
                built: 0,
                cover: i64::MIN,
                lookahead: (i64::from(segment_seconds) + TEXT_SLACK_SECONDS)
                    * MICROSECONDS_PER_SECOND,
            };
            text.write()?;
            return Ok(Self::Text(text));
        }
        let stream = demuxer
            .input()
            .stream(burn.stream)
            .ok_or(Error::NoStreams)?;
        let base = stream.time_base();
        let context = codec::context::Context::from_parameters(stream.parameters())?;
        let decoder = context.decoder().subtitle()?;
        let (width, height) = ffi::subtitle_size(&decoder).unwrap_or(video_size);
        Ok(Self::Image(ImageOverlay {
            decoder,
            decoded: ffi::Decoded::default(),
            base,
            offset,
            width,
            height,
            events: VecDeque::new(),
            current: None,
            until: None,
            clear: blank(width, height),
        }))
    }

    pub(crate) fn read(&mut self, packet: &Packet) -> Result<(), Error> {
        match self {
            Self::Text(text) => text.reader.read(packet, &mut text.content.cues),
            Self::Image(image) => image.read(packet),
        }
    }

    pub(crate) fn layer(&self) -> Layer<'_> {
        match self {
            Self::Text(text) => Layer::Text {
                script: &text.script,
                fonts: &text.fonts,
            },
            Self::Image(image) => Layer::Image {
                width: image.width,
                height: image.height,
            },
        }
    }

    pub(crate) const fn lookahead(&self) -> i64 {
        match self {
            Self::Text(text) => text.lookahead,
            Self::Image(_) => IMAGE_LOOKAHEAD,
        }
    }
}
