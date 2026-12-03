mod error;
mod flight;
mod inflight;
mod reader;
mod spans;
mod stop;
mod timeline;
mod transcode;
mod upstream;
mod window;

#[cfg(test)]
mod tests;

use std::time::Duration;

pub use error::{Cause, EXPIRED_STATUSES, Error, Fault, GONE_STATUSES};
pub use flight::{Flight, Flights};
pub use reader::Reader;
pub use spans::Spans;
pub use stop::Stop;
pub use timeline::Timeline;
pub use transcode::{Lookup, SegmentSource, Transcode, Transcoders};
pub use upstream::{Cdn, Nntp};
pub use window::{Chunk, Feed, Reservation, Sink, Upstream};

const NEXT_EPISODE_LEAD: Duration = Duration::from_secs(180);
const NEXT_EPISODE_SHARE_PERCENT: u128 = 90;
const PERCENT: u128 = 100;

pub fn near_end(position: Duration, runtime: Duration) -> bool {
    if runtime.is_zero() {
        return false;
    }
    let remaining = runtime.saturating_sub(position);
    remaining <= NEXT_EPISODE_LEAD
        || position.as_millis() * PERCENT >= runtime.as_millis() * NEXT_EPISODE_SHARE_PERCENT
}
