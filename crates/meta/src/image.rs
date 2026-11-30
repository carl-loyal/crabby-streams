#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImageKind {
    Poster,
    Backdrop,
    Still,
    Profile,
    Logo,
}

const ORIGINAL: &str = "original";
const POSTER_SIZES: &[(u32, &str)] = &[
    (92, "w92"),
    (154, "w154"),
    (185, "w185"),
    (342, "w342"),
    (500, "w500"),
    (780, "w780"),
];
const BACKDROP_SIZES: &[(u32, &str)] = &[(300, "w300"), (780, "w780"), (1280, "w1280")];
const STILL_SIZES: &[(u32, &str)] = &[(92, "w92"), (185, "w185"), (300, "w300")];
const PROFILE_SIZES: &[(u32, &str)] = &[(45, "w45"), (185, "w185"), (421, "h632")];
const LOGO_SIZES: &[(u32, &str)] = &[
    (45, "w45"),
    (92, "w92"),
    (154, "w154"),
    (185, "w185"),
    (300, "w300"),
    (500, "w500"),
];
const PNG_SIGNATURE: &[u8] = b"\x89PNG";
const JPEG_SIGNATURE: &[u8] = &[0xFF, 0xD8, 0xFF];
const SVG_TYPE: &str = "image/svg+xml";
const PNG_TYPE: &str = "image/png";
const JPEG_TYPE: &str = "image/jpeg";
const SVG_START: u8 = b'<';
const EXTENSIONS: [(&str, &str); 3] = [("jpg", JPEG_TYPE), ("png", PNG_TYPE), ("svg", SVG_TYPE)];
const MAX_NAME_LETTERS: usize = 64;

impl ImageKind {
    const fn sizes(self) -> &'static [(u32, &'static str)] {
        match self {
            Self::Poster => POSTER_SIZES,
            Self::Backdrop => BACKDROP_SIZES,
            Self::Still => STILL_SIZES,
            Self::Profile => PROFILE_SIZES,
            Self::Logo => LOGO_SIZES,
        }
    }

    const fn default_size(self) -> &'static str {
        match self {
            Self::Poster | Self::Logo => "w500",
            Self::Backdrop => "w1280",
            Self::Still => "w300",
            Self::Profile => "w185",
        }
    }

    pub fn size(self, width: Option<u32>, original: bool) -> &'static str {
        let Some(width) = width.filter(|width| *width > 0) else {
            return self.default_size();
        };
        let sizes = self.sizes();
        match sizes.iter().find(|(available, _)| *available >= width) {
            Some((_, name)) => name,
            None if original => ORIGINAL,
            None => sizes.last().map_or(self.default_size(), |(_, name)| name),
        }
    }
}

pub fn served_type(bytes: &[u8], declared: &str) -> Option<&'static str> {
    if bytes.starts_with(PNG_SIGNATURE) {
        return Some(PNG_TYPE);
    }
    if bytes.starts_with(JPEG_SIGNATURE) {
        return Some(JPEG_TYPE);
    }
    let text = bytes.trim_ascii_start();
    (declared == SVG_TYPE && text.first() == Some(&SVG_START)).then_some(SVG_TYPE)
}

pub fn content_type(file: &str) -> Option<&'static str> {
    let (name, extension) = file.rsplit_once('.')?;
    let valid_name = !name.is_empty()
        && name.len() <= MAX_NAME_LETTERS
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric());
    if !valid_name {
        return None;
    }
    EXTENSIONS
        .iter()
        .find(|(known, _)| *known == extension)
        .map(|(_, kind)| *kind)
}
