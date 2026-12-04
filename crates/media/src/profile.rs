use std::fmt;

use serde::de::value::{MapDeserializer, SeqDeserializer};
use serde::de::{Error, IntoDeserializer, Unexpected, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

macro_rules! names {
    ($name:ident { $first:ident = $first_number:literal $(, $variant:ident = $number:literal)* $(,)? }) => {
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        pub enum $name {
            #[default]
            $first,
            $($variant,)*
            Other,
        }

        impl $name {
            pub fn parse(text: &str) -> Self {
                [Self::$first $(, Self::$variant)*]
                    .into_iter()
                    .find(|value| value.name().eq_ignore_ascii_case(text))
                    .or_else(|| text.trim().parse().ok().map(Self::numbered))
                    .unwrap_or(Self::Other)
            }

            pub const fn numbered(number: i64) -> Self {
                match number {
                    $first_number => Self::$first,
                    $($number => Self::$variant,)*
                    _ => Self::Other,
                }
            }

            pub const fn name(self) -> &'static str {
                match self {
                    Self::$first => stringify!($first),
                    $(Self::$variant => stringify!($variant),)*
                    Self::Other => "Other",
                }
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let text = text(deserializer)?;
                Ok(text.map_or_else(Self::default, |text| Self::parse(&text)))
            }
        }
    };
}

names!(ProfileType {
    Audio = 0,
    Video = 1,
    Photo = 2,
    Subtitle = 3,
    Lyric = 4,
});
names!(CodecType {
    Video = 0,
    VideoAudio = 1,
    Audio = 2,
});
names!(Protocol { Http = 0, Hls = 1 });
names!(Context {
    Streaming = 0,
    Static = 1,
});
names!(DeliveryMethod {
    Encode = 0,
    Embed = 1,
    External = 2,
    Hls = 3,
    Drop = 4,
});
names!(ConditionType {
    Equals = 0,
    NotEquals = 1,
    LessThanEqual = 2,
    GreaterThanEqual = 3,
    EqualsAny = 4,
});
names!(Property {
    AudioChannels = 0,
    AudioBitrate = 1,
    AudioProfile = 2,
    Width = 3,
    Height = 4,
    Has64BitOffsets = 5,
    PacketLength = 6,
    VideoBitDepth = 7,
    VideoBitrate = 8,
    VideoFramerate = 9,
    VideoLevel = 10,
    VideoProfile = 11,
    VideoTimestamp = 12,
    IsAnamorphic = 13,
    RefFrames = 14,
    NumAudioStreams = 16,
    NumVideoStreams = 17,
    IsSecondaryAudio = 18,
    VideoCodecTag = 19,
    IsAvc = 20,
    IsInterlaced = 21,
    AudioSampleRate = 22,
    AudioBitDepth = 23,
    VideoRangeType = 24,
    NumStreams = 25,
    VideoRotation = 26,
});

fn nullable<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Option::<T>::deserialize(deserializer).map(Option::unwrap_or_default)
}

struct Lenient;

impl<'de> Visitor<'de> for Lenient {
    type Value = Option<u64>;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a number or a text with a number")
    }

    fn visit_u64<E: Error>(self, value: u64) -> Result<Self::Value, E> {
        Ok(Some(value))
    }

    fn visit_i64<E: Error>(self, value: i64) -> Result<Self::Value, E> {
        Ok(u64::try_from(value).ok())
    }

    fn visit_f64<E: Error>(self, value: f64) -> Result<Self::Value, E> {
        Ok((value.is_finite() && value >= 0.0).then_some(value as u64))
    }

    fn visit_str<E: Error>(self, value: &str) -> Result<Self::Value, E> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        trimmed
            .parse()
            .map(Some)
            .map_err(|_| E::invalid_value(Unexpected::Str(value), &self))
    }

    fn visit_unit<E: Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_none<E: Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

struct Text;

impl<'de> Visitor<'de> for Text {
    type Value = Option<String>;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a text, a number or a boolean")
    }

    fn visit_str<E: Error>(self, value: &str) -> Result<Self::Value, E> {
        Ok(Some(value.to_owned()))
    }

    fn visit_string<E: Error>(self, value: String) -> Result<Self::Value, E> {
        Ok(Some(value))
    }

    fn visit_u64<E: Error>(self, value: u64) -> Result<Self::Value, E> {
        Ok(Some(value.to_string()))
    }

    fn visit_i64<E: Error>(self, value: i64) -> Result<Self::Value, E> {
        Ok(Some(value.to_string()))
    }

    fn visit_f64<E: Error>(self, value: f64) -> Result<Self::Value, E> {
        Ok(Some(value.to_string()))
    }

    fn visit_bool<E: Error>(self, value: bool) -> Result<Self::Value, E> {
        Ok(Some(value.to_string()))
    }

    fn visit_unit<E: Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_none<E: Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

fn text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    deserializer.deserialize_any(Text)
}

fn text_or_empty<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    text(deserializer).map(Option::unwrap_or_default)
}

fn amount<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    deserializer.deserialize_any(Lenient)
}

fn small<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    amount(deserializer).map(|value| {
        value
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or(0)
    })
}

fn required<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    Option::<bool>::deserialize(deserializer).map(|value| value.unwrap_or(true))
}

struct AnyCase(Value);

impl IntoDeserializer<'_, serde_json::Error> for AnyCase {
    type Deserializer = Self;

    fn into_deserializer(self) -> Self {
        self
    }
}

fn field_name(fields: &[&str], key: String) -> String {
    fields
        .iter()
        .find(|field| field.eq_ignore_ascii_case(&key))
        .map_or(key, |field| (*field).to_owned())
}

impl<'de> Deserializer<'de> for AnyCase {
    type Error = serde_json::Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_struct("", &[], visitor)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.0 {
            Value::Null => visitor.visit_none(),
            value => visitor.visit_some(Self(value)),
        }
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        match self.0 {
            Value::Array(items) => {
                visitor.visit_seq(SeqDeserializer::new(items.into_iter().map(Self)))
            }
            Value::Object(entries) => {
                let entries: Map<String, Value> = entries
                    .into_iter()
                    .map(|(key, value)| (field_name(fields, key), value))
                    .collect();
                visitor.visit_map(MapDeserializer::new(
                    entries.into_iter().map(|(key, value)| (key, Self(value))),
                ))
            }
            value => value.deserialize_any(visitor),
        }
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf
        unit unit_struct newtype_struct seq tuple tuple_struct map enum identifier ignored_any
    }
}

impl<'de> Deserialize<'de> for DeviceProfile {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Self::deserialize(AnyCase(value)).map_err(D::Error::custom)
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(remote = "Self", rename_all = "PascalCase", default)]
pub struct DeviceProfile {
    #[serde(deserialize_with = "text")]
    pub name: Option<String>,
    #[serde(deserialize_with = "amount")]
    pub max_streaming_bitrate: Option<u64>,
    #[serde(deserialize_with = "nullable")]
    pub direct_play_profiles: Vec<DirectPlayProfile>,
    #[serde(deserialize_with = "nullable")]
    pub transcoding_profiles: Vec<TranscodingProfile>,
    #[serde(deserialize_with = "nullable")]
    pub container_profiles: Vec<ContainerProfile>,
    #[serde(deserialize_with = "nullable")]
    pub codec_profiles: Vec<CodecProfile>,
    #[serde(deserialize_with = "nullable")]
    pub subtitle_profiles: Vec<SubtitleProfile>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct DirectPlayProfile {
    #[serde(deserialize_with = "text_or_empty")]
    pub container: String,
    #[serde(deserialize_with = "text")]
    pub audio_codec: Option<String>,
    #[serde(deserialize_with = "text")]
    pub video_codec: Option<String>,
    #[serde(rename = "Type")]
    pub kind: ProfileType,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct TranscodingProfile {
    #[serde(deserialize_with = "text_or_empty")]
    pub container: String,
    #[serde(rename = "Type")]
    pub kind: ProfileType,
    #[serde(deserialize_with = "text_or_empty")]
    pub video_codec: String,
    #[serde(deserialize_with = "text_or_empty")]
    pub audio_codec: String,
    pub protocol: Protocol,
    pub context: Context,
    #[serde(deserialize_with = "nullable")]
    pub enable_subtitles_in_manifest: bool,
    #[serde(deserialize_with = "text")]
    pub max_audio_channels: Option<String>,
    #[serde(deserialize_with = "small")]
    pub min_segments: u32,
    #[serde(deserialize_with = "small")]
    pub segment_length: u32,
    pub break_on_non_key_frames: Option<bool>,
    #[serde(deserialize_with = "nullable")]
    pub conditions: Vec<ProfileCondition>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ContainerProfile {
    #[serde(rename = "Type")]
    pub kind: ProfileType,
    #[serde(deserialize_with = "nullable")]
    pub conditions: Vec<ProfileCondition>,
    #[serde(deserialize_with = "text")]
    pub container: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct CodecProfile {
    #[serde(rename = "Type")]
    pub kind: CodecType,
    #[serde(deserialize_with = "nullable")]
    pub conditions: Vec<ProfileCondition>,
    #[serde(deserialize_with = "nullable")]
    pub apply_conditions: Vec<ProfileCondition>,
    #[serde(deserialize_with = "text")]
    pub codec: Option<String>,
    #[serde(deserialize_with = "text")]
    pub container: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ProfileCondition {
    pub condition: ConditionType,
    pub property: Property,
    #[serde(deserialize_with = "text")]
    pub value: Option<String>,
    #[serde(deserialize_with = "required")]
    pub is_required: bool,
}

impl Default for ProfileCondition {
    fn default() -> Self {
        Self {
            condition: ConditionType::default(),
            property: Property::default(),
            value: None,
            is_required: true,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct SubtitleProfile {
    #[serde(deserialize_with = "text")]
    pub format: Option<String>,
    pub method: DeliveryMethod,
    #[serde(deserialize_with = "text")]
    pub language: Option<String>,
    #[serde(deserialize_with = "text")]
    pub container: Option<String>,
}

pub fn listed<'a>(list: Option<&str>, mut names: impl Iterator<Item = &'a str>) -> bool {
    let list = list.unwrap_or_default().trim();
    let (negated, list) = list
        .strip_prefix('-')
        .map_or((false, list), |rest| (true, rest));
    let items = || {
        list.split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
    };
    if items().next().is_none() {
        return true;
    }
    let found = names.any(|name| items().any(|item| item.eq_ignore_ascii_case(name)));
    found != negated
}
