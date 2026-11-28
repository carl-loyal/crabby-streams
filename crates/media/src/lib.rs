mod error;
mod ffi;
mod info;
mod probe;

#[cfg(test)]
mod synthetic;
#[cfg(test)]
mod tests;

pub use error::Error;
pub use info::{
    Attachment, Audio, Chapter, Dovi, Kind, MediaInfo, Range, StreamInfo, Subtitle, Video,
};
pub use probe::{Demuxer, init, open};
