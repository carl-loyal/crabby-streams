use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Transport(String),
    Timeout,
    Status(u16),
    RateLimited,
    Quota,
    Malformed(&'static str),
    Api(String),
    NotCached,
    Queued(i64),
    Gone,
    Failed,
    NoFile,
    NoLink,
    Store(String),
    Usenet(crabby_usenet::Error),
    Incomplete(usize),
    Repairing,
    Preparing,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(reason) => write!(formatter, "the request failed: {reason}"),
            Self::Timeout => formatter.write_str("the source did not answer in time"),
            Self::Status(status) => write!(formatter, "the source answered with status {status}"),
            Self::RateLimited => formatter.write_str("the rate limit does not permit the request"),
            Self::Quota => formatter.write_str("the indexer limit for 24 hours is used"),
            Self::Malformed(what) => write!(formatter, "the answer is not valid: {what}"),
            Self::Api(code) => write!(formatter, "TorBox refused the request: {code}"),
            Self::NotCached => formatter.write_str("TorBox does not have the release cached"),
            Self::Queued(id) => write!(formatter, "TorBox put the download in its queue as {id}"),
            Self::Gone => formatter.write_str("the download is no longer in the TorBox account"),
            Self::Failed => formatter.write_str("TorBox could not complete the download"),
            Self::NoFile => formatter.write_str("the release has no matching video file"),
            Self::NoLink => formatter.write_str("the release has no NZB link"),
            Self::Store(reason) => write!(formatter, "the store failed: {reason}"),
            Self::Usenet(error) => write!(formatter, "the news server read failed: {error}"),
            Self::Incomplete(count) => {
                write!(formatter, "the news server does not have {count} articles")
            }
            Self::Repairing => formatter.write_str("TorBox repairs the release"),
            Self::Preparing => formatter.write_str("TorBox prepares the release"),
        }
    }
}

impl std::error::Error for Error {}

impl From<crabby_store::Error> for Error {
    fn from(error: crabby_store::Error) -> Self {
        Self::Store(error.to_string())
    }
}
