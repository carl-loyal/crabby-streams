use std::fmt;
use std::io;
use std::sync::Mutex;
use std::time::Duration;

pub const GONE_STATUSES: [u16; 2] = [404, 410];
pub const EXPIRED_STATUSES: [u16; 2] = [401, 403];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Stopped,
    OutOfRange,
    Truncated,
    Layout,
    Upstream(String),
    RateLimited(Duration),
    Media(String),
    Expired(String),
    Dead(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Ignored,
    Passing,
    Expired,
    Dead,
}

impl Error {
    pub fn fault(&self) -> Fault {
        match self {
            Self::Stopped | Self::OutOfRange => Fault::Ignored,
            Self::Truncated
            | Self::Layout
            | Self::Upstream(_)
            | Self::RateLimited(_)
            | Self::Media(_) => Fault::Passing,
            Self::Expired(_) => Fault::Expired,
            Self::Dead(_) => Fault::Dead,
        }
    }
}

#[derive(Debug, Default)]
pub struct Cause(Mutex<Option<Error>>);

impl Cause {
    pub fn record(&self, error: &Error) {
        if error.fault() == Fault::Ignored {
            return;
        }
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(error.clone());
    }

    pub fn take(&self) -> Option<Error> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }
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
            Self::Expired(reason) => write!(formatter, "the link expired: {reason}"),
            Self::Dead(reason) => write!(formatter, "the release is gone: {reason}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<crabby_egress::Error> for Error {
    fn from(error: crabby_egress::Error) -> Self {
        match error {
            crabby_egress::Error::Truncated => Self::Truncated,
            crabby_egress::Error::RateLimited(wait) => Self::RateLimited(wait),
            crabby_egress::Error::Status(status) if GONE_STATUSES.contains(&status.as_u16()) => {
                Self::Dead(error.to_string())
            }
            crabby_egress::Error::Status(status) if EXPIRED_STATUSES.contains(&status.as_u16()) => {
                Self::Expired(error.to_string())
            }
            other => Self::Upstream(other.to_string()),
        }
    }
}

impl From<crabby_usenet::Error> for Error {
    fn from(error: crabby_usenet::Error) -> Self {
        match error {
            crabby_usenet::Error::OutOfRange => Self::OutOfRange,
            lost if lost.lost() => Self::Dead(lost.to_string()),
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
            Error::Layout
            | Error::Upstream(_)
            | Error::Media(_)
            | Error::Expired(_)
            | Error::Dead(_) => io::ErrorKind::Other,
            Error::RateLimited(_) => io::ErrorKind::WouldBlock,
        };
        Self::new(kind, error)
    }
}
