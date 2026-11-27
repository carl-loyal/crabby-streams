use crate::Flavor;
use crate::pattern::Pattern;
use crate::pattern::bounded;
use crate::text::{contains_ignore_case, last_extension, path_extension};
use crate::{radarr, sonarr};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Quality {
    Unknown,
    Workprint,
    Cam,
    Telesync,
    Telecine,
    Dvdscr,
    Regional,
    Sdtv,
    Dvd,
    Dvdr,
    Hdtv720p,
    Hdtv1080p,
    Hdtv2160p,
    Webdl480p,
    Webdl720p,
    Webdl1080p,
    Webdl2160p,
    Webrip480p,
    Webrip720p,
    Webrip1080p,
    Webrip2160p,
    Bluray480p,
    Bluray576p,
    Bluray720p,
    Bluray1080p,
    Bluray2160p,
    Remux1080p,
    Remux2160p,
    Brdisk,
    RawHd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Source {
    Unknown,
    Cam,
    Telesync,
    Telecine,
    Workprint,
    Dvd,
    Television,
    WebDl,
    WebRip,
    Bluray,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Modifier {
    None,
    Regional,
    Screener,
    RawHd,
    BrDisk,
    Remux,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Resolution {
    Unknown = 0,
    R360p = 360,
    R480p = 480,
    R540p = 540,
    R576p = 576,
    R720p = 720,
    R1080p = 1080,
    R2160p = 2160,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Detection {
    Unknown,
    Name,
    Extension,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Definition {
    pub quality: Quality,
    pub id: i32,
    pub name: &'static str,
    pub source: Source,
    pub resolution: u32,
    pub modifier: Modifier,
}

const fn define(
    quality: Quality,
    id: i32,
    name: &'static str,
    source: Source,
    resolution: u32,
    modifier: Modifier,
) -> Definition {
    Definition {
        quality,
        id,
        name,
        source,
        resolution,
        modifier,
    }
}

use Modifier as M;
use Quality as Q;
use Source as S;

pub const MOVIE_QUALITIES: [Definition; 30] = [
    define(Q::Unknown, 0, "Unknown", S::Unknown, 0, M::None),
    define(Q::Workprint, 24, "WORKPRINT", S::Workprint, 0, M::None),
    define(Q::Cam, 25, "CAM", S::Cam, 0, M::None),
    define(Q::Telesync, 26, "TELESYNC", S::Telesync, 0, M::None),
    define(Q::Telecine, 27, "TELECINE", S::Telecine, 0, M::None),
    define(Q::Dvdscr, 28, "DVDSCR", S::Dvd, 480, M::Screener),
    define(Q::Regional, 29, "REGIONAL", S::Dvd, 480, M::Regional),
    define(Q::Sdtv, 1, "SDTV", S::Television, 480, M::None),
    define(Q::Dvd, 2, "DVD", S::Dvd, 0, M::None),
    define(Q::Dvdr, 23, "DVD-R", S::Dvd, 480, M::Remux),
    define(Q::Hdtv720p, 4, "HDTV-720p", S::Television, 720, M::None),
    define(Q::Hdtv1080p, 9, "HDTV-1080p", S::Television, 1080, M::None),
    define(Q::Hdtv2160p, 16, "HDTV-2160p", S::Television, 2160, M::None),
    define(Q::Webdl480p, 8, "WEBDL-480p", S::WebDl, 480, M::None),
    define(Q::Webdl720p, 5, "WEBDL-720p", S::WebDl, 720, M::None),
    define(Q::Webdl1080p, 3, "WEBDL-1080p", S::WebDl, 1080, M::None),
    define(Q::Webdl2160p, 18, "WEBDL-2160p", S::WebDl, 2160, M::None),
    define(Q::Webrip480p, 12, "WEBRip-480p", S::WebRip, 480, M::None),
    define(Q::Webrip720p, 14, "WEBRip-720p", S::WebRip, 720, M::None),
    define(Q::Webrip1080p, 15, "WEBRip-1080p", S::WebRip, 1080, M::None),
    define(Q::Webrip2160p, 17, "WEBRip-2160p", S::WebRip, 2160, M::None),
    define(Q::Bluray480p, 20, "Bluray-480p", S::Bluray, 480, M::None),
    define(Q::Bluray576p, 21, "Bluray-576p", S::Bluray, 576, M::None),
    define(Q::Bluray720p, 6, "Bluray-720p", S::Bluray, 720, M::None),
    define(Q::Bluray1080p, 7, "Bluray-1080p", S::Bluray, 1080, M::None),
    define(Q::Bluray2160p, 19, "Bluray-2160p", S::Bluray, 2160, M::None),
    define(Q::Remux1080p, 30, "Remux-1080p", S::Bluray, 1080, M::Remux),
    define(Q::Remux2160p, 31, "Remux-2160p", S::Bluray, 2160, M::Remux),
    define(Q::Brdisk, 22, "BR-DISK", S::Bluray, 1080, M::BrDisk),
    define(Q::RawHd, 10, "Raw-HD", S::Television, 1080, M::RawHd),
];

pub const SERIES_QUALITIES: [Definition; 22] = [
    define(Q::Unknown, 0, "Unknown", S::Unknown, 0, M::None),
    define(Q::Sdtv, 1, "SDTV", S::Television, 480, M::None),
    define(Q::Dvd, 2, "DVD", S::Dvd, 480, M::None),
    define(Q::Webrip480p, 12, "WEBRip-480p", S::WebRip, 480, M::None),
    define(Q::Webdl480p, 8, "WEBDL-480p", S::WebDl, 480, M::None),
    define(Q::Bluray480p, 13, "Bluray-480p", S::Bluray, 480, M::None),
    define(Q::Bluray576p, 22, "Bluray-576p", S::Bluray, 576, M::None),
    define(Q::Hdtv720p, 4, "HDTV-720p", S::Television, 720, M::None),
    define(Q::Webrip720p, 14, "WEBRip-720p", S::WebRip, 720, M::None),
    define(Q::Webdl720p, 5, "WEBDL-720p", S::WebDl, 720, M::None),
    define(Q::Bluray720p, 6, "Bluray-720p", S::Bluray, 720, M::None),
    define(Q::Bluray1080p, 7, "Bluray-1080p", S::Bluray, 1080, M::None),
    define(Q::Hdtv1080p, 9, "HDTV-1080p", S::Television, 1080, M::None),
    define(Q::Webrip1080p, 15, "WEBRip-1080p", S::WebRip, 1080, M::None),
    define(Q::Webdl1080p, 3, "WEBDL-1080p", S::WebDl, 1080, M::None),
    define(Q::RawHd, 10, "Raw-HD", S::Television, 1080, M::RawHd),
    define(Q::Hdtv2160p, 16, "HDTV-2160p", S::Television, 2160, M::None),
    define(Q::Webrip2160p, 17, "WEBRip-2160p", S::WebRip, 2160, M::None),
    define(Q::Webdl2160p, 18, "WEBDL-2160p", S::WebDl, 2160, M::None),
    define(Q::Bluray2160p, 19, "Bluray-2160p", S::Bluray, 2160, M::None),
    define(
        Q::Remux1080p,
        20,
        "Bluray-1080p Remux",
        S::Bluray,
        1080,
        M::Remux,
    ),
    define(
        Q::Remux2160p,
        21,
        "Bluray-2160p Remux",
        S::Bluray,
        2160,
        M::Remux,
    ),
];

pub fn qualities(flavor: Flavor) -> &'static [Definition] {
    match flavor {
        Flavor::Movie => &MOVIE_QUALITIES,
        Flavor::Series => &SERIES_QUALITIES,
    }
}

impl Quality {
    pub fn definition(self, flavor: Flavor) -> Option<&'static Definition> {
        qualities(flavor)
            .iter()
            .find(|definition| definition.quality == self)
    }
}

fn series_source_rank(definition: &Definition) -> u8 {
    match (definition.source, definition.modifier) {
        (S::Television, M::RawHd) => 2,
        (S::Television, _) => 1,
        (S::WebDl, _) => 3,
        (S::WebRip, _) => 4,
        (S::Dvd, _) => 5,
        (S::Bluray, M::Remux) => 7,
        (S::Bluray, _) => 6,
        _ => 0,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Revision {
    pub version: u32,
    pub real: u32,
    pub repack: bool,
}

impl Default for Revision {
    fn default() -> Self {
        Self {
            version: 1,
            real: 0,
            repack: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct QualityModel {
    pub definition: Definition,
    pub revision: Revision,
    pub source_from: Detection,
    pub resolution_from: Detection,
}

impl QualityModel {
    pub fn quality(&self) -> Quality {
        self.definition.quality
    }

    fn unknown(flavor: Flavor) -> Self {
        Self {
            definition: qualities(flavor)[0],
            revision: Revision::default(),
            source_from: Detection::Unknown,
            resolution_from: Detection::Unknown,
        }
    }
}

const MOVIE_EXTENSIONS: [(&str, Quality); 47] = [
    (".webm", Q::Unknown),
    (".m4v", Q::Sdtv),
    (".3gp", Q::Sdtv),
    (".nsv", Q::Sdtv),
    (".ty", Q::Sdtv),
    (".strm", Q::Sdtv),
    (".rm", Q::Sdtv),
    (".rmvb", Q::Sdtv),
    (".m3u", Q::Sdtv),
    (".ifo", Q::Sdtv),
    (".mov", Q::Sdtv),
    (".qt", Q::Sdtv),
    (".divx", Q::Sdtv),
    (".xvid", Q::Sdtv),
    (".bivx", Q::Sdtv),
    (".nrg", Q::Sdtv),
    (".pva", Q::Sdtv),
    (".wmv", Q::Sdtv),
    (".asf", Q::Sdtv),
    (".asx", Q::Sdtv),
    (".ogm", Q::Sdtv),
    (".ogv", Q::Sdtv),
    (".m2v", Q::Sdtv),
    (".avi", Q::Sdtv),
    (".bin", Q::Sdtv),
    (".dat", Q::Sdtv),
    (".dvr-ms", Q::Sdtv),
    (".mpg", Q::Sdtv),
    (".mpeg", Q::Sdtv),
    (".mp4", Q::Sdtv),
    (".avc", Q::Sdtv),
    (".vp3", Q::Sdtv),
    (".svq3", Q::Sdtv),
    (".nuv", Q::Sdtv),
    (".viv", Q::Sdtv),
    (".dv", Q::Sdtv),
    (".fli", Q::Sdtv),
    (".flv", Q::Sdtv),
    (".wpl", Q::Sdtv),
    (".img", Q::Dvd),
    (".iso", Q::Dvd),
    (".vob", Q::Dvd),
    (".mkv", Q::Webdl720p),
    (".mk3d", Q::Webdl720p),
    (".ts", Q::Sdtv),
    (".wtv", Q::Sdtv),
    (".m2ts", Q::Bluray720p),
];

const SERIES_DIFFERENCES: [(&str, Option<Quality>); 4] = [
    (".mkv", Some(Q::Hdtv720p)),
    (".mk3d", None),
    (".ts", Some(Q::Hdtv720p)),
    (".wtv", Some(Q::Hdtv720p)),
];

pub(crate) fn extension_quality(flavor: Flavor, extension: &str) -> Option<Quality> {
    if extension.is_empty() {
        return None;
    }
    let lower = extension.to_lowercase();
    if flavor == Flavor::Series
        && let Some((_, quality)) = SERIES_DIFFERENCES.iter().find(|(known, _)| *known == lower)
    {
        return *quality;
    }
    MOVIE_EXTENSIONS
        .iter()
        .find(|(known, _)| *known == lower)
        .map(|(_, quality)| *quality)
}

fn extension_definition(flavor: Flavor, extension: &str) -> Definition {
    let quality = extension_quality(flavor, extension).unwrap_or(Q::Unknown);
    *quality.definition(flavor).unwrap_or(&qualities(flavor)[0])
}

struct Patterns {
    source: &'static Pattern,
    raw_hd: &'static Pattern,
    proper: &'static Pattern,
    repack: &'static Pattern,
    version: &'static Pattern,
    real: &'static Pattern,
    resolution: &'static Pattern,
    alternative_resolution: &'static Pattern,
    codec: &'static Pattern,
    other_source: &'static Pattern,
    anime_bluray: &'static Pattern,
    anime_web_dl: &'static Pattern,
    high_def_pdtv: &'static Pattern,
    remux: &'static Pattern,
}

static MOVIE_PATTERNS: Patterns = Patterns {
    source: &radarr::SOURCE,
    raw_hd: &radarr::RAW_HD,
    proper: &radarr::PROPER,
    repack: &radarr::REPACK,
    version: &radarr::VERSION,
    real: &radarr::REAL,
    resolution: &radarr::RESOLUTION,
    alternative_resolution: &radarr::ALTERNATIVE_RESOLUTION,
    codec: &radarr::CODEC,
    other_source: &radarr::OTHER_SOURCE,
    anime_bluray: &radarr::ANIME_BLURAY,
    anime_web_dl: &radarr::ANIME_WEB_DL,
    high_def_pdtv: &radarr::HIGH_DEF_PDTV,
    remux: &radarr::REMUX,
};

static SERIES_PATTERNS: Patterns = Patterns {
    source: &sonarr::SOURCE,
    raw_hd: &sonarr::RAW_HD,
    proper: &sonarr::PROPER,
    repack: &sonarr::REPACK,
    version: &sonarr::VERSION,
    real: &sonarr::REAL,
    resolution: &sonarr::RESOLUTION,
    alternative_resolution: &sonarr::ALTERNATIVE_RESOLUTION,
    codec: &sonarr::CODEC,
    other_source: &sonarr::OTHER_SOURCE,
    anime_bluray: &sonarr::ANIME_BLURAY,
    anime_web_dl: &sonarr::ANIME_WEB_DL,
    high_def_pdtv: &sonarr::HIGH_DEF_PDTV,
    remux: &sonarr::REMUX,
};

static MPEG2: Pattern = Pattern::new(r"\b(?<mpeg2>MPEG[-_. ]?2)\b");

fn patterns(flavor: Flavor) -> &'static Patterns {
    match flavor {
        Flavor::Movie => &MOVIE_PATTERNS,
        Flavor::Series => &SERIES_PATTERNS,
    }
}

pub fn parse_quality(flavor: Flavor, name: &str) -> QualityModel {
    bounded(|| quality(flavor, name)).unwrap_or_else(|| QualityModel::unknown(flavor))
}

fn quality(flavor: Flavor, name: &str) -> QualityModel {
    if name.trim().is_empty() {
        return QualityModel::unknown(flavor);
    }
    let name = name.trim();
    let mut result = parse_quality_name(flavor, name);
    if result.quality() == Q::Unknown && !name.contains('\0') {
        result.definition = extension_definition(flavor, path_extension(name));
        result.source_from = Detection::Extension;
        result.resolution_from = Detection::Extension;
    }
    result
}

struct Parse {
    flavor: Flavor,
    result: QualityModel,
}

impl Parse {
    fn done(mut self, quality: Quality) -> QualityModel {
        if let Some(definition) = quality.definition(self.flavor) {
            self.result.definition = *definition;
        }
        self.result
    }

    fn resolution_from_name(&mut self) {
        self.result.resolution_from = Detection::Name;
    }

    fn source_from_name(&mut self) {
        self.result.source_from = Detection::Name;
    }
}

fn is_sd(resolution: Resolution) -> bool {
    matches!(
        resolution,
        Resolution::R360p | Resolution::R480p | Resolution::R540p | Resolution::R576p
    )
}

pub fn parse_quality_name(flavor: Flavor, name: &str) -> QualityModel {
    bounded(|| quality_name(flavor, name)).unwrap_or_else(|| QualityModel::unknown(flavor))
}

fn quality_name(flavor: Flavor, name: &str) -> QualityModel {
    let normalized = name.replace('_', " ");
    let normalized = normalized.trim();
    let patterns = patterns(flavor);
    let movie = flavor == Flavor::Movie;
    let mut parse = Parse {
        flavor,
        result: QualityModel {
            revision: parse_revision(patterns, name, normalized),
            ..QualityModel::unknown(flavor)
        },
    };
    if !movie && patterns.raw_hd.is_match(normalized) {
        parse.source_from_name();
        parse.resolution_from_name();
        return parse.done(Q::RawHd);
    }
    let source_match = patterns.source.last(normalized);
    let resolution = parse_resolution(patterns, normalized);
    let codec = patterns.codec.find(normalized);
    let codec_is = |group: &str| codec.as_ref().is_some_and(|found| found.success(group));
    let remux =
        patterns.remux.is_match(normalized) || (movie && radarr::GERMAN_REMUX.is_match(normalized));
    let brdisk = movie && radarr::BRDISK.is_match(normalized);
    if movie && patterns.raw_hd.is_match(normalized) && !brdisk {
        parse.source_from_name();
        parse.resolution_from_name();
        return parse.done(Q::RawHd);
    }
    if resolution != Resolution::Unknown {
        parse.resolution_from_name();
    }
    if let Some(source) = &source_match {
        parse.source_from_name();
        let has = |group: &str| source.success(group);
        if has("bluray") {
            if brdisk {
                return parse.done(Q::Brdisk);
            }
            if codec_is("xvid") || codec_is("divx") {
                return parse.done(Q::Bluray480p);
            }
            return parse.done(match resolution {
                Resolution::R2160p if remux => Q::Remux2160p,
                Resolution::R2160p => Q::Bluray2160p,
                Resolution::R1080p if remux => Q::Remux1080p,
                Resolution::R1080p => Q::Bluray1080p,
                Resolution::R720p => Q::Bluray720p,
                Resolution::R576p => Q::Bluray576p,
                Resolution::R360p | Resolution::R480p | Resolution::R540p => Q::Bluray480p,
                _ if remux => Q::Remux1080p,
                _ => Q::Bluray720p,
            });
        }
        if has("webdl") {
            return parse.done(match resolution {
                Resolution::R2160p => Q::Webdl2160p,
                Resolution::R1080p => Q::Webdl1080p,
                Resolution::R720p => Q::Webdl720p,
                _ if name.contains("[WEBDL]") => Q::Webdl720p,
                _ => Q::Webdl480p,
            });
        }
        if has("webrip") {
            return parse.done(match resolution {
                Resolution::R2160p => Q::Webrip2160p,
                Resolution::R1080p => Q::Webrip1080p,
                Resolution::R720p => Q::Webrip720p,
                _ => Q::Webrip480p,
            });
        }
        if movie {
            if has("scr") {
                return parse.done(Q::Dvdscr);
            }
            if has("cam") {
                return parse.done(Q::Cam);
            }
            if has("ts") {
                let mut result = parse.done(Q::Telesync);
                result.definition.resolution = resolution as u32;
                return result;
            }
            if has("tc") {
                return parse.done(Q::Telecine);
            }
            if has("wp") {
                return parse.done(Q::Workprint);
            }
            if has("regional") {
                return parse.done(Q::Regional);
            }
        }
        if has("hdtv") {
            if MPEG2.is_match(normalized) {
                return parse.done(Q::RawHd);
            }
            return parse.done(match resolution {
                Resolution::R2160p => Q::Hdtv2160p,
                Resolution::R1080p => Q::Hdtv1080p,
                Resolution::R720p => Q::Hdtv720p,
                _ if name.contains("[HDTV]") => Q::Hdtv720p,
                _ => Q::Sdtv,
            });
        }
        if has("bdrip") || has("brrip") {
            return parse.done(match resolution {
                Resolution::R720p => Q::Bluray720p,
                Resolution::R1080p => Q::Bluray1080p,
                Resolution::R2160p => Q::Bluray2160p,
                Resolution::R576p if movie => Q::Bluray576p,
                _ => Q::Bluray480p,
            });
        }
        if movie && has("dvdr") {
            return parse.done(Q::Dvdr);
        }
        if has("dvd") {
            return parse.done(Q::Dvd);
        }
        if has("pdtv") || has("sdtv") || has("dsr") || has("tvrip") {
            if resolution == Resolution::R1080p || contains_ignore_case(normalized, "1080p") {
                return parse.done(Q::Hdtv1080p);
            }
            if resolution == Resolution::R720p || contains_ignore_case(normalized, "720p") {
                return parse.done(Q::Hdtv720p);
            }
            if patterns.high_def_pdtv.is_match(normalized) {
                parse.resolution_from_name();
                return parse.done(Q::Hdtv720p);
            }
            return parse.done(Q::Sdtv);
        }
    }
    if source_match.is_none() && remux && resolution != Resolution::Unknown {
        parse.result.source_from = Detection::Unknown;
        match resolution {
            Resolution::R480p => return parse.done(Q::Bluray480p),
            Resolution::R720p => return parse.done(Q::Bluray720p),
            Resolution::R2160p => return parse.done(Q::Remux2160p),
            Resolution::R1080p => return parse.done(Q::Remux1080p),
            _ => {}
        }
    }
    if patterns.anime_bluray.is_match(normalized) {
        parse.source_from_name();
        if is_sd(resolution) || contains_ignore_case(normalized, "480p") {
            parse.resolution_from_name();
            return parse.done(Q::Dvd);
        }
        if resolution == Resolution::R1080p || contains_ignore_case(normalized, "1080p") {
            parse.resolution_from_name();
            return parse.done(if remux { Q::Remux1080p } else { Q::Bluray1080p });
        }
        if resolution == Resolution::R2160p || contains_ignore_case(normalized, "2160p") {
            parse.resolution_from_name();
            return parse.done(if remux { Q::Remux2160p } else { Q::Bluray2160p });
        }
        if remux && resolution != Resolution::R720p {
            return parse.done(Q::Remux1080p);
        }
        return parse.done(Q::Bluray720p);
    }
    if patterns.anime_web_dl.is_match(normalized) {
        parse.source_from_name();
        if is_sd(resolution) || contains_ignore_case(normalized, "480p") {
            parse.resolution_from_name();
            return parse.done(Q::Webdl480p);
        }
        if resolution == Resolution::R1080p || contains_ignore_case(normalized, "1080p") {
            parse.resolution_from_name();
            return parse.done(Q::Webdl1080p);
        }
        if resolution == Resolution::R2160p || contains_ignore_case(normalized, "2160p") {
            parse.resolution_from_name();
            return parse.done(Q::Webdl2160p);
        }
        return parse.done(Q::Webdl720p);
    }
    if resolution != Resolution::Unknown {
        let mut source = None;
        if remux {
            parse.source_from_name();
            source = Some((S::Bluray, M::Remux));
        } else {
            let found = extension_definition(flavor, last_extension(name));
            if found.quality != Q::Unknown {
                parse.result.source_from = Detection::Extension;
                source = Some((found.source, found.modifier));
            }
        }
        let fallback = |unknown: Quality, height: u32| match source {
            None => unknown,
            Some(source) => find_by_source_and_resolution(flavor, source, height),
        };
        let quality = match resolution {
            Resolution::R2160p => Some(fallback(Q::Hdtv2160p, 2160)),
            Resolution::R1080p => Some(fallback(Q::Hdtv1080p, 1080)),
            Resolution::R720p => Some(fallback(Q::Hdtv720p, 720)),
            _ if is_sd(resolution) => Some(fallback(Q::Sdtv, 480)),
            _ => None,
        };
        if let Some(quality) = quality {
            parse.resolution_from_name();
            return parse.done(quality);
        }
    }
    if codec_is("x264") {
        return parse.done(Q::Sdtv);
    }
    let has_848 = if movie {
        contains_ignore_case(normalized, "848x480")
    } else {
        normalized.contains("848x480")
    };
    if has_848 {
        parse.resolution_from_name();
        if normalized.contains("dvd") {
            parse.source_from_name();
            return parse.done(Q::Dvd);
        }
        if contains_ignore_case(normalized, "bluray") {
            parse.source_from_name();
            return parse.done(Q::Bluray480p);
        }
        return parse.done(Q::Sdtv);
    }
    for (size, bluray, television) in [
        ("1280x720", Q::Bluray720p, Q::Hdtv720p),
        ("1920x1080", Q::Bluray1080p, Q::Hdtv1080p),
    ] {
        if contains_ignore_case(normalized, size) {
            parse.resolution_from_name();
            if contains_ignore_case(normalized, "bluray") {
                parse.source_from_name();
                return parse.done(bluray);
            }
            return parse.done(television);
        }
    }
    for (marker, quality) in [
        ("bluray720p", Q::Bluray720p),
        ("bluray1080p", Q::Bluray1080p),
        ("bluray2160p", Q::Bluray2160p),
    ] {
        if contains_ignore_case(normalized, marker) {
            parse.source_from_name();
            parse.resolution_from_name();
            return parse.done(quality);
        }
    }
    let other = other_source(patterns, normalized);
    if other != Q::Unknown {
        parse.source_from_name();
        return parse.done(other);
    }
    parse.result
}

fn parse_resolution(patterns: &Patterns, name: &str) -> Resolution {
    let found = patterns.resolution.find(name);
    let alternative = patterns.alternative_resolution.find(name);
    let has = |group: &str| found.as_ref().is_some_and(|found| found.success(group));
    for (group, resolution) in [
        ("R360p", Resolution::R360p),
        ("R480p", Resolution::R480p),
        ("R540p", Resolution::R540p),
        ("R576p", Resolution::R576p),
        ("R720p", Resolution::R720p),
        ("R1080p", Resolution::R1080p),
    ] {
        if has(group) {
            return resolution;
        }
    }
    if has("R2160p")
        || alternative
            .as_ref()
            .is_some_and(|found| found.success("R2160p"))
    {
        return Resolution::R2160p;
    }
    Resolution::Unknown
}

fn other_source(patterns: &Patterns, name: &str) -> Quality {
    match patterns.other_source.find(name) {
        Some(found) if found.success("sdtv") => Q::Sdtv,
        Some(found) if found.success("hdtv") => Q::Hdtv720p,
        _ => Q::Unknown,
    }
}

fn parse_revision(patterns: &Patterns, name: &str, normalized: &str) -> Revision {
    let mut revision = Revision::default();
    let version = patterns
        .version
        .find(normalized)
        .map(|found| found.value("version").parse::<u32>().unwrap_or(0));
    if let Some(version) = version {
        revision.version = version;
    }
    let bumped = version.map_or(2, |version| version + 1);
    if patterns.proper.is_match(normalized) {
        revision.version = bumped;
    }
    if patterns.repack.is_match(normalized) {
        revision.version = bumped;
        revision.repack = true;
    }
    let real = patterns.real.all(name).len();
    revision.real = u32::try_from(real).unwrap_or(u32::MAX);
    revision
}

fn find_by_source_and_resolution(
    flavor: Flavor,
    (source, modifier): (Source, Modifier),
    resolution: u32,
) -> Quality {
    match flavor {
        Flavor::Movie => find_movie(source, modifier, resolution),
        Flavor::Series => find_series(source, modifier, resolution),
    }
}

fn find_movie(source: Source, modifier: Modifier, resolution: u32) -> Quality {
    let all = &MOVIE_QUALITIES;
    if let Some(found) = all.iter().find(|definition| {
        definition.source == source
            && definition.resolution == resolution
            && definition.modifier == modifier
    }) {
        return found.quality;
    }
    let unknown_resolution: Vec<&Definition> = all
        .iter()
        .filter(|definition| {
            definition.source == source
                && definition.resolution == 0
                && definition.modifier == modifier
                && definition.quality != Q::Unknown
        })
        .collect();
    if let [only] = unknown_resolution.as_slice() {
        return only.quality;
    }
    if let Some(found) = unknown_resolution
        .iter()
        .find(|definition| definition.source >= source)
    {
        return found.quality;
    }
    let mut matching: Vec<&Definition> = all
        .iter()
        .filter(|definition| definition.modifier == modifier && definition.resolution == resolution)
        .collect();
    matching.sort_by_key(|definition| definition.source);
    matching
        .iter()
        .find(|definition| definition.source >= source)
        .map_or(Q::Unknown, |definition| definition.quality)
}

fn find_series(source: Source, modifier: Modifier, resolution: u32) -> Quality {
    let all = &SERIES_QUALITIES;
    let wanted = series_source_rank(&define(Q::Unknown, 0, "", source, 0, modifier));
    if let Some(found) = all.iter().find(|definition| {
        series_source_rank(definition) == wanted && definition.resolution == resolution
    }) {
        return found.quality;
    }
    if resolution < 720 {
        match wanted {
            1 => return Q::Sdtv,
            3 => return Q::Webdl480p,
            4 => return Q::Webrip480p,
            _ => {}
        }
    }
    let mut matching: Vec<&Definition> = all
        .iter()
        .filter(|definition| definition.resolution == resolution)
        .collect();
    matching.sort_by_key(|definition| series_source_rank(definition));
    matching
        .iter()
        .find(|definition| series_source_rank(definition) >= wanted)
        .map_or(Q::Unknown, |definition| definition.quality)
}
