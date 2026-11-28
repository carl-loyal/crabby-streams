use std::fmt;
use std::io;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Stopped,
    OutOfRange,
    Truncated,
    Layout,
    Upstream(String),
    RateLimited(Duration),
    Media(String),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stopped => formatter.write_str("the stream stopped"),
            Self::OutOfRange => formatter.write_str("the range is outside the file"),
            Self::Truncated => formatter.write_str("the upstream sent fewer bytes than expected"),
            Self::Layout => formatter.write_str("the upstream sent bytes in the wrong place"),
            Self::Upstream(reason) => write!(formatter, "the upstream failed: {reason}"),
            Self::RateLimited(wait) => write!(
                formatter,
                "the upstream limits the rate for {} s",
                wait.as_secs()
            ),
            Self::Media(reason) => write!(formatter, "the media failed: {reason}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<crabby_egress::Error> for Error {
    fn from(error: crabby_egress::Error) -> Self {
        match error {
            crabby_egress::Error::Truncated => Self::Truncated,
            crabby_egress::Error::RateLimited(wait) => Self::RateLimited(wait),
            other => Self::Upstream(other.to_string()),
        }
    }
}

impl From<crabby_usenet::Error> for Error {
    fn from(error: crabby_usenet::Error) -> Self {
        match error {
            crabby_usenet::Error::OutOfRange => Self::OutOfRange,
            other => Self::Upstream(other.to_string()),
        }
    }
}

impl From<crabby_media::Error> for Error {
    fn from(error: crabby_media::Error) -> Self {
        match error {
            crabby_media::Error::Cancelled => Self::Stopped,
            other => Self::Media(other.to_string()),
        }
    }
}

impl From<Error> for io::Error {
    fn from(error: Error) -> Self {
        let kind = match error {
            Error::Stopped => io::ErrorKind::ConnectionAborted,
            Error::OutOfRange => io::ErrorKind::InvalidInput,
            Error::Truncated => io::ErrorKind::UnexpectedEof,
            Error::Layout | Error::Upstream(_) | Error::Media(_) => io::ErrorKind::Other,
            Error::RateLimited(_) => io::ErrorKind::WouldBlock,
        };
        Self::new(kind, error)
    }
}
