#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_int};
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ffmpeg_next::Dictionary;
use ffmpeg_next::Packet;
use ffmpeg_next::decoder;
use ffmpeg_next::encoder;
use ffmpeg_next::ffi as sys;
use ffmpeg_next::filter;
use ffmpeg_next::format::context::{Input, Output, StreamIo};
use ffmpeg_next::format::stream::Stream;
use ffmpeg_next::frame;
use ffmpeg_next::packet::Ref;
use ffmpeg_next::util::color::{Primaries, Space, TransferCharacteristic};
use ffmpeg_next::util::interrupt;

use crate::info::Dovi;

const UNKNOWN: i32 = -99;

unsafe extern "C" {
    fn av_ac3_parse_header(
        data: *const u8,
        size: usize,
        bitstream_id: *mut u8,
        frame_size: *mut u16,
    ) -> c_int;
}

pub struct DolbyFrame {
    pub bitstream_id: u8,
    pub size: usize,
}

pub fn dolby_frame(data: &[u8]) -> Option<DolbyFrame> {
    let mut bitstream_id = 0;
    let mut size = 0;
    let parsed = unsafe {
        av_ac3_parse_header(
            data.as_ptr(),
            data.len(),
            &raw mut bitstream_id,
            &raw mut size,
        )
    };
    let size = usize::from(size);
    (parsed == 0 && size > 0 && size <= data.len()).then_some(DolbyFrame { bitstream_id, size })
}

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
    let needed = unsafe { sys::av_channel_layout_describe(layout, std::ptr::null_mut(), 0) };
    let mut buffer = vec![0 as c_char; usize::try_from(needed).ok()?];
    let written =
        unsafe { sys::av_channel_layout_describe(layout, buffer.as_mut_ptr(), buffer.len()) };
    if written <= 0 || written > needed {
        return None;
    }
    text(buffer.as_ptr())
}

pub fn use_one_thread(graph: &mut filter::Graph) {
    unsafe { (*graph.as_mut_ptr()).nb_threads = 1 };
}

pub struct AudioFormat {
    sample: i32,
    rate: i32,
    layout: sys::AVChannelLayout,
}

unsafe impl Send for AudioFormat {}

impl AudioFormat {
    pub fn of(frame: &frame::Audio) -> Result<Self, ffmpeg_next::Error> {
        let source = unsafe { &*frame.as_ptr() };
        let mut format = Self {
            sample: source.format,
            rate: source.sample_rate,
            layout: unsafe { std::mem::zeroed() },
        };
        let copied = unsafe { sys::av_channel_layout_copy(&mut format.layout, &source.ch_layout) };
        if copied < 0 {
            return Err(ffmpeg_next::Error::from(copied));
        }
        Ok(format)
    }

    pub fn matches(&self, frame: &frame::Audio) -> bool {
        let frame = unsafe { &*frame.as_ptr() };
        self.sample == frame.format
            && self.rate == frame.sample_rate
            && unsafe { sys::av_channel_layout_compare(&self.layout, &frame.ch_layout) } == 0
    }

    pub fn layout(&self) -> Option<String> {
        layout(&self.layout)
    }
}

impl Drop for AudioFormat {
    fn drop(&mut self) {
        unsafe { sys::av_channel_layout_uninit(&mut self.layout) }
    }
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

pub fn video_delay(stream: &Stream) -> i64 {
    i64::from(parameters(stream).video_delay.max(0))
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

pub fn keyframes(stream: &Stream) -> (Vec<(i64, i64)>, Option<i64>) {
    let pointer = unsafe { stream.as_ptr() }.cast_mut();
    let count = unsafe { sys::avformat_index_get_entries_count(pointer) };
    let mut earliest = None;
    let mut frames = Vec::new();
    for index in 0..count {
        let Some(entry) = (unsafe { sys::avformat_index_get_entry(pointer, index).as_ref() })
        else {
            continue;
        };
        earliest = Some(earliest.map_or(entry.timestamp, |seen: i64| seen.min(entry.timestamp)));
        if entry.flags() & sys::AVINDEX_KEYFRAME != 0 {
            frames.push((entry.timestamp, entry.pos));
        }
    }
    (frames, earliest)
}

pub fn index_positions(stream: &Stream) -> Vec<u64> {
    let pointer = unsafe { stream.as_ptr() }.cast_mut();
    let count = unsafe { sys::avformat_index_get_entries_count(pointer) };
    (0..count)
        .filter_map(|index| unsafe { sys::avformat_index_get_entry(pointer, index).as_ref() })
        .filter_map(|entry| u64::try_from(entry.pos).ok())
        .collect()
}

pub fn start_time(input: &Input) -> Option<i64> {
    let start = unsafe { (*input.as_ptr()).start_time };
    (start != sys::AV_NOPTS_VALUE).then_some(start)
}

pub fn open_input(
    mut io: StreamIo,
    options: Dictionary,
    cancel: Arc<AtomicBool>,
) -> Result<Input, ffmpeg_next::Error> {
    let cancelled = || cancel.load(Ordering::Relaxed);
    if cancelled() {
        return Err(ffmpeg_next::Error::Exit);
    }
    let polled = Arc::clone(&cancel);
    let interrupt = interrupt::new(Box::new(move || polled.load(Ordering::Relaxed)));
    let mut context = unsafe { sys::avformat_alloc_context() };
    if context.is_null() {
        return Err(ffmpeg_next::Error::Other { errno: sys::ENOMEM });
    }
    unsafe {
        (*context).interrupt_callback = interrupt.interrupt;
        (*context).pb = io.as_mut_ptr();
        (*context).flags |= sys::AVFMT_FLAG_CUSTOM_IO;
    }
    let mut options = unsafe { options.disown() };
    let opened = unsafe {
        sys::avformat_open_input(
            &raw mut context,
            std::ptr::null(),
            std::ptr::null(),
            &raw mut options,
        )
    };
    drop(unsafe { Dictionary::own(options) });
    if opened != 0 {
        return Err(if cancelled() {
            ffmpeg_next::Error::Exit
        } else {
            ffmpeg_next::Error::from(opened)
        });
    }
    let unknown = unknown_attachments(context);
    for parameters in &unknown {
        unsafe { (**parameters).codec_id = sys::AVCodecID::AV_CODEC_ID_BIN_DATA };
    }
    let detached = detach_attachment_data(context);
    let found = unsafe { sys::avformat_find_stream_info(context, std::ptr::null_mut()) };
    restore_attachment_data(&detached);
    for parameters in &unknown {
        unsafe { (**parameters).codec_id = sys::AVCodecID::AV_CODEC_ID_NONE };
    }
    if found < 0 || cancelled() {
        unsafe { sys::avformat_close_input(&raw mut context) };
        return Err(if cancelled() {
            ffmpeg_next::Error::Exit
        } else {
            ffmpeg_next::Error::from(found)
        });
    }
    Ok(unsafe { Input::wrap_with_custom_io_and_interrupt(context, io, interrupt.guard) })
}

struct Detached {
    parameters: *mut sys::AVCodecParameters,
    data: *mut u8,
    size: i32,
}

fn attachment_parameters(context: *mut sys::AVFormatContext) -> Vec<*mut sys::AVCodecParameters> {
    let count = usize::try_from(unsafe { (*context).nb_streams }).unwrap_or(0);
    if count == 0 {
        return Vec::new();
    }
    let streams = unsafe { std::slice::from_raw_parts((*context).streams, count) };
    streams
        .iter()
        .map(|stream| unsafe { (**stream).codecpar })
        .filter(|parameters| unsafe {
            (**parameters).codec_type == sys::AVMediaType::AVMEDIA_TYPE_ATTACHMENT
        })
        .collect()
}

fn detach_attachment_data(context: *mut sys::AVFormatContext) -> Vec<Detached> {
    attachment_parameters(context)
        .into_iter()
        .filter(|parameters| unsafe { !(**parameters).extradata.is_null() })
        .map(|parameters| unsafe {
            let detached = Detached {
                parameters,
                data: (*parameters).extradata,
                size: (*parameters).extradata_size,
            };
            (*parameters).extradata = std::ptr::null_mut();
            (*parameters).extradata_size = 0;
            detached
        })
        .collect()
}

fn restore_attachment_data(detached: &[Detached]) {
    for entry in detached {
        unsafe {
            let parameters = entry.parameters;
            if !(*parameters).extradata.is_null() {
                sys::av_freep((&raw mut (*parameters).extradata).cast());
            }
            (*parameters).extradata = entry.data;
            (*parameters).extradata_size = entry.size;
        }
    }
}

fn unknown_attachments(context: *mut sys::AVFormatContext) -> Vec<*mut sys::AVCodecParameters> {
    attachment_parameters(context)
        .into_iter()
        .filter(|parameters| unsafe { (**parameters).codec_id == sys::AVCodecID::AV_CODEC_ID_NONE })
        .collect()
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

pub fn use_render_node(
    video: &mut encoder::video::Video,
    node: &str,
) -> Result<(), ffmpeg_next::Error> {
    let path = CString::new(node).map_err(|_| ffmpeg_next::Error::InvalidData)?;
    let mut device = std::ptr::null_mut();
    let result = unsafe {
        sys::av_hwdevice_ctx_create(
            &mut device,
            sys::AVHWDeviceType::AV_HWDEVICE_TYPE_QSV,
            path.as_ptr(),
            std::ptr::null_mut(),
            0,
        )
    };
    if result < 0 {
        return Err(ffmpeg_next::Error::from(result));
    }
    unsafe {
        let context = video.as_mut_ptr();
        sys::av_buffer_unref(&mut (*context).hw_device_ctx);
        (*context).hw_device_ctx = device;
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

pub fn expect_time_jump(output: &mut Output) {
    unsafe {
        let private = (*output.as_mut_ptr()).priv_data;
        if !private.is_null() {
            sys::av_opt_set(private, c"movflags".as_ptr(), c"+frag_discont".as_ptr(), 0);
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

pub struct Decoded(sys::AVSubtitle);

unsafe impl Send for Decoded {}

impl Default for Decoded {
    fn default() -> Self {
        Self(unsafe { std::mem::zeroed() })
    }
}

impl Drop for Decoded {
    fn drop(&mut self) {
        unsafe { sys::avsubtitle_free(&mut self.0) }
    }
}

pub struct Bitmap<'a> {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    pub indices: &'a [u8],
    pub palette: &'a [u8],
}

pub enum Piece<'a> {
    Ass(&'a str),
    Text(&'a str),
    Bitmap(Bitmap<'a>),
}

const PALETTE_ENTRY_BYTES: usize = 4;
const PALETTE_ENTRIES: usize = 256;

fn borrowed_text<'a>(pointer: *const c_char) -> Option<&'a str> {
    if pointer.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(pointer) }.to_str().ok()
}

fn bitmap(rect: &sys::AVSubtitleRect) -> Option<Bitmap<'_>> {
    let width = usize::try_from(rect.w).ok().filter(|width| *width > 0)?;
    let height = usize::try_from(rect.h).ok().filter(|height| *height > 0)?;
    let stride = usize::try_from(rect.linesize[0])
        .ok()
        .filter(|stride| *stride >= width)?;
    let colors = usize::try_from(rect.nb_colors).ok()?.min(PALETTE_ENTRIES);
    if rect.data[0].is_null() || rect.data[1].is_null() {
        return None;
    }
    let length = stride.checked_mul(height - 1)?.checked_add(width)?;
    Some(Bitmap {
        x: usize::try_from(rect.x).ok()?,
        y: usize::try_from(rect.y).ok()?,
        width,
        height,
        stride,
        indices: unsafe { std::slice::from_raw_parts(rect.data[0], length) },
        palette: unsafe { std::slice::from_raw_parts(rect.data[1], colors * PALETTE_ENTRY_BYTES) },
    })
}

impl Decoded {
    pub const fn start(&self) -> u32 {
        self.0.start_display_time
    }

    pub const fn end(&self) -> u32 {
        self.0.end_display_time
    }

    pub fn pieces(&self) -> Vec<Piece<'_>> {
        let count = usize::try_from(self.0.num_rects).unwrap_or(0);
        if self.0.rects.is_null() {
            return Vec::new();
        }
        (0..count)
            .filter_map(|index| {
                let rect = unsafe { (*self.0.rects.add(index)).as_ref() }?;
                match rect.type_ {
                    sys::AVSubtitleType::SUBTITLE_ASS => borrowed_text(rect.ass).map(Piece::Ass),
                    sys::AVSubtitleType::SUBTITLE_TEXT => borrowed_text(rect.text).map(Piece::Text),
                    sys::AVSubtitleType::SUBTITLE_BITMAP => bitmap(rect).map(Piece::Bitmap),
                    sys::AVSubtitleType::SUBTITLE_NONE => None,
                }
            })
            .collect()
    }
}

pub fn decode_subtitle(
    decoder: &mut decoder::Subtitle,
    packet: &Packet,
    out: &mut Decoded,
) -> Result<bool, ffmpeg_next::Error> {
    unsafe { sys::avsubtitle_free(&mut out.0) };
    let mut got = 0;
    let result = unsafe {
        sys::avcodec_decode_subtitle2(
            decoder.as_mut_ptr(),
            &mut out.0,
            &mut got,
            packet.as_ptr().cast_mut(),
        )
    };
    if result < 0 {
        return Err(ffmpeg_next::Error::from(result));
    }
    Ok(got != 0)
}

pub fn subtitle_header(decoder: &decoder::Subtitle) -> String {
    let context = unsafe { &*decoder.as_ptr() };
    let Ok(size) = usize::try_from(context.subtitle_header_size) else {
        return String::new();
    };
    if context.subtitle_header.is_null() || size == 0 {
        return String::new();
    }
    let bytes = unsafe { std::slice::from_raw_parts(context.subtitle_header, size) };
    String::from_utf8_lossy(bytes).into_owned()
}

pub fn subtitle_size(decoder: &decoder::Subtitle) -> Option<(u32, u32)> {
    let context = unsafe { &*decoder.as_ptr() };
    let width = u32::try_from(context.width)
        .ok()
        .filter(|width| *width > 0)?;
    let height = u32::try_from(context.height)
        .ok()
        .filter(|height| *height > 0)?;
    Some((width, height))
}

#[cfg(test)]
pub mod testing {
    use super::*;
    use ffmpeg_next::ChannelLayout;
    use ffmpeg_next::format::stream::StreamMut;

    pub fn joined_layout(layouts: &[ChannelLayout]) -> ChannelLayout {
        let mask = layouts.iter().fold(0, |mask, layout| mask | layout.bits());
        let mut joined = ChannelLayout::STEREO;
        joined.0.nb_channels = i32::try_from(mask.count_ones()).expect("a count");
        joined.0.u.mask = mask;
        joined
    }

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

    pub fn dvd_subtitle(size: (i32, i32), area: [i32; 4]) -> (Vec<u8>, Vec<u8>) {
        const COLORS: i32 = 4;
        const OPAQUE_WHITE: u32 = 0xFFFF_FFFF;
        const PACKET_BYTES: usize = 64 * 1024;
        let [x, y, width, height] = area;
        unsafe {
            let codec = sys::avcodec_find_encoder(sys::AVCodecID::AV_CODEC_ID_DVD_SUBTITLE);
            assert!(!codec.is_null(), "a DVD subtitle encoder");
            let mut context = sys::avcodec_alloc_context3(codec);
            (*context).width = size.0;
            (*context).height = size.1;
            (*context).time_base = sys::AVRational { num: 1, den: 1000 };
            assert!(sys::avcodec_open2(context, codec, std::ptr::null_mut()) >= 0);
            let rect =
                sys::av_mallocz(size_of::<sys::AVSubtitleRect>()).cast::<sys::AVSubtitleRect>();
            (*rect).type_ = sys::AVSubtitleType::SUBTITLE_BITMAP;
            (*rect).x = x;
            (*rect).y = y;
            (*rect).w = width;
            (*rect).h = height;
            (*rect).nb_colors = COLORS;
            let pixels = usize::try_from(width * height).expect("a size");
            let indices = sys::av_malloc(pixels).cast::<u8>();
            std::ptr::write_bytes(indices, 1, pixels);
            (*rect).data[0] = indices;
            (*rect).linesize[0] = width;
            let palette =
                sys::av_mallocz(usize::try_from(COLORS).expect("a count") * size_of::<u32>())
                    .cast::<u32>();
            *palette.add(1) = OPAQUE_WHITE;
            (*rect).data[1] = palette.cast();
            let mut subtitle: sys::AVSubtitle = std::mem::zeroed();
            subtitle.num_rects = 1;
            subtitle.rects = sys::av_malloc(size_of::<*mut sys::AVSubtitleRect>()).cast();
            *subtitle.rects = rect;
            let mut buffer = vec![0u8; PACKET_BYTES];
            let written = sys::avcodec_encode_subtitle(
                context,
                buffer.as_mut_ptr(),
                i32::try_from(buffer.len()).expect("a length"),
                &subtitle,
            );
            assert!(written > 0, "an encoded DVD subtitle");
            buffer.truncate(usize::try_from(written).expect("a length"));
            let extradata = std::slice::from_raw_parts(
                (*context).extradata,
                usize::try_from((*context).extradata_size).expect("a size"),
            )
            .to_vec();
            sys::avsubtitle_free(&mut subtitle);
            sys::avcodec_free_context(&mut context);
            (extradata, buffer)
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
