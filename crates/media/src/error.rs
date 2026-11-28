use std::fmt;

use ffmpeg_next as ffmpeg;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Ffmpeg(String),
    Cancelled,
    NoStreams,
    NoEncoder(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ffmpeg(reason) => write!(formatter, "FFmpeg failed: {reason}"),
            Self::Cancelled => formatter.write_str("the media work was stopped"),
            Self::NoStreams => formatter.write_str("the media has no streams"),
            Self::NoEncoder(name) => write!(formatter, "the encoder {name} is not available"),
        }
    }
}

impl std::error::Error for Error {}

impl From<ffmpeg::Error> for Error {
    fn from(error: ffmpeg::Error) -> Self {
        match error {
            ffmpeg::Error::Exit => Self::Cancelled,
            error => Self::Ffmpeg(error.to_string()),
        }
    }
}
