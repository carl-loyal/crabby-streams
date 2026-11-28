mod decide;
mod error;
mod ffi;
mod hls;
mod info;
mod probe;
mod profile;
mod session;
mod tracks;

#[cfg(test)]
mod choice_tests;
#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod synthetic;
#[cfg(test)]
mod tests;

pub use decide::{
    Allow, AudioCodec, AudioPlan, Decision, Method, Output, Reason, Request, Segments,
    SubtitleDelivery, Unplayable, VideoCodec, VideoEncode, VideoPlan, container_names, decide,
    primary_audio,
};
pub use error::Error;
pub use hls::{Variant, boundaries, master_playlist, media_playlist, variant};
pub use info::{
    Attachment, Audio, Chapter, Dovi, Kind, MediaInfo, Range, StreamInfo, Subtitle, Video,
};
pub use probe::{Demuxer, init, open};
pub use profile::{
    CodecProfile, CodecType, ConditionType, ContainerProfile, Context, DeliveryMethod,
    DeviceProfile, DirectPlayProfile, ProfileCondition, ProfileType, Property, Protocol,
    SubtitleProfile, TranscodingProfile,
};
pub use session::{Segment, Session};
pub use tracks::{Preference, Tracks, default_tracks, same_language};
