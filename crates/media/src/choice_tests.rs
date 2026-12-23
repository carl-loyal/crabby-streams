use std::time::Duration;

use crabby_config::{AnimeAudio, Encoder, Language};

use crate::{
    Allow, Audio, AudioCodec, AudioPlan, CodecType, ConditionType, Context, DeliveryMethod,
    DeviceProfile, Kind, MediaInfo, Method, Preference, ProfileType, Property, Protocol, Range,
    Reason, Request, Segments, StreamInfo, Subtitle, VideoCodec, VideoPlan, decide, default_tracks,
    same_language,
};

pub const BROWSER: &str = r#"{
  "Name": "browser",
  "MaxStreamingBitrate": 120000000,
  "DirectPlayProfiles": [
    {"Container": "mp4,m4v", "Type": "Video", "VideoCodec": "h264,hevc,av1", "AudioCodec": "aac,mp3,opus,flac"},
    {"Container": "webm", "Type": "Video", "VideoCodec": "vp8,vp9,av1", "AudioCodec": "vorbis,opus"}
  ],
  "TranscodingProfiles": [
    {"Container": "mp4", "Type": "Video", "AudioCodec": "aac,ac3,eac3,flac", "VideoCodec": "hevc,h264",
     "Context": "Streaming", "Protocol": "hls", "MaxAudioChannels": "6", "MinSegments": "1",
     "BreakOnNonKeyFrames": true},
    {"Container": "ts", "Type": "Video", "AudioCodec": "aac", "VideoCodec": "h264",
     "Context": "Streaming", "Protocol": "hls", "MaxAudioChannels": "2"}
  ],
  "ContainerProfiles": null,
  "CodecProfiles": [
    {"Type": "VideoAudio", "Codec": "aac", "Conditions": [
      {"Condition": "Equals", "Property": "IsSecondaryAudio", "Value": "false", "IsRequired": false}]},
    {"Type": "VideoAudio", "Conditions": [
      {"Condition": "Equals", "Property": "IsSecondaryAudio", "Value": "false", "IsRequired": false}]},
    {"Type": "Video", "Codec": "h264", "Conditions": [
      {"Condition": "EqualsAny", "Property": "VideoProfile", "Value": "high|main|baseline|constrained baseline"},
      {"Condition": "EqualsAny", "Property": "VideoRangeType", "Value": "SDR"},
      {"Condition": "LessThanEqual", "Property": "VideoLevel", "Value": "52"}]},
    {"Type": "Video", "Codec": "hevc", "Conditions": [
      {"Condition": "EqualsAny", "Property": "VideoProfile", "Value": "main|main 10"},
      {"Condition": "EqualsAny", "Property": "VideoRangeType", "Value": "SDR|HDR10|HLG"},
      {"Condition": "LessThanEqual", "Property": "VideoLevel", "Value": "183"}]}
  ],
  "SubtitleProfiles": [
    {"Format": "vtt", "Method": "External"},
    {"Format": "ass", "Method": "External"},
    {"Format": "ssa", "Method": "External"},
    {"Format": "vtt", "Method": "Hls"}
  ]
}"#;

pub fn browser() -> DeviceProfile {
    serde_json::from_str(BROWSER).expect("a profile")
}

fn stream(index: usize, codec: &str, kind: Kind) -> StreamInfo {
    StreamInfo {
        index,
        codec: codec.to_owned(),
        profile: None,
        language: None,
        title: None,
        default: false,
        forced: false,
        hearing_impaired: false,
        bit_rate: None,
        kind,
    }
}

fn video(codec: &str, profile: &str, height: u32, range: Range) -> StreamInfo {
    StreamInfo {
        profile: Some(profile.to_owned()),
        default: true,
        ..stream(
            0,
            codec,
            Kind::Video(crate::Video {
                width: height * 16 / 9,
                height,
                level: Some(if codec == "hevc" { 153 } else { 41 }),
                bit_depth: Some(if range == Range::Sdr { 8 } else { 10 }),
                pixel_format: None,
                frame_rate: Some(23.976),
                interlaced: false,
                color_transfer: None,
                color_primaries: None,
                color_space: None,
                range,
                dovi: None,
                codec_tag: None,
                anamorphic: Some(false),
            }),
        )
    }
}

fn audio(index: usize, codec: &str, language: &str, channels: u16) -> StreamInfo {
    StreamInfo {
        language: Some(language.to_owned()),
        profile: Some("LC".to_owned()),
        bit_rate: Some(u64::from(channels) * 96_000),
        ..stream(
            index,
            codec,
            Kind::Audio(Audio {
                channels,
                layout: None,
                sample_rate: 48_000,
                bit_depth: None,
            }),
        )
    }
}

fn subtitle(index: usize, codec: &str, language: &str, text: bool) -> StreamInfo {
    StreamInfo {
        language: Some(language.to_owned()),
        ..stream(index, codec, Kind::Subtitle(Subtitle { text, reads: None }))
    }
}

fn media(format: &str, bit_rate: u64, streams: Vec<StreamInfo>) -> MediaInfo {
    MediaInfo {
        format: format.to_owned(),
        duration: Some(Duration::from_secs(1440)),
        bit_rate: Some(bit_rate),
        streams,
        chapters: Vec::new(),
    }
}

const MKV: &str = "matroska,webm";
const TEST_TEXT_READS: u32 = 60;
const MP4: &str = "mov,mp4,m4a,3gp,3g2,mj2";

#[test]
fn profiles_read_as_jellyfin_sends_them() {
    let profile: DeviceProfile = serde_json::from_str(
        r#"{"DirectPlayProfiles": null, "CodecProfiles": [{"Type": "video", "Conditions": [
            {"Condition": "lessthanequal", "Property": "Width", "Value": "1920"},
            {"Condition": "Equals", "Property": "SomethingNew", "Value": "1", "IsRequired": null}]}],
            "TranscodingProfiles": [{"Container": "ts", "Protocol": "HLS", "Type": "Video"}],
            "Unknown": 5}"#,
    )
    .expect("a profile");
    assert!(profile.direct_play_profiles.is_empty());
    let conditions = &profile.codec_profiles[0].conditions;
    assert_eq!(conditions[0].condition, ConditionType::LessThanEqual);
    assert_eq!(conditions[0].property, Property::Width);
    assert!(conditions[0].is_required);
    assert_eq!(conditions[1].property, Property::Other);
    assert!(conditions[1].is_required);
    assert_eq!(
        profile.transcoding_profiles[0].protocol,
        crate::Protocol::Hls
    );
}

#[test]
fn numbers_and_flags_in_text_fields_read_as_jellyfin_reads_them() {
    let profile: DeviceProfile = serde_json::from_str(
        r#"{"Name": null, "MaxStreamingBitrate": 20000000,
            "DirectPlayProfiles": [{"Container": "mp4", "Type": "Video", "VideoCodec": "h264"}],
            "TranscodingProfiles": [{"Container": "ts", "Type": "Video", "VideoCodec": "h264",
                "AudioCodec": "aac", "Context": "Streaming", "Protocol": "hls",
                "MaxAudioChannels": 6, "MinSegments": 1, "BreakOnNonKeyFrames": true}],
            "CodecProfiles": [{"Type": "Video", "Codec": "h264", "Conditions": [
                {"Condition": "LessThanEqual", "Property": "Width", "Value": 3840},
                {"Condition": "Equals", "Property": "IsAnamorphic", "Value": false, "IsRequired": false}]}]}"#,
    )
    .expect("a profile");
    assert_eq!(profile.name, None);
    assert_eq!(
        profile.transcoding_profiles[0]
            .max_audio_channels
            .as_deref(),
        Some("6")
    );
    let conditions = &profile.codec_profiles[0].conditions;
    assert_eq!(conditions[0].value.as_deref(), Some("3840"));
    assert_eq!(conditions[1].value.as_deref(), Some("false"));
    let info = media(
        MKV,
        6_000_000,
        vec![
            video("h264", "High", 1080, Range::Sdr),
            audio(1, "truehd", "eng", 8),
        ],
    );
    let decision = decide(&info, &Request::new(&profile)).expect("playable");
    assert_eq!(decision.method, Method::Transcode);
    let output = decision.output.expect("an output");
    assert_eq!(output.video, VideoPlan::Copy);
    assert!(matches!(
        output.audio,
        Some((
            1,
            AudioPlan::Encode {
                codec: AudioCodec::Aac,
                channels: 6,
                ..
            }
        ))
    ));
}

#[test]
fn enum_numbers_read_as_jellyfin_reads_them() {
    let profile: DeviceProfile = serde_json::from_str(
        r#"{"DirectPlayProfiles": [{"Container": "mp4", "Type": 1, "VideoCodec": "h264"}],
            "TranscodingProfiles": [{"Container": "ts", "Type": "1", "VideoCodec": "h264",
                "AudioCodec": "aac", "Context": 1, "Protocol": 1}],
            "CodecProfiles": [{"Type": 2, "Codec": "aac", "Conditions": [
                {"Condition": 2, "Property": 16, "Value": "1"},
                {"Condition": " 3 ", "Property": 26, "Value": "0"},
                {"Condition": 9, "Property": 15, "Value": "0"}]}],
            "SubtitleProfiles": [{"Format": "srt", "Method": 2}]}"#,
    )
    .expect("a profile");
    assert_eq!(profile.direct_play_profiles[0].kind, ProfileType::Video);
    let transcoding = &profile.transcoding_profiles[0];
    assert_eq!(transcoding.kind, ProfileType::Video);
    assert_eq!(transcoding.context, Context::Static);
    assert_eq!(transcoding.protocol, Protocol::Hls);
    let codec = &profile.codec_profiles[0];
    assert_eq!(codec.kind, CodecType::Audio);
    let read: Vec<_> = codec
        .conditions
        .iter()
        .map(|condition| (condition.condition, condition.property))
        .collect();
    assert_eq!(
        read,
        [
            (ConditionType::LessThanEqual, Property::NumAudioStreams),
            (ConditionType::GreaterThanEqual, Property::VideoRotation),
            (ConditionType::Other, Property::Other),
        ]
    );
    assert_eq!(
        profile.subtitle_profiles[0].method,
        DeliveryMethod::External
    );
    let info = media(
        MP4,
        6_000_000,
        vec![
            video("h264", "High", 1080, Range::Sdr),
            audio(1, "aac", "eng", 2),
        ],
    );
    let decision = decide(&info, &Request::new(&profile)).expect("playable");
    assert_eq!(decision.method, Method::DirectPlay);
}

#[test]
fn keys_in_any_letter_case_read_as_jellyfin_reads_them() {
    let profile: DeviceProfile = serde_json::from_str(
        r#"{"name": "camel", "maxStreamingBitrate": 20000000,
            "directPlayProfiles": [{"container": "webm", "type": "Video", "videoCodec": "vp9"}],
            "TRANSCODINGPROFILES": [{"container": "ts", "type": "Video", "videoCodec": "h264",
                "audioCodec": "aac", "protocol": "hls", "maxAudioChannels": "2"}],
            "codecProfiles": [{"type": "Video", "codec": "h264", "conditions": [
                {"condition": "LessThanEqual", "property": "Width", "value": "1280",
                 "isRequired": false}]}],
            "subtitleProfiles": [{"format": "srt", "method": "External"}]}"#,
    )
    .expect("a profile");
    assert_eq!(profile.name.as_deref(), Some("camel"));
    assert_eq!(profile.max_streaming_bitrate, Some(20_000_000));
    assert_eq!(profile.direct_play_profiles[0].container, "webm");
    let transcoding = &profile.transcoding_profiles[0];
    assert_eq!(transcoding.protocol, Protocol::Hls);
    assert_eq!(transcoding.max_audio_channels.as_deref(), Some("2"));
    let condition = &profile.codec_profiles[0].conditions[0];
    assert_eq!(condition.property, Property::Width);
    assert!(!condition.is_required);
    assert_eq!(
        profile.subtitle_profiles[0].method,
        DeliveryMethod::External
    );
    let info = media(
        MKV,
        6_000_000,
        vec![
            video("h264", "High", 1080, Range::Sdr),
            audio(1, "truehd", "eng", 8),
        ],
    );
    let decision = decide(&info, &Request::new(&profile)).expect("playable");
    assert_eq!(decision.method, Method::Transcode);
    let output = decision.output.expect("an output");
    assert_ne!(output.video, VideoPlan::Copy);
    assert!(matches!(
        output.audio,
        Some((1, AudioPlan::Encode { channels: 2, .. }))
    ));
    let twice: DeviceProfile =
        serde_json::from_str(r#"{"Name": "pascal", "name": "camel"}"#).expect("a profile");
    assert!(twice.name.is_some());
}

#[test]
fn a_compatible_file_plays_directly() {
    let info = media(
        MP4,
        6_000_000,
        vec![
            video("h264", "High", 1080, Range::Sdr),
            audio(1, "aac", "eng", 2),
        ],
    );
    let profile = browser();
    let decision = decide(&info, &Request::new(&profile)).expect("playable");
    assert_eq!(decision.method, Method::DirectPlay);
    assert!(decision.reasons.is_empty());
    assert_eq!(decision.audio, Some(1));
}

#[test]
fn an_unsupported_container_is_remuxed_to_hls() {
    let info = media(
        MKV,
        6_000_000,
        vec![
            video("h264", "High", 1080, Range::Sdr),
            audio(1, "aac", "eng", 2),
        ],
    );
    let profile = browser();
    let decision = decide(&info, &Request::new(&profile)).expect("playable");
    assert_eq!(decision.method, Method::DirectStream);
    assert_eq!(decision.reasons, vec![Reason::ContainerNotSupported]);
    let output = decision.output.expect("an output");
    assert_eq!(output.segments, Segments::Fmp4);
    assert_eq!(output.video, VideoPlan::Copy);
    assert_eq!(output.audio, Some((1, AudioPlan::Copy)));
    assert_eq!(
        output.segment_seconds,
        crabby_config::media::SEGMENT_SECONDS
    );
    assert!(output.break_on_non_key_frames);
}

#[test]
fn dolby_vision_without_a_fallback_is_tone_mapped() {
    let profile = browser();
    for (range, copied) in [
        (Range::Dovi, false),
        (Range::DoviWithEl, false),
        (Range::DoviWithHdr10, true),
        (Range::Hdr10, true),
    ] {
        let info = media(
            MKV,
            20_000_000,
            vec![
                video("hevc", "Main 10", 2160, range),
                audio(1, "eac3", "eng", 6),
            ],
        );
        let request = Request {
            encoder: Encoder::Qsv,
            ..Request::new(&profile)
        };
        let decision = decide(&info, &request).expect("playable");
        let output = decision.output.expect("an output");
        assert_eq!(output.audio, Some((1, AudioPlan::Copy)), "{range:?}");
        match output.video {
            VideoPlan::Copy => assert!(copied, "{range:?}"),
            VideoPlan::Encode(encode) => {
                assert!(!copied, "{range:?}");
                assert!(encode.tone_map);
                assert_eq!(encode.codec, VideoCodec::Hevc);
                assert_eq!((encode.width, encode.height), (3840, 2160));
                assert_eq!(encode.max_level, Some(183));
                assert!(
                    decision
                        .reasons
                        .contains(&Reason::VideoRangeTypeNotSupported)
                );
                assert_eq!(decision.method, Method::Transcode);
            }
        }
    }
}

#[test]
fn a_secondary_audio_track_is_remuxed_but_kept() {
    let info = media(
        MP4,
        6_000_000,
        vec![
            StreamInfo {
                default: true,
                ..audio(1, "aac", "eng", 2)
            },
            video("h264", "High", 1080, Range::Sdr),
            audio(2, "aac", "jpn", 2),
        ],
    );
    let profile = browser();
    let request = Request {
        audio: Some(2),
        ..Request::new(&profile)
    };
    let decision = decide(&info, &request).expect("playable");
    assert_eq!(decision.method, Method::DirectStream);
    assert_eq!(decision.reasons, vec![Reason::SecondaryAudioNotSupported]);
    assert_eq!(
        decision.output.expect("an output").audio,
        Some((2, AudioPlan::Copy))
    );
}

#[test]
fn the_bitrate_limit_lowers_the_resolution() {
    let info = media(
        MKV,
        8_000_000,
        vec![
            video("h264", "High", 1080, Range::Sdr),
            audio(1, "aac", "eng", 2),
        ],
    );
    let profile = browser();
    let request = Request {
        max_bitrate: Some(3_000_000),
        encoder: Encoder::Qsv,
        ..Request::new(&profile)
    };
    let decision = decide(&info, &request).expect("playable");
    assert_eq!(decision.method, Method::Transcode);
    assert!(
        decision
            .reasons
            .contains(&Reason::ContainerBitrateExceedsLimit)
    );
    let output = decision.output.expect("an output");
    let VideoPlan::Encode(encode) = output.video else {
        panic!("the video must be encoded");
    };
    assert_eq!(encode.codec, VideoCodec::Hevc);
    assert_eq!((encode.width, encode.height), (1280, 720));
    assert_eq!(encode.bit_rate, 3_000_000 - 192_000);
    assert!(!encode.tone_map);
}

#[test]
fn surround_audio_is_downmixed_for_the_profile() {
    let info = media(
        MKV,
        6_000_000,
        vec![
            video("h264", "High", 1080, Range::Sdr),
            audio(1, "truehd", "eng", 8),
        ],
    );
    let profile = browser();
    let request = Request {
        max_audio_channels: Some(2),
        ..Request::new(&profile)
    };
    let decision = decide(&info, &request).expect("playable");
    assert_eq!(decision.method, Method::Transcode);
    let output = decision.output.expect("an output");
    assert_eq!(output.video, VideoPlan::Copy);
    assert_eq!(
        output.audio,
        Some((
            1,
            AudioPlan::Encode {
                codec: AudioCodec::Aac,
                channels: 2,
                bit_rate: 192_000,
            }
        ))
    );
    assert!(decision.reasons.contains(&Reason::AudioCodecNotSupported));
}

#[test]
fn an_aac_encode_has_a_standard_channel_count() {
    let mut profile = browser();
    profile.transcoding_profiles[0].max_audio_channels = None;
    for (source, expected) in [(6, 6), (7, 6), (8, 8)] {
        let info = media(
            MKV,
            6_000_000,
            vec![
                video("h264", "High", 1080, Range::Sdr),
                audio(1, "truehd", "eng", source),
            ],
        );
        let decision = decide(&info, &Request::new(&profile)).expect("playable");
        let audio = decision.output.expect("an output").audio;
        assert!(
            matches!(
                audio,
                Some((
                    1,
                    AudioPlan::Encode {
                        codec: AudioCodec::Aac,
                        channels,
                        ..
                    }
                )) if channels == expected
            ),
            "{source} {audio:?}"
        );
    }
}

#[test]
fn an_eac3_encode_has_at_most_six_channels() {
    let info = media(
        MKV,
        6_000_000,
        vec![
            video("h264", "High", 1080, Range::Sdr),
            audio(1, "truehd", "eng", 8),
        ],
    );
    let mut profile = browser();
    profile.transcoding_profiles[0].audio_codec = "eac3".to_owned();
    profile.transcoding_profiles[0].max_audio_channels = None;
    let decision = decide(&info, &Request::new(&profile)).expect("playable");
    assert_eq!(
        decision.output.expect("an output").audio,
        Some((
            1,
            AudioPlan::Encode {
                codec: AudioCodec::Eac3,
                channels: 6,
                bit_rate: 576_000,
            }
        ))
    );
}

#[test]
fn subtitles_are_delivered_or_burned_in() {
    let profile = browser();
    let info = media(
        MP4,
        6_000_000,
        vec![
            video("h264", "High", 1080, Range::Sdr),
            audio(1, "aac", "jpn", 2),
            subtitle(2, "ass", "eng", true),
            subtitle(3, "subrip", "eng", true),
            subtitle(4, "hdmv_pgs_subtitle", "eng", false),
        ],
    );
    let with = |index, burn_in| {
        decide(
            &info,
            &Request {
                subtitle: Some(index),
                burn_in,
                ..Request::new(&profile)
            },
        )
        .expect("playable")
    };
    let styled = with(2, false);
    assert_eq!(styled.method, Method::DirectPlay);
    let delivery = styled.subtitle.expect("a delivery");
    assert_eq!(
        (delivery.method, delivery.format.as_str()),
        (DeliveryMethod::External, "ass")
    );
    let converted = with(3, false).subtitle.expect("a delivery");
    assert_eq!(
        (converted.method, converted.format.as_str()),
        (DeliveryMethod::External, "vtt")
    );
    let image = with(4, false);
    assert_eq!(image.method, Method::Transcode);
    assert_eq!(image.reasons, vec![Reason::SubtitleCodecNotSupported]);
    assert_eq!(
        image.subtitle.expect("a delivery").method,
        DeliveryMethod::Encode
    );
    assert!(matches!(
        image.output.expect("an output").video,
        VideoPlan::Encode(_)
    ));
    let burned = with(2, true);
    assert_eq!(burned.method, Method::Transcode);
    assert_eq!(
        burned.subtitle.expect("a delivery").method,
        DeliveryMethod::Encode
    );
}

#[test]
fn a_profile_without_hls_cannot_transcode() {
    let profile: DeviceProfile = serde_json::from_str(
        r#"{"DirectPlayProfiles": [{"Container": "mp4", "Type": "Video"}],
            "TranscodingProfiles": [{"Container": "mkv", "Type": "Video", "Protocol": "http"}]}"#,
    )
    .expect("a profile");
    let info = media(
        MKV,
        6_000_000,
        vec![
            video("h264", "High", 1080, Range::Sdr),
            audio(1, "aac", "eng", 2),
        ],
    );
    let refused = decide(&info, &Request::new(&profile)).expect_err("unplayable");
    assert_eq!(refused.reasons, vec![Reason::ContainerNotSupported]);
    let negated: DeviceProfile = serde_json::from_str(
        r#"{"DirectPlayProfiles": [{"Container": "-avi,ts", "Type": "Video", "VideoCodec": "-mpeg4"}]}"#,
    )
    .expect("a profile");
    let decision = decide(&info, &Request::new(&negated)).expect("playable");
    assert_eq!(decision.method, Method::DirectPlay);
}

#[test]
fn languages_match_in_both_code_forms() {
    assert!(same_language(Some("ger"), "de"));
    assert!(same_language(Some("deu"), "de"));
    assert!(same_language(Some("en-US"), "en"));
    assert!(same_language(Some("jpn"), "ja"));
    assert!(same_language(Some("fre"), "fra"));
    assert!(!same_language(Some("eng"), "de"));
    assert!(!same_language(None, "en"));
}

fn titled(mut stream: StreamInfo, title: &str) -> StreamInfo {
    stream.title = Some(title.to_owned());
    stream
}

fn anime() -> MediaInfo {
    media(
        MKV,
        6_000_000,
        vec![
            video("hevc", "Main 10", 1080, Range::Sdr),
            StreamInfo {
                default: true,
                ..audio(1, "flac", "eng", 2)
            },
            audio(2, "flac", "jpn", 2),
            StreamInfo {
                forced: true,
                ..titled(subtitle(3, "ass", "eng", true), "Signs & Songs")
            },
            titled(subtitle(4, "ass", "eng", true), "Full Subtitles"),
            subtitle(5, "ass", "ger", true),
        ],
    )
}

#[test]
fn anime_tracks_follow_the_audio_preference() {
    let info = anime();
    let preference = |language, anime_audio| Preference {
        language,
        anime: true,
        anime_audio,
        original_language: Some("ja"),
    };
    let tracks = |language, anime_audio| default_tracks(&info, &preference(language, anime_audio));
    let sub = tracks(Language::En, AnimeAudio::Sub);
    assert_eq!((sub.audio, sub.subtitle), (Some(2), Some(4)));
    let dub = tracks(Language::En, AnimeAudio::Dub);
    assert_eq!((dub.audio, dub.subtitle), (Some(1), Some(3)));
    let german = tracks(Language::De, AnimeAudio::Sub);
    assert_eq!((german.audio, german.subtitle), (Some(2), Some(5)));
    let german_dub = tracks(Language::De, AnimeAudio::Dub);
    assert_eq!((german_dub.audio, german_dub.subtitle), (Some(2), Some(5)));
}

#[test]
fn other_titles_prefer_the_user_language_then_the_original() {
    let info = media(
        MKV,
        6_000_000,
        vec![
            video("h264", "High", 1080, Range::Sdr),
            StreamInfo {
                default: true,
                ..audio(1, "ac3", "fre", 6)
            },
            titled(audio(2, "aac", "ger", 2), "Director Commentary"),
            audio(3, "ac3", "ger", 6),
            subtitle(4, "subrip", "ger", true),
            StreamInfo {
                forced: true,
                ..subtitle(5, "subrip", "ger", true)
            },
            subtitle(6, "subrip", "eng", true),
        ],
    );
    let preference = |language| Preference {
        language,
        anime: false,
        anime_audio: AnimeAudio::Sub,
        original_language: Some("fr"),
    };
    let german = default_tracks(&info, &preference(Language::De));
    assert_eq!((german.audio, german.subtitle), (Some(3), Some(5)));
    let english = default_tracks(&info, &preference(Language::En));
    assert_eq!((english.audio, english.subtitle), (Some(1), Some(6)));
}

#[test]
fn software_encoding_prefers_h264_when_the_client_lists_it() {
    let sources = [("h264", "High", 1080), ("hevc", "Main 10", 2160)];
    for (codec, video_profile, height) in sources {
        let info = media(
            MKV,
            8_000_000,
            vec![
                video(codec, video_profile, height, Range::Sdr),
                audio(1, "aac", "eng", 2),
            ],
        );
        for (listed, encoder, expected) in [
            ("hevc,h264", Encoder::Software, VideoCodec::H264),
            ("h264,hevc", Encoder::Software, VideoCodec::H264),
            ("hevc", Encoder::Software, VideoCodec::Hevc),
            ("hevc,h264", Encoder::Qsv, VideoCodec::Hevc),
            ("h264,hevc", Encoder::Qsv, VideoCodec::H264),
        ] {
            let mut profile = browser();
            for transcoding in &mut profile.transcoding_profiles {
                transcoding.video_codec = listed.to_owned();
            }
            let request = Request {
                max_bitrate: Some(3_000_000),
                encoder,
                ..Request::new(&profile)
            };
            let decision = decide(&info, &request).expect("playable");
            assert_eq!(decision.method, Method::Transcode, "{codec} {listed}");
            let VideoPlan::Encode(encode) = decision.output.expect("an output").video else {
                panic!("the video must be encoded");
            };
            assert_eq!(encode.codec, expected, "{codec} {listed} {encoder:?}");
        }
    }
}

#[test]
fn a_text_subtitle_with_too_many_reads_is_burned_in() {
    let profile = browser();
    let slow = |reads| StreamInfo {
        kind: Kind::Subtitle(Subtitle {
            text: true,
            reads: Some(reads),
        }),
        ..subtitle(2, "ass", "eng", true)
    };
    let info = |reads| {
        media(
            MP4,
            6_000_000,
            vec![
                video("h264", "High", 1080, Range::Sdr),
                audio(1, "aac", "jpn", 2),
                slow(reads),
            ],
        )
    };
    let with = |info: &MediaInfo, max_text_reads| {
        decide(
            info,
            &Request {
                subtitle: Some(2),
                max_text_reads,
                ..Request::new(&profile)
            },
        )
        .expect("playable")
    };
    let many = info(TEST_TEXT_READS + 1);
    let burned = with(&many, Some(TEST_TEXT_READS));
    assert_eq!(burned.method, Method::Transcode);
    assert_eq!(burned.reasons, vec![Reason::SubtitleCodecNotSupported]);
    assert_eq!(
        burned.subtitle.expect("a delivery").method,
        DeliveryMethod::Encode
    );
    let unlimited = with(&many, None);
    assert_eq!(unlimited.method, Method::DirectPlay);
    assert_eq!(
        unlimited.subtitle.expect("a delivery").method,
        DeliveryMethod::External
    );
    let few = with(&info(TEST_TEXT_READS), Some(TEST_TEXT_READS));
    assert_eq!(few.method, Method::DirectPlay);
    assert_eq!(
        few.subtitle.expect("a delivery").method,
        DeliveryMethod::External
    );
}

#[test]
fn a_slow_text_subtitle_stays_external_when_the_client_cannot_transcode() {
    let profile = browser();
    let info = media(
        MP4,
        6_000_000,
        vec![
            video("h264", "High", 1080, Range::Sdr),
            audio(1, "aac", "jpn", 2),
            StreamInfo {
                kind: Kind::Subtitle(Subtitle {
                    text: true,
                    reads: Some(TEST_TEXT_READS + 1),
                }),
                ..subtitle(2, "ass", "eng", true)
            },
        ],
    );
    let decision = decide(
        &info,
        &Request {
            subtitle: Some(2),
            max_text_reads: Some(TEST_TEXT_READS),
            allow: Allow {
                transcode: false,
                ..Allow::default()
            },
            ..Request::new(&profile)
        },
    )
    .expect("playable");
    assert_eq!(decision.method, Method::DirectPlay);
    assert_eq!(
        decision.subtitle.expect("a delivery").method,
        DeliveryMethod::External
    );
}
