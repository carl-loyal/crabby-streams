use std::sync::Arc;

use crabby_pipeline::{Cdn, Error, Nntp, Sink, Upstream};
use crabby_sources::Link;
use crabby_usenet::Connect;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::media_cache::MediaCache;

pub type Linked = Result<(Cdn, Link), Error>;

const UNRESOLVED: &str = "the link of a stored release was not resolved";
const SLOW_LINK: &str = "the link of a stored release took too long";
const LINK_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

pub struct Later {
    size: u64,
    link: watch::Receiver<Option<Linked>>,
    task: JoinHandle<()>,
}

impl Drop for Later {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Later {
    pub fn new(size: u64, link: watch::Receiver<Option<Linked>>, task: JoinHandle<()>) -> Self {
        Self { size, link, task }
    }

    async fn cdn(&self) -> Result<Cdn, Error> {
        let mut link = self.link.clone();
        let linked = tokio::time::timeout(LINK_WAIT, link.wait_for(Option::is_some))
            .await
            .map_err(|_| Error::Upstream(SLOW_LINK.to_owned()))?
            .map_err(|_| Error::Upstream(UNRESOLVED.to_owned()))?;
        match linked.as_ref() {
            Some(Ok((cdn, _))) => Ok(cdn.clone()),
            Some(Err(error)) => Err(error.clone()),
            None => Err(Error::Upstream(UNRESOLVED.to_owned())),
        }
    }
}

enum Source<C: Connect> {
    Cdn(Cdn),
    Nntp(Nntp<C>),
    Later(Later),
}

struct Stored {
    cache: Arc<MediaCache>,
    name: String,
}

pub struct Media<C: Connect> {
    source: Source<C>,
    stored: Option<Stored>,
}

impl<C: Connect> Media<C> {
    pub fn cdn(cdn: Cdn) -> Self {
        Self {
            source: Source::Cdn(cdn),
            stored: None,
        }
    }

    pub fn nntp(nntp: Nntp<C>) -> Self {
        Self {
            source: Source::Nntp(nntp),
            stored: None,
        }
    }

    pub fn later(later: Later) -> Self {
        Self {
            source: Source::Later(later),
            stored: None,
        }
    }

    #[must_use]
    pub fn stored(mut self, cache: Arc<MediaCache>, name: String) -> Self {
        self.stored = Some(Stored { cache, name });
        self
    }

    async fn fetch_source(&self, sink: &mut Sink, end: u64) -> Result<(), Error> {
        match &self.source {
            Source::Cdn(cdn) => cdn.fetch(sink, end).await,
            Source::Nntp(nntp) => nntp.fetch(sink, end).await,
            Source::Later(later) => later.cdn().await?.fetch(sink, end).await,
        }
    }
}

async fn stored_range(stored: &Stored, at: u64, end: u64) -> Option<axum::body::Bytes> {
    let cache = Arc::clone(&stored.cache);
    let name = stored.name.clone();
    tokio::task::spawn_blocking(move || cache.read(&name, at, end))
        .await
        .ok()
        .flatten()
}

impl<C: Connect> Upstream for Media<C> {
    fn size(&self) -> u64 {
        match &self.source {
            Source::Cdn(cdn) => cdn.size(),
            Source::Nntp(nntp) => nntp.size(),
            Source::Later(later) => later.size,
        }
    }

    async fn fetch(&self, sink: &mut Sink, end: u64) -> Result<(), Error> {
        let Some(stored) = &self.stored else {
            return self.fetch_source(sink, end).await;
        };
        while sink.offset() < end {
            let at = sink.offset();
            if let Some(data) = stored_range(stored, at, end).await {
                sink.push(data).await?;
                continue;
            }
            let stop = stored
                .cache
                .next_readable(&stored.name, at)
                .map_or(end, |next| next.min(end));
            self.fetch_source(sink, stop).await?;
            if sink.offset() < stop {
                return Err(Error::Truncated);
            }
        }
        Ok(())
    }
}
