use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MediaInfo {
    pub format: String,
    pub duration: Option<Duration>,
    pub bit_rate: Option<u64>,
    pub streams: Vec<StreamInfo>,
    pub chapters: Vec<Chapter>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StreamInfo {
    pub index: usize,
    pub codec: String,
    pub profile: Option<String>,
    pub language: Option<String>,
    pub title: Option<String>,
    pub default: bool,
    pub forced: bool,
    pub hearing_impaired: bool,
    pub bit_rate: Option<u64>,
    pub kind: Kind,
}

impl StreamInfo {
    pub fn picture(&self) -> bool {
        matches!(self.kind, Kind::Video(_))
            && crate::decide::IMAGE_CODECS.contains(&self.codec.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Kind {
    Video(Video),
    Audio(Audio),
    Subtitle(Subtitle),
    Attachment(Attachment),
    Other,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Video {
    pub width: u32,
    pub height: u32,
    pub level: Option<i32>,
    pub bit_depth: Option<u8>,
    pub pixel_format: Option<String>,
    pub frame_rate: Option<f64>,
    pub interlaced: bool,
    pub color_transfer: Option<String>,
    pub color_primaries: Option<String>,
    pub color_space: Option<String>,
    pub range: Range,
    pub dovi: Option<Dovi>,
    pub codec_tag: Option<String>,
    pub anamorphic: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Range {
    Sdr,
    Hdr10,
    Hlg,
    Dovi,
    DoviWithHdr10,
    DoviWithHlg,
    DoviWithSdr,
    DoviWithEl,
}

impl Range {
    pub fn is_hdr(self) -> bool {
        self != Self::Sdr && self != Self::DoviWithSdr
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Sdr => "SDR",
            Self::Hdr10 => "HDR10",
            Self::Hlg => "HLG",
            Self::Dovi => "DOVI",
            Self::DoviWithHdr10 => "DOVIWithHDR10",
            Self::DoviWithHlg => "DOVIWithHLG",
            Self::DoviWithSdr => "DOVIWithSDR",
            Self::DoviWithEl => "DOVIWithEL",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dovi {
    pub profile: u8,
    pub level: u8,
    pub rpu: bool,
    pub enhancement_layer: bool,
    pub base_layer: bool,
    pub compatibility: u8,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Audio {
    pub channels: u16,
    pub layout: Option<String>,
    pub sample_rate: u32,
    pub bit_depth: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subtitle {
    pub text: bool,
    #[serde(default)]
    pub reads: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub file_name: Option<String>,
    pub mime_type: Option<String>,
    pub size: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Chapter {
    pub start: Duration,
    pub end: Duration,
    pub title: Option<String>,
}
