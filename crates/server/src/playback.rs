use std::collections::{HashMap, HashSet};

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use crabby_config::Language;
use crabby_media::{
    Allow, AudioPlan, Decision, DeliveryMethod, DeviceProfile, Kind, MediaInfo, Method, Preference,
    ProfileType, Request, StreamInfo, SubtitleDelivery, Unplayable, VideoPlan, container_names,
    copy_boundaries, decide, default_tracks, same_language,
};
use crabby_meta::ItemKey;
use crabby_pipeline::Upstream;
use serde_json::{Map, Value, json};

use crate::app::{App, Backend, Viewer};
use crate::external::{self, Track};
use crate::items::{self, TICKS_PER_SECOND};
use crate::play::{ASS_CODECS, Choice, Opened, Request as Remembered};
use crate::web;

const MAX_BODY: usize = 256 * 1024;
const NO_STREAM: i64 = -1;
const SESSION_BYTES: usize = 16;
const NO_COMPATIBLE_STREAM: &str = "NoCompatibleStream";
const MAX_SUBTITLE_CHOICES: usize = 32;
const PREFERRED_MP4: &str = "mp4";
const HLS: &str = "hls";
const HTTP: &str = "http";
const FFMPEG_TS: &str = "mpegts";
const UNKNOWN_RANGE: &str = "Unknown";
const NO_SPATIAL_FORMAT: &str = "None";
const TS_CONTAINER: &str = "ts";
const MP4_CONTAINER: &str = "mp4";
const COPY: &str = "copy";

struct Asked {
    profile: DeviceProfile,
    profiled: bool,
    audio: Option<Option<usize>>,
    subtitle: Option<Option<usize>>,
    max_bitrate: Option<u64>,
    max_audio_channels: Option<u16>,
    burn_in: bool,
    allow: Allow,
}

fn field<'a>(body: &'a Value, query: &'a HashMap<String, String>, name: &str) -> Option<Value> {
    if let Some(found) = body
        .as_object()
        .and_then(|object| {
            object
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
        })
        .map(|(_, value)| value)
        .filter(|value| !value.is_null())
    {
        return Some(found.clone());
    }
    query
        .get(&name.to_ascii_lowercase())
        .map(|text| Value::String(text.clone()))
}

fn number(value: Option<Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn flag(value: Option<Value>) -> Option<bool> {
    match value? {
        Value::Bool(flag) => Some(flag),
        Value::String(text) => Some(text.trim().eq_ignore_ascii_case("true")),
        _ => None,
    }
}

fn track(value: Option<Value>) -> Option<Option<usize>> {
    let index = number(value)?;
    Some(if index == NO_STREAM {
        None
    } else {
        usize::try_from(index).ok()
    })
}

fn asked(body: &Value, query: &HashMap<String, String>) -> Asked {
    let profile: Option<DeviceProfile> =
        field(body, query, "DeviceProfile").and_then(|value| match serde_json::from_value(value) {
            Ok(profile) => Some(profile),
            Err(error) => {
                eprintln!(
                    "{}: the device profile cannot be read: {error}",
                    crate::NAME
                );
                None
            }
        });
    let profiled = profile.is_some();
    let profile = profile.unwrap_or_default();
    let get = |name: &str| field(body, query, name);
    let allowed = |name: &str| flag(get(name)).unwrap_or(true);
    Asked {
        profile,
        profiled,
        audio: track(get("AudioStreamIndex")),
        subtitle: track(get("SubtitleStreamIndex")),
        max_bitrate: number(get("MaxStreamingBitrate")).and_then(|value| u64::try_from(value).ok()),
        max_audio_channels: number(get("MaxAudioChannels"))
            .and_then(|value| u16::try_from(value).ok()),
        burn_in: flag(get("AlwaysBurnInSubtitleWhenTranscoding")).unwrap_or(false),
        allow: Allow {
            direct_play: allowed("EnableDirectPlay"),
            direct_stream: allowed("EnableDirectStream"),
            transcode: allowed("EnableTranscoding"),
            video_copy: allowed("AllowVideoStreamCopy"),
            audio_copy: allowed("AllowAudioStreamCopy"),
        },
    }
}

fn session_id() -> Option<String> {
    let mut bytes = [0u8; SESSION_BYTES];
    btls::rand::rand_bytes(&mut bytes).ok()?;
    Some(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn encoded(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

fn container(info: &MediaInfo) -> String {
    let names = container_names(&info.format);
    if names.contains(&PREFERRED_MP4) {
        return PREFERRED_MP4.to_owned();
    }
    match names.first().copied().unwrap_or_default() {
        FFMPEG_TS => TS_CONTAINER.to_owned(),
        name => name.to_owned(),
    }
}

fn int32(value: Option<u64>) -> Option<i32> {
    value.map(|value| i32::try_from(value).unwrap_or(i32::MAX))
}

fn ticks(seconds: f64) -> i64 {
    let ticks = seconds * TICKS_PER_SECOND as f64;
    ticks as i64
}

fn stream_type(stream: &StreamInfo) -> Option<&'static str> {
    match stream.kind {
        Kind::Video(_) if stream.picture() => Some("EmbeddedImage"),
        Kind::Video(_) => Some("Video"),
        Kind::Audio(_) => Some("Audio"),
        Kind::Subtitle(_) => Some("Subtitle"),
        Kind::Attachment(_) | Kind::Other => Some("Data"),
    }
}

fn display_title(stream: &StreamInfo) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(title) = stream.title.as_deref().filter(|title| !title.is_empty()) {
        parts.push(title.to_owned());
    }
    if let Some(language) = stream.language.as_deref() {
        parts.push(language.to_owned());
    }
    parts.push(stream.codec.to_ascii_uppercase());
    if stream.default {
        parts.push("Default".to_owned());
    }
    if stream.forced {
        parts.push("Forced".to_owned());
    }
    parts.join(" - ")
}

struct Links<'a> {
    item: &'a str,
    token: &'a str,
    device: &'a str,
    session: &'a str,
    original: Option<&'a str>,
}

impl Links<'_> {
    fn query(&self) -> String {
        format!(
            "DeviceId={}&PlaySessionId={}&api_key={}",
            encoded(self.device),
            self.session,
            encoded(self.token)
        )
    }
}

fn stream_dto(
    stream: &StreamInfo,
    links: &Links<'_>,
    delivery: Option<&(DeliveryMethod, String)>,
) -> Option<Value> {
    let kind = stream_type(stream)?;
    let original = matches!(stream.kind, Kind::Audio(_))
        && links
            .original
            .is_some_and(|code| same_language(stream.language.as_deref(), code));
    let mut dto = json!({
        "Codec": stream.codec,
        "Language": stream.language,
        "Title": stream.title,
        "DisplayTitle": display_title(stream),
        "IsDefault": stream.default,
        "IsForced": stream.forced,
        "IsHearingImpaired": stream.hearing_impaired,
        "IsOriginal": original,
        "IsExternal": false,
        "IsInterlaced": false,
        "IsTextSubtitleStream": false,
        "SupportsExternalStream": false,
        "VideoRange": UNKNOWN_RANGE,
        "VideoRangeType": UNKNOWN_RANGE,
        "AudioSpatialFormat": NO_SPATIAL_FORMAT,
        "Type": kind,
        "Index": stream.index,
        "BitRate": int32(stream.bit_rate),
        "Profile": stream.profile,
    });
    match &stream.kind {
        Kind::Video(video) => {
            dto["Width"] = json!(video.width);
            dto["Height"] = json!(video.height);
            dto["Level"] = json!(video.level);
            dto["BitDepth"] = json!(video.bit_depth);
            dto["PixelFormat"] = json!(video.pixel_format);
            dto["RealFrameRate"] = json!(video.frame_rate);
            dto["AverageFrameRate"] = json!(video.frame_rate);
            dto["IsInterlaced"] = json!(video.interlaced);
            dto["ColorTransfer"] = json!(video.color_transfer);
            dto["ColorPrimaries"] = json!(video.color_primaries);
            dto["ColorSpace"] = json!(video.color_space);
            dto["VideoRange"] = json!(if video.range.is_hdr() { "HDR" } else { "SDR" });
            dto["VideoRangeType"] = json!(video.range.name());
            dto["IsAnamorphic"] = json!(video.anamorphic);
            dto["CodecTag"] = json!(video.codec_tag);
        }
        Kind::Audio(audio) => {
            dto["Channels"] = json!(audio.channels);
            dto["ChannelLayout"] = json!(audio.layout);
            dto["SampleRate"] = json!(audio.sample_rate);
            dto["BitDepth"] = json!(audio.bit_depth);
        }
        Kind::Subtitle(subtitle) => {
            dto["IsTextSubtitleStream"] = json!(subtitle.text);
            dto["SupportsExternalStream"] = json!(subtitle.text);
            if let Some((method, format)) = delivery {
                dto["DeliveryMethod"] = json!(method.name());
                if *method == DeliveryMethod::External {
                    dto["DeliveryUrl"] = json!(format!(
                        "/Videos/{item}/{item}/Subtitles/{index}/0/Stream.{format}?{query}",
                        item = links.item,
                        index = stream.index,
                        query = links.query(),
                    ));
                    dto["IsExternalUrl"] = json!(false);
                }
            }
        }
        Kind::Attachment(_) | Kind::Other => {}
    }
    Some(dto)
}

fn attachments(info: &MediaInfo, links: &Links<'_>, fonts: Option<&HashSet<usize>>) -> Vec<Value> {
    info.streams
        .iter()
        .filter_map(|stream| {
            let Kind::Attachment(attachment) = &stream.kind else {
                return None;
            };
            if let Some(fonts) = fonts
                && crabby_media::font_extension(attachment).is_some()
                && !fonts.contains(&stream.index)
            {
                return None;
            }
            Some(json!({
                "Codec": stream.codec,
                "Index": stream.index,
                "FileName": attachment.file_name,
                "MimeType": attachment.mime_type,
                "DeliveryUrl": format!(
                    "/Videos/{item}/{item}/Attachments/{index}?{query}",
                    item = links.item,
                    index = stream.index,
                    query = links.query(),
                ),
            }))
        })
        .collect()
}

fn deliveries(
    info: &MediaInfo,
    request: &Request<'_>,
    chosen: &Decision,
) -> HashMap<usize, (DeliveryMethod, String)> {
    let mut found = HashMap::new();
    if let Some(subtitle) = &chosen.subtitle {
        found.insert(subtitle.index, (subtitle.method, subtitle.format.clone()));
    }
    let others = info
        .streams
        .iter()
        .filter(|stream| matches!(stream.kind, Kind::Subtitle(_)))
        .filter(|stream| !found.contains_key(&stream.index))
        .take(MAX_SUBTITLE_CHOICES)
        .map(|stream| stream.index)
        .collect::<Vec<_>>();
    for index in others {
        let mut other = request.clone();
        other.subtitle = Some(index);
        if let Ok(decision) = decide(info, &other)
            && let Some(subtitle) = decision.subtitle
        {
            found.insert(index, (subtitle.method, subtitle.format));
        }
    }
    for (method, _) in found.values_mut() {
        if *method == DeliveryMethod::Hls {
            *method = DeliveryMethod::External;
        }
    }
    found
}

fn preference<'a, M>(opened: &'a Opened<M>, viewer: &Viewer) -> Preference<'a> {
    Preference {
        language: viewer.language,
        anime: opened.anime,
        anime_audio: viewer.anime_audio,
        original_language: opened.original_language.as_deref(),
    }
}

pub fn wants_external<M>(
    opened: &Opened<M>,
    language: Language,
    anime_audio: crabby_config::AnimeAudio,
) -> bool {
    let defaults = default_tracks(
        &opened.info,
        &Preference {
            language,
            anime: opened.anime,
            anime_audio,
            original_language: opened.original_language.as_deref(),
        },
    );
    external::wanted(
        &opened.info,
        defaults.audio,
        defaults.subtitle,
        language,
        opened.original_language.as_deref(),
    )
}

pub fn embedded_fallback<M>(opened: &Opened<M>, viewer: &Viewer) -> Option<usize> {
    let mut readable = opened.info.clone();
    readable
        .streams
        .retain(|stream| !matches!(stream.kind, Kind::Subtitle(_)) || readable_text(stream));
    default_tracks(&readable, &preference(opened, viewer)).subtitle
}

fn readable_text(stream: &StreamInfo) -> bool {
    matches!(&stream.kind, Kind::Subtitle(subtitle) if subtitle.text)
        && !crabby_media::is_forced(stream)
        && !crabby_media::signs_only(stream)
}

fn replaceable(info: &MediaInfo, index: usize) -> bool {
    info.streams
        .iter()
        .any(|stream| stream.index == index && !crabby_media::is_forced(stream))
}

fn whole_file(
    info: &MediaInfo,
    request: &Request<'_>,
    shown: Option<usize>,
    language: Language,
) -> bool {
    let mut probed = request.clone();
    let delivery = match shown {
        Some(index) => {
            probed.subtitle = Some(index);
            decide(info, &probed)
        }
        None => {
            let placeholder = external::placeholder(info, language);
            probed.subtitle = Some(placeholder.index);
            let mut with_placeholder = info.clone();
            with_placeholder.streams.push(placeholder);
            decide(&with_placeholder, &probed)
        }
    };
    delivery
        .ok()
        .and_then(|decision| decision.subtitle)
        .is_some_and(|subtitle| {
            matches!(
                subtitle.method,
                DeliveryMethod::External | DeliveryMethod::Hls
            )
        })
}

fn extracted(info: &MediaInfo, delivery: Option<&SubtitleDelivery>) -> Option<usize> {
    let delivery = delivery.filter(|delivery| {
        matches!(
            delivery.method,
            DeliveryMethod::External | DeliveryMethod::Hls
        )
    })?;
    info.streams
        .iter()
        .any(|stream| {
            stream.index == delivery.index
                && matches!(stream.kind, Kind::Subtitle(subtitle) if subtitle.text)
        })
        .then_some(delivery.index)
}

fn client_script(info: &MediaInfo, delivery: Option<&SubtitleDelivery>) -> Option<usize> {
    let delivery = delivery.filter(|delivery| {
        delivery.method == DeliveryMethod::External
            && ASS_CODECS.contains(&delivery.format.to_ascii_lowercase().as_str())
    })?;
    info.streams
        .iter()
        .any(|stream| stream.index == delivery.index && ASS_CODECS.contains(&stream.codec.as_str()))
        .then_some(delivery.index)
}

fn keyframes_fit<M>(opened: &Opened<M>, decision: &Decision) -> bool {
    let (Some(output), Some(duration)) = (&decision.output, opened.info.duration) else {
        return true;
    };
    if output.video != VideoPlan::Copy {
        return true;
    }
    let length = std::time::Duration::from_secs(u64::from(output.segment_seconds));
    copy_boundaries(duration, length, &opened.keyframes).is_some()
}

fn embedded(info: &MediaInfo) -> HashMap<usize, (DeliveryMethod, String)> {
    info.streams
        .iter()
        .filter(|stream| matches!(stream.kind, Kind::Subtitle(_)))
        .map(|stream| (stream.index, (DeliveryMethod::Embed, stream.codec.clone())))
        .collect()
}

fn chosen(info: &MediaInfo, request: &Request<'_>, profiled: bool) -> Result<Decision, Unplayable> {
    if profiled {
        return decide(info, request);
    }
    let subtitle = request.subtitle.and_then(|index| {
        info.streams
            .iter()
            .find(|stream| stream.index == index && matches!(stream.kind, Kind::Subtitle(_)))
            .map(|stream| SubtitleDelivery {
                index,
                method: DeliveryMethod::Embed,
                format: stream.codec.clone(),
            })
    });
    let audio = request.audio.filter(|index| {
        info.streams
            .iter()
            .any(|stream| stream.index == *index && matches!(stream.kind, Kind::Audio(_)))
    });
    Ok(Decision {
        method: Method::DirectPlay,
        reasons: Vec::new(),
        audio,
        output: None,
        subtitle,
    })
}

fn codec_names(info: &MediaInfo, decision: &Decision) -> (String, String) {
    let Some(output) = &decision.output else {
        return (String::new(), String::new());
    };
    let source = |index: usize| {
        info.streams
            .iter()
            .find(|stream| stream.index == index)
            .map(|stream| stream.codec.clone())
            .unwrap_or_default()
    };
    let video = match &output.video {
        VideoPlan::Copy => info
            .streams
            .iter()
            .find(|stream| matches!(stream.kind, Kind::Video(_)) && !stream.picture())
            .map(|stream| stream.codec.clone())
            .unwrap_or_else(|| COPY.to_owned()),
        VideoPlan::Encode(encode) => encode.codec.name().to_owned(),
    };
    let audio = match output.audio {
        Some((index, AudioPlan::Copy)) => source(index),
        Some((_, AudioPlan::Encode { codec, .. })) => codec.name().to_owned(),
        None => String::new(),
    };
    (video, audio)
}

struct Answer<'a, M> {
    opened: &'a Opened<M>,
    decision: &'a Decision,
    deliveries: &'a HashMap<usize, (DeliveryMethod, String)>,
    item: &'a str,
    token: &'a str,
    device: &'a str,
    session: &'a str,
    transcodable: bool,
    external: Option<&'a Track>,
    fonts: Option<&'a HashSet<usize>>,
}

fn media_source<M: Upstream>(answer: &Answer<'_, M>) -> Value {
    let info = &answer.opened.info;
    let decision = answer.decision;
    let links = Links {
        item: answer.item,
        token: answer.token,
        device: answer.device,
        session: answer.session,
        original: answer.opened.original_language.as_deref(),
    };
    let mut streams: Vec<Value> = info
        .streams
        .iter()
        .filter_map(|stream| stream_dto(stream, &links, answer.deliveries.get(&stream.index)))
        .collect();
    let external_delivery = answer
        .external
        .and_then(|track| answer.deliveries.get(&track.index));
    if let Some(track) = answer.external
        && let Some(mut dto) = stream_dto(
            &external::stream(track, external_delivery.map(|(_, format)| format.as_str())),
            &links,
            external_delivery,
        )
    {
        dto["IsExternal"] = json!(true);
        streams.push(dto);
    }
    let runtime = info.duration.map(|duration| ticks(duration.as_secs_f64()));
    let direct = decision.method == Method::DirectPlay;
    let mut source = json!({
        "Protocol": "File",
        "Id": answer.item,
        "Type": "Default",
        "Container": container(info),
        "Size": answer.opened.upstream.size(),
        "Name": answer.opened.release.title,
        "IsRemote": false,
        "ETag": answer.item,
        "RunTimeTicks": runtime,
        "ReadAtNativeFramerate": false,
        "IgnoreDts": false,
        "IgnoreIndex": false,
        "GenPtsInput": false,
        "SupportsTranscoding": answer.transcodable,
        "SupportsDirectStream": direct,
        "SupportsDirectPlay": direct,
        "IsInfiniteStream": false,
        "UseMostCompatibleTranscodingProfile": false,
        "RequiresOpening": false,
        "RequiresClosing": false,
        "RequiresLooping": false,
        "SupportsProbing": true,
        "VideoType": "VideoFile",
        "MediaStreams": streams,
        "MediaAttachments": attachments(info, &links, answer.fonts),
        "Formats": [],
        "Bitrate": int32(info.bit_rate),
        "RequiredHttpHeaders": {},
        "DefaultAudioStreamIndex": decision.audio,
        "DefaultSubtitleStreamIndex": decision
            .subtitle
            .as_ref()
            .map_or(NO_STREAM, |subtitle| i64::try_from(subtitle.index).unwrap_or(NO_STREAM)),
        "HasSegments": true,
        "TranscodingSubProtocol": HTTP,
    });
    if let Some(output) = &decision.output {
        let (video, audio) = codec_names(info, decision);
        let segment = match output.segments {
            crabby_media::Segments::Ts => TS_CONTAINER,
            crabby_media::Segments::Fmp4 => MP4_CONTAINER,
        };
        let reasons: Vec<&str> = decision
            .reasons
            .iter()
            .map(|reason| reason.name())
            .collect();
        source["TranscodingUrl"] = json!(format!(
            "/videos/{item}/master.m3u8?DeviceId={device}&MediaSourceId={item}&PlaySessionId={session}&api_key={token}&VideoCodec={video}&AudioCodec={audio}&SegmentContainer={segment}&TranscodeReasons={reasons}",
            item = answer.item,
            device = encoded(answer.device),
            session = answer.session,
            token = encoded(answer.token),
            reasons = encoded(&reasons.join(",")),
        ));
        source["TranscodingSubProtocol"] = json!(HLS);
        source["TranscodingContainer"] = json!(segment);
    }
    source
}

fn failure(code: &str) -> Response {
    Json(json!({
        "MediaSources": [],
        "PlaySessionId": Value::Null,
        "ErrorCode": code,
    }))
    .into_response()
}

pub async fn playback_info<B: Backend>(
    State(app): State<App<B>>,
    viewer: Viewer,
    Path(id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Some(key) =
        items::key(&id).filter(|key| matches!(key, ItemKey::Movie(_) | ItemKey::Episode { .. }))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let body = match axum::body::to_bytes(body, MAX_BODY).await {
        Ok(body) => body,
        Err(error) => return crate::listen::body_status(&error).into_response(),
    };
    let body: Value = if body.is_empty() {
        Value::Object(Map::new())
    } else {
        match serde_json::from_slice(&body) {
            Ok(value) => value,
            Err(_) => return StatusCode::BAD_REQUEST.into_response(),
        }
    };
    let now = web::now();
    if !crate::stream::visible(&app, &viewer, key, now).await {
        return StatusCode::NOT_FOUND.into_response();
    }
    let query = web::query(&uri);
    let asked = asked(&body, &query);
    if !asked.profiled && !asked.allow.direct_play {
        return failure(NO_COMPATIBLE_STREAM);
    }
    let transcodable = asked.allow.transcode
        && (!asked.profiled
            || asked
                .profile
                .transcoding_profiles
                .iter()
                .any(|profile| profile.kind == ProfileType::Video));
    let external_formats = external::formats(&asked.profile, asked.profiled);
    let saved = external_formats
        .as_ref()
        .and_then(|_| app.play.saved_release(key, viewer.taste(), now))
        .filter(|identity| app.subtitles.has_saved(key, viewer.language, identity));
    let begin = || {
        external_formats
            .as_ref()
            .and_then(|_| app.subtitles.begin(&app.meta, key, viewer.language, now))
    };
    let mut search = saved.is_none().then(begin).flatten();
    let opened = match app.play.start(&app.meta, key, viewer.taste(), now).await {
        Ok(opened) => opened,
        Err(error) => {
            eprintln!("{}: the item cannot be played: {error}", crate::NAME);
            return failure(NO_COMPATIBLE_STREAM);
        }
    };
    let saved_used = saved.as_ref() == Some(&opened.release.identity);
    if saved.is_some() && !saved_used {
        search = begin();
    }
    let external = external_formats.is_some() && (search.is_some() || saved_used);
    let defaults = default_tracks(&opened.info, &preference(&opened, &viewer));
    let mut request = Request::new(&asked.profile);
    request.audio = asked.audio.unwrap_or(defaults.audio);
    request.max_bitrate = asked.max_bitrate.or(asked.profile.max_streaming_bitrate);
    request.max_audio_channels = asked.max_audio_channels;
    request.burn_in = asked.burn_in;
    request.allow = asked.allow;
    request.encoder = crabby_media::usable_encoder();
    let wanted = external::wanted(
        &opened.info,
        request.audio,
        defaults.subtitle,
        viewer.language,
        opened.original_language.as_deref(),
    );
    let replaced = defaults
        .subtitle
        .filter(|index| replaceable(&opened.info, *index));
    let reads_whole = |shown| whole_file(&opened.info, &request, shown, viewer.language);
    let whole_file = asked.profiled
        && asked.subtitle.is_none()
        && external
        && if wanted {
            reads_whole(None)
                || defaults
                    .subtitle
                    .is_some_and(|index| reads_whole(Some(index)))
        } else {
            replaced.is_some_and(|index| reads_whole(Some(index)))
        };
    let external_asked = asked
        .subtitle
        .flatten()
        .is_some_and(|index| index == external::index(&opened.info));
    let wait = if whole_file || external_asked {
        external::Wait::Search
    } else {
        external::Wait::Playback
    };
    let track = app
        .subtitles
        .track((external, search), &opened, viewer.language, wait, now)
        .await;
    let preferred = match &track {
        Some(track) if wanted || whole_file => Some(track.index),
        _ => defaults.subtitle,
    };
    request.subtitle = match asked.subtitle {
        Some(_) if external_asked => match &track {
            Some(track) => Some(track.index),
            None => embedded_fallback(&opened, &viewer),
        },
        Some(chosen) => chosen,
        None => preferred,
    };
    let external_choice = request
        .subtitle
        .filter(|index| *index == external::index(&opened.info));
    if external_choice.is_some() {
        request.subtitle = None;
    }
    request.max_text_reads = Some(crate::play::MAX_TEXT_READS);
    let decision = chosen(&opened.info, &request, asked.profiled).and_then(|decision| {
        if keyframes_fit(&opened, &decision) {
            return Ok(decision);
        }
        request.allow.video_copy = false;
        chosen(&opened.info, &request, asked.profiled)
    });
    let mut decision = match decision {
        Ok(decision) => decision,
        Err(unplayable) => {
            let reasons: Vec<&str> = unplayable
                .reasons
                .iter()
                .map(|reason| reason.name())
                .collect();
            eprintln!(
                "{}: no stream fits the client: {}",
                crate::NAME,
                reasons.join(",")
            );
            return failure(NO_COMPATIBLE_STREAM);
        }
    };
    if let Some(index) = extracted(&opened.info, decision.subtitle.as_ref()) {
        app.play.prepare_script(&opened, index);
    }
    let styled_external =
        track
            .as_ref()
            .zip(external_formats.as_ref())
            .is_some_and(|(track, formats)| {
                ASS_CODECS.contains(&formats.for_track(track).to_ascii_lowercase().as_str())
            });
    let fonts = match client_script(&opened.info, decision.subtitle.as_ref()) {
        Some(index) if !styled_external => app.play.used_fonts(&opened, index).await,
        _ => None,
    };
    let mut deliveries = if asked.profiled {
        deliveries(&opened.info, &request, &decision)
    } else {
        embedded(&opened.info)
    };
    if let (Some(track), Some(formats)) = (&track, external_formats) {
        let format = formats.for_track(track);
        if external_choice == Some(track.index) {
            decision.subtitle = Some(SubtitleDelivery {
                index: track.index,
                method: DeliveryMethod::External,
                format: format.clone(),
            });
        }
        deliveries.insert(track.index, (DeliveryMethod::External, format));
    }
    let Some(session) = session_id() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let (authorization, token) = web::token(&headers, &uri);
    let token = token.unwrap_or_default();
    let item = items::id(key);
    let source = media_source(&Answer {
        opened: &opened,
        decision: &decision,
        deliveries: &deliveries,
        item: &item,
        token: &token,
        device: &authorization.client.device_id,
        session: &session,
        transcodable,
        external: track.as_ref(),
        fonts: fonts.as_ref(),
    });
    let (audio, max_bitrate) = (request.audio, request.max_bitrate);
    let subtitle = request.subtitle;
    let choice = Choice {
        allow: request.allow,
        burn_in: request.burn_in,
        max_audio_channels: request.max_audio_channels,
        language: viewer.language,
        anime_audio: viewer.anime_audio,
    };
    app.play.remember(Remembered {
        id: session.clone(),
        user: viewer.user.id,
        opened,
        decision,
        profile: asked.profile,
        audio,
        subtitle,
        max_bitrate,
        choice,
    });
    Json(json!({
        "MediaSources": [source],
        "PlaySessionId": session,
    }))
    .into_response()
}
