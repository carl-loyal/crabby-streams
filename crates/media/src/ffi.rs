#![allow(unsafe_code)]

use std::ffi::{CStr, c_char};
use std::mem::size_of;

use ffmpeg_next::ffi as sys;
use ffmpeg_next::format::context::{Input, Output};
use ffmpeg_next::format::stream::Stream;
use ffmpeg_next::util::color::{Primaries, Space, TransferCharacteristic};

use crate::info::Dovi;

const UNKNOWN: i32 = -99;
const LAYOUT_NAME_BYTES: usize = 64;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DoviRecord {
    version_major: u8,
    version_minor: u8,
    profile: u8,
    level: u8,
    rpu_present: u8,
    enhancement_layer_present: u8,
    base_layer_present: u8,
    compatibility: u8,
    compression: u8,
}

pub struct Details {
    pub profile: Option<String>,
    pub level: Option<i32>,
    pub width: u32,
    pub height: u32,
    pub pixel_format: Option<String>,
    pub bit_depth: Option<u8>,
    pub raw_bits: Option<u8>,
    pub interlaced: bool,
    pub transfer: TransferCharacteristic,
    pub primaries: Primaries,
    pub space: Space,
    pub channels: u16,
    pub layout: Option<String>,
    pub sample_rate: u32,
    pub dovi: Option<Dovi>,
    pub extradata_size: usize,
    pub tag: Option<String>,
    pub anamorphic: Option<bool>,
}

fn tag(code: u32) -> Option<String> {
    let bytes = code.to_le_bytes();
    bytes
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || *byte == b' ')
        .then(|| String::from_utf8_lossy(&bytes).trim_end().to_owned())
        .filter(|tag| !tag.is_empty())
}

fn anamorphic(ratio: sys::AVRational) -> Option<bool> {
    (ratio.num > 0 && ratio.den > 0).then_some(ratio.num != ratio.den)
}

fn text(pointer: *const c_char) -> Option<String> {
    if pointer.is_null() {
        return None;
    }
    let value = unsafe { CStr::from_ptr(pointer) };
    value.to_str().ok().map(str::to_owned)
}

fn pixel_format(value: i32) -> Option<sys::AVPixelFormat> {
    let known = 0..sys::AVPixelFormat::AV_PIX_FMT_NB as i32;
    known
        .contains(&value)
        .then(|| unsafe { std::mem::transmute::<i32, sys::AVPixelFormat>(value) })
}

fn parameters<'a>(stream: &'a Stream<'a>) -> &'a sys::AVCodecParameters {
    unsafe { &*(*stream.as_ptr()).codecpar }
}

fn profile_name(parameters: &sys::AVCodecParameters) -> Option<String> {
    if parameters.profile == UNKNOWN {
        return None;
    }
    text(unsafe { sys::avcodec_profile_name(parameters.codec_id, parameters.profile) })
}

fn bit_depth(pixel: sys::AVPixelFormat) -> Option<u8> {
    let descriptor = unsafe { sys::av_pix_fmt_desc_get(pixel) };
    if descriptor.is_null() {
        return None;
    }
    u8::try_from(unsafe { (*descriptor).comp[0].depth }).ok()
}

pub fn details(stream: &Stream) -> Details {
    let parameters = parameters(stream);
    let pixel = pixel_format(parameters.format);
    let progressive = matches!(
        parameters.field_order,
        sys::AVFieldOrder::AV_FIELD_PROGRESSIVE | sys::AVFieldOrder::AV_FIELD_UNKNOWN
    );
    Details {
        profile: profile_name(parameters),
        level: (parameters.level != UNKNOWN).then_some(parameters.level),
        width: u32::try_from(parameters.width).unwrap_or(0),
        height: u32::try_from(parameters.height).unwrap_or(0),
        pixel_format: pixel.and_then(|pixel| text(unsafe { sys::av_get_pix_fmt_name(pixel) })),
        bit_depth: pixel.and_then(bit_depth),
        raw_bits: u8::try_from(parameters.bits_per_raw_sample)
            .ok()
            .filter(|bits| *bits > 0),
        interlaced: !progressive,
        transfer: TransferCharacteristic::from(parameters.color_trc),
        primaries: Primaries::from(parameters.color_primaries),
        space: Space::from(parameters.color_space),
        channels: u16::try_from(parameters.ch_layout.nb_channels).unwrap_or(0),
        layout: layout(&parameters.ch_layout),
        sample_rate: u32::try_from(parameters.sample_rate).unwrap_or(0),
        dovi: dovi(parameters),
        extradata_size: usize::try_from(parameters.extradata_size).unwrap_or(0),
        tag: tag(parameters.codec_tag),
        anamorphic: anamorphic(parameters.sample_aspect_ratio),
    }
}

fn layout(layout: &sys::AVChannelLayout) -> Option<String> {
    if layout.nb_channels <= 0 {
        return None;
    }
    let mut buffer = [0 as c_char; LAYOUT_NAME_BYTES];
    let written =
        unsafe { sys::av_channel_layout_describe(layout, buffer.as_mut_ptr(), buffer.len()) };
    if written <= 0 {
        return None;
    }
    text(buffer.as_ptr())
}

fn dovi(parameters: &sys::AVCodecParameters) -> Option<Dovi> {
    let entry = unsafe {
        sys::av_packet_side_data_get(
            parameters.coded_side_data,
            parameters.nb_coded_side_data,
            sys::AVPacketSideDataType::AV_PKT_DATA_DOVI_CONF,
        )
    };
    if entry.is_null() {
        return None;
    }
    let entry = unsafe { &*entry };
    if entry.data.is_null() || entry.size < size_of::<DoviRecord>() {
        return None;
    }
    let record = unsafe { entry.data.cast::<DoviRecord>().read_unaligned() };
    Some(Dovi {
        profile: record.profile,
        level: record.level,
        rpu: record.rpu_present != 0,
        enhancement_layer: record.enhancement_layer_present != 0,
        base_layer: record.base_layer_present != 0,
        compatibility: record.compatibility,
    })
}

pub fn extradata<'a>(stream: &'a Stream<'a>) -> &'a [u8] {
    let parameters = parameters(stream);
    let Ok(size) = usize::try_from(parameters.extradata_size) else {
        return &[];
    };
    if parameters.extradata.is_null() || size == 0 {
        return &[];
    }
    unsafe { std::slice::from_raw_parts(parameters.extradata, size) }
}

pub fn keyframes(stream: &Stream) -> Vec<i64> {
    let pointer = unsafe { stream.as_ptr() }.cast_mut();
    let count = unsafe { sys::avformat_index_get_entries_count(pointer) };
    (0..count)
        .filter_map(|index| {
            let entry = unsafe { sys::avformat_index_get_entry(pointer, index).as_ref() }?;
            (entry.flags() & sys::AVINDEX_KEYFRAME != 0).then_some(entry.timestamp)
        })
        .collect()
}

pub fn start_time(input: &Input) -> Option<i64> {
    let start = unsafe { (*input.as_ptr()).start_time };
    (start != sys::AV_NOPTS_VALUE).then_some(start)
}

pub fn flush(output: &mut Output) -> Result<(), ffmpeg_next::Error> {
    let context = unsafe { output.as_mut_ptr() };
    let result = unsafe { sys::av_write_frame(context, std::ptr::null_mut()) };
    if result < 0 {
        return Err(ffmpeg_next::Error::from(result));
    }
    unsafe {
        let io = (*context).pb;
        if !io.is_null() {
            sys::avio_flush(io);
        }
    }
    Ok(())
}

pub fn resend_headers(output: &mut Output) {
    unsafe {
        let context = output.as_mut_ptr();
        let private = (*context).priv_data;
        if !private.is_null() {
            sys::av_opt_set(
                private,
                c"mpegts_flags".as_ptr(),
                c"+resend_headers".as_ptr(),
                0,
            );
        }
    }
}

pub fn set_codec_tag(output: &mut Output, index: usize, tag: [u8; 4]) {
    unsafe {
        let context = output.as_mut_ptr();
        let count = usize::try_from((*context).nb_streams).unwrap_or(0);
        if index < count {
            let stream = *(*context).streams.add(index);
            (*(*stream).codecpar).codec_tag = u32::from_le_bytes(tag);
        }
    }
}

#[cfg(test)]
pub mod testing {
    use super::*;
    use ffmpeg_next::format::stream::StreamMut;

    pub fn set_disposition(stream: &mut StreamMut<'_>, flags: i32) {
        unsafe { (*stream.as_mut_ptr()).disposition = flags };
    }

    pub fn set_extradata(stream: &mut StreamMut<'_>, data: &[u8]) {
        let padding = usize::try_from(sys::AV_INPUT_BUFFER_PADDING_SIZE).expect("a padding");
        unsafe {
            let parameters = &mut *(*stream.as_mut_ptr()).codecpar;
            let copy = sys::av_mallocz(data.len() + padding).cast::<u8>();
            assert!(!copy.is_null());
            std::ptr::copy_nonoverlapping(data.as_ptr(), copy, data.len());
            parameters.extradata = copy;
            parameters.extradata_size = i32::try_from(data.len()).expect("a small extradata");
        }
    }

    pub fn add_dovi(stream: &mut StreamMut<'_>, dovi: Dovi) {
        let record = DoviRecord {
            version_major: 1,
            profile: dovi.profile,
            level: dovi.level,
            rpu_present: u8::from(dovi.rpu),
            enhancement_layer_present: u8::from(dovi.enhancement_layer),
            base_layer_present: u8::from(dovi.base_layer),
            compatibility: dovi.compatibility,
            ..DoviRecord::default()
        };
        unsafe {
            let parameters = &mut *(*stream.as_mut_ptr()).codecpar;
            let entry = sys::av_packet_side_data_new(
                &mut parameters.coded_side_data,
                &mut parameters.nb_coded_side_data,
                sys::AVPacketSideDataType::AV_PKT_DATA_DOVI_CONF,
                size_of::<DoviRecord>(),
                0,
            );
            assert!(!entry.is_null());
            (*entry).data.cast::<DoviRecord>().write_unaligned(record);
        }
    }
}
