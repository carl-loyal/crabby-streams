mod align;
mod decide;
mod error;
mod ffi;
mod fonts;
mod hls;
mod indexed;
mod info;
mod marks;
mod overlay;
mod prime;
mod probe;
mod profile;
mod session;
mod subtitle;
mod tracks;

#[cfg(test)]
mod choice_tests;
#[cfg(test)]
mod fonts_tests;
#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod subtitle_tests;
#[cfg(test)]
mod synthetic;
#[cfg(test)]
mod tests;

pub use align::{Alignment, alignment, shifted};
pub use decide::{
    Allow, AudioCodec, AudioPlan, Decision, Method, Output, Reason, Request, Segments,
    SubtitleDelivery, Unplayable, VideoCodec, VideoEncode, VideoPlan, container_names, decide,
    primary_audio,
};
pub use error::Error;
pub use fonts::{FontNames, attached_fonts, font_names, script_fonts, used_fonts};
pub use hls::{Variant, boundaries, copy_boundaries, master_playlist, media_playlist, variant};
pub use indexed::{Fetch, Indexed, read_text_indexed};
pub use info::{
    Attachment, Audio, Chapter, Dovi, Kind, MediaInfo, Range, StreamInfo, Subtitle, Video,
};
pub use marks::{MediaSegment, SegmentType, chapter_segments, tidy};
pub use overlay::Burn;
pub use probe::{Demuxer, init, open, open_header};
pub use profile::{
    CodecProfile, CodecType, ConditionType, ContainerProfile, Context, DeliveryMethod,
    DeviceProfile, DirectPlayProfile, ProfileCondition, ProfileType, Property, Protocol,
    SubtitleProfile, TranscodingProfile,
};
pub use session::{Hardware, Plan, Segment, Session, hardware, session_encoder, usable_encoder};
pub use subtitle::{
    Cue, Script, TextFormat, extract_sup, font_extension, read_subtitle_text, read_text, render,
    write_fonts,
};
pub use tracks::{Preference, Tracks, default_tracks, is_forced, same_language, signs_only};
