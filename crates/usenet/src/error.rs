use std::fmt;
use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Io(io::ErrorKind),
    Timeout,
    Status(u16),
    Missing,
    Login,
    Busy,
    Protocol,
    BadId,
    Yenc(&'static str),
    Checksum,
    Layout,
    Archive(&'static str),
    Compressed,
    Encrypted,
    NoMedia,
    OutOfRange,
}

impl Error {
    pub fn lost(self) -> bool {
        matches!(
            self,
            Self::Missing
                | Self::Yenc(_)
                | Self::Checksum
                | Self::Archive(_)
                | Self::Compressed
                | Self::Encrypted
                | Self::NoMedia
        )
    }

    pub fn keeps_connection(self) -> bool {
        matches!(
            self,
            Self::Missing | Self::Status(_) | Self::Yenc(_) | Self::Checksum | Self::BadId
        )
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::TimedOut => Self::Timeout,
            kind => Self::Io(kind),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(kind) => write!(formatter, "the news server connection failed: {kind}"),
            Self::Timeout => formatter.write_str("the news server did not answer in time"),
            Self::Status(code) => write!(formatter, "the news server sent status {code}"),
            Self::Missing => formatter.write_str("the news server does not have the article"),
            Self::Login => formatter.write_str("the news server refused the login"),
            Self::Busy => formatter.write_str("the news server refused more connections"),
            Self::Protocol => formatter.write_str("the news server sent an incorrect response"),
            Self::BadId => formatter.write_str("the message ID is not valid"),
            Self::Yenc(problem) => write!(formatter, "the yEnc data is not valid: {problem}"),
            Self::Checksum => formatter.write_str("the yEnc checksum is not correct"),
            Self::Layout => formatter.write_str("the article sizes do not agree"),
            Self::Archive(problem) => write!(formatter, "the archive is not valid: {problem}"),
            Self::Compressed => formatter.write_str("the archive is compressed"),
            Self::Encrypted => formatter.write_str("the archive is encrypted"),
            Self::NoMedia => formatter.write_str("the release has no video file"),
            Self::OutOfRange => formatter.write_str("the position is after the end of the file"),
        }
    }
}

impl std::error::Error for Error {}
