mod decide;
mod error;
mod ffi;
mod info;
mod probe;
mod profile;
mod tracks;

#[cfg(test)]
mod choice_tests;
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
pub use info::{
    Attachment, Audio, Chapter, Dovi, Kind, MediaInfo, Range, StreamInfo, Subtitle, Video,
};
pub use probe::{Demuxer, init, open};
pub use profile::{
    CodecProfile, CodecType, ConditionType, ContainerProfile, Context, DeliveryMethod,
    DeviceProfile, DirectPlayProfile, ProfileCondition, ProfileType, Property, Protocol,
    SubtitleProfile, TranscodingProfile,
};
pub use tracks::{Preference, Tracks, default_tracks, same_language};
