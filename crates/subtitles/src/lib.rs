mod answers;
mod decode;
mod gestdown;
mod guess;
mod limits;
mod matches;
mod opensubtitles;
mod score;
mod service;
mod subdl;
mod subsource;
mod tsukihime;
mod values;
mod video;

use std::fmt;
use std::time::Duration;

use crabby_egress::StatusCode;

pub use decode::{Format, Subtitle};
pub use gestdown::Gestdown;
pub use guess::{
    AudioCodec, Edition, Release, SourceGroup, StreamingService, VideoCodec, guess_matches,
    release_matches, sanitize, sanitize_release_group,
};
pub use limits::Limits;
pub use matches::{Match, Matches};
pub use opensubtitles::OpenSubtitles;
pub use score::{Score, compute, maximum, minimum, weight};
pub use service::{
    BoxFuture, Candidate, Collected, Downloaded, Found, Prepared, Provider, Query, Scored, Service,
    SourceName, Thresholds, prepare, rank, read_download,
};
pub use subdl::Subdl;
pub use subsource::SubSource;
pub use tsukihime::TsukiHime;
pub use video::{Ids, Kind, Video};

#[derive(Debug)]
pub enum Error {
    Egress(crabby_egress::Error),
    Status(StatusCode),
    Response(&'static str),
    Archive(&'static str),
    NotText,
    QuotaReached,
    Paused(Duration),
    TimedOut,
    Closed,
    UnknownSource,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Egress(error) => write!(formatter, "{error}"),
            Self::Status(status) => write!(formatter, "the source answered with {status}"),
            Self::Response(reason) => write!(formatter, "the source answer is not valid: {reason}"),
            Self::Archive(reason) => formatter.write_str(reason),
            Self::NotText => formatter.write_str("the download is not a text subtitle"),
            Self::QuotaReached => formatter.write_str("the download quota is used"),
            Self::Paused(wait) => write!(
                formatter,
                "the source asked for a pause of {} seconds",
                wait.as_secs()
            ),
            Self::TimedOut => formatter.write_str("the source did not answer in time"),
            Self::Closed => formatter.write_str("the source is closed"),
            Self::UnknownSource => formatter.write_str("the source is not enabled"),
        }
    }
}

const STOPPING_STATUSES: [StatusCode; 4] = [
    StatusCode::UNAUTHORIZED,
    StatusCode::FORBIDDEN,
    StatusCode::NOT_ACCEPTABLE,
    StatusCode::TOO_MANY_REQUESTS,
];

impl Error {
    pub(crate) fn is_source_failure(&self) -> bool {
        match self {
            Self::Egress(error) => {
                matches!(
                    error,
                    crabby_egress::Error::Transport(_)
                        | crabby_egress::Error::TooLarge(_)
                        | crabby_egress::Error::Truncated
                ) && !error.is_timeout()
            }
            _ => false,
        }
    }

    pub fn stops_source(&self) -> bool {
        match self {
            Self::Paused(_)
            | Self::TimedOut
            | Self::QuotaReached
            | Self::Closed
            | Self::UnknownSource
            | Self::Egress(_) => true,
            Self::Status(status) => STOPPING_STATUSES.contains(status) || status.is_server_error(),
            Self::Response(_) | Self::Archive(_) | Self::NotText => false,
        }
    }
}

impl std::error::Error for Error {}

impl From<crabby_egress::Error> for Error {
    fn from(error: crabby_egress::Error) -> Self {
        match error {
            crabby_egress::Error::RateLimited(wait) => Self::Paused(wait),
            other => Self::Egress(other),
        }
    }
}
