use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use crabby_config::media;
use crabby_egress::Anonymous;
use crabby_usenet::{Connect, Media, Pool};

use crate::Error;
use crate::stop::Task;
use crate::window::{Sink, Upstream};

const MAX_FAILED_ATTEMPTS: u32 = 3;
const RETRY_DELAY: Duration = Duration::from_millis(250);
const LONGEST_RATE_LIMIT_WAIT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug)]
pub struct Cdn {
    client: Anonymous,
    url: String,
    size: u64,
}

impl Cdn {
    pub fn new(client: Anonymous, url: String, size: u64) -> Self {
        Self { client, url, size }
    }

    async fn range(&self, sink: &mut Sink, end: u64) -> Result<(), Error> {
        let mut body = self
            .client
            .range(&self.url, sink.offset(), end, self.size)
            .await?;
        while let Some(data) = body.next().await {
            sink.push(data?).await?;
        }
        Ok(())
    }
}

impl Upstream for Cdn {
    fn size(&self) -> u64 {
        self.size
    }

    async fn fetch(&self, sink: &mut Sink, end: u64) -> Result<(), Error> {
        let mut failures = 0;
        while sink.offset() < end {
            let start = sink.offset();
            let stop = start.saturating_add(media::UPSTREAM_RANGE_BYTES).min(end);
            match self.range(sink, stop).await {
                Ok(()) => failures = 0,
                Err(Error::Stopped) => return Err(Error::Stopped),
                Err(_) if sink.offset() > start => failures = 0,
                Err(error) => {
                    failures += 1;
                    let wait = match error {
                        Error::RateLimited(wait) if wait <= LONGEST_RATE_LIMIT_WAIT => wait,
                        Error::RateLimited(_) => return Err(error),
                        _ => RETRY_DELAY,
                    };
                    if failures >= MAX_FAILED_ATTEMPTS {
                        return Err(error);
                    }
                    tokio::time::sleep(wait).await;
                }
            }
        }
        Ok(())
    }
}

pub struct Nntp<C: Connect> {
    pool: Arc<Pool<C>>,
    media: Arc<Media>,
}

impl<C: Connect> Nntp<C> {
    pub fn new(pool: Arc<Pool<C>>, media: Media) -> Self {
        Self {
            pool,
            media: Arc::new(media),
        }
    }
}

impl<C: Connect> Upstream for Nntp<C> {
    fn size(&self) -> u64 {
        self.media.size()
    }

    async fn fetch(&self, sink: &mut Sink, end: u64) -> Result<(), Error> {
        let media = &self.media;
        ordered(
            sink,
            end,
            self.pool.size(),
            |at| Ok(media.span_end(at)?),
            |at, length| {
                let pool = Arc::clone(&self.pool);
                let media = Arc::clone(&self.media);
                async move { Ok(media.read(&pool, at, length).await?) }
            },
        )
        .await
    }
}

pub(crate) async fn ordered<B, R, F>(
    sink: &mut Sink,
    end: u64,
    parallel: usize,
    boundary: B,
    read: R,
) -> Result<(), Error>
where
    B: Fn(u64) -> Result<u64, Error>,
    R: Fn(u64, usize) -> F,
    F: Future<Output = Result<Bytes, Error>> + Send + 'static,
{
    let parallel = parallel.max(1);
    let mut pending = VecDeque::with_capacity(parallel);
    let mut next = sink.offset();
    loop {
        while pending.len() < parallel && next < end {
            let stop = boundary(next)?.min(end);
            if stop <= next {
                return Err(Error::Layout);
            }
            let length = stop - next;
            let reservation = if pending.is_empty() {
                sink.reserve(length).await?
            } else if let Some(reservation) = sink.try_reserve(length) {
                reservation
            } else {
                break;
            };
            let size = usize::try_from(length).map_err(|_| Error::OutOfRange)?;
            pending.push_back((reservation, length, Task::spawn(read(next, size))));
            next = stop;
        }
        let Some((reservation, length, task)) = pending.pop_front() else {
            return Ok(());
        };
        let data = task
            .join()
            .await
            .ok_or_else(|| Error::Upstream("a read task failed".to_owned()))??;
        if data.len() as u64 != length {
            return Err(Error::Truncated);
        }
        sink.send(reservation, data).await?;
    }
}
