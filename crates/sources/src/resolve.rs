use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use crabby_config::{cache, torbox};
use crabby_store::{DownloadKind, Store};
use tokio::time::{Instant, sleep};

use crate::Error;
use crate::http::{Call, Http};
use crate::links::{Link, Links};
use crate::model::{Found, Identity, InfoHash, Wanted};
use crate::pick::pick;
use crate::torbox::{Download, TorBox};

const POLL_INTERVAL: Duration = Duration::from_secs(5);
const CACHED_WAIT: Duration = Duration::from_secs(60);
const LINK_LIFETIME_SECONDS: i64 = 50 * 60;
const MAX_NZB_BYTES: u64 = 64 * 1024 * 1024;
const HTTP_OK: u16 = 200;

pub struct Resolver<H> {
    torbox: TorBox<H>,
    http: Arc<H>,
    store: Arc<Store>,
    links: Links,
    poll: Duration,
}

impl<H: Http> Resolver<H> {
    pub fn new(http: Arc<H>, store: Arc<Store>) -> Self {
        Self {
            torbox: TorBox::new(Arc::clone(&http)),
            http,
            store,
            links: Links::new(cache::LINK_ENTRIES),
            poll: POLL_INTERVAL,
        }
    }

    pub async fn mark_cached(&self, found: &mut [Found]) -> Result<(), Error> {
        let mut hashes: Vec<InfoHash> = found
            .iter()
            .filter_map(|item| match item.identity {
                Identity::Torrent(hash) => Some(hash),
                Identity::Nzb(_) => None,
            })
            .collect();
        hashes.sort_unstable();
        hashes.dedup();
        if hashes.is_empty() {
            return Ok(());
        }
        let cached = self.torbox.cached(&hashes).await?;
        let owned: HashSet<String> = self
            .torbox
            .downloads(DownloadKind::Torrent)
            .await?
            .into_iter()
            .filter(|download| download.ready)
            .map(|download| download.hash)
            .collect();
        for item in found {
            if let Identity::Torrent(hash) = item.identity
                && (cached.contains_key(&hash) || owned.contains(&hash.hex()))
            {
                item.cached = true;
            }
        }
        Ok(())
    }

    pub async fn resolve(&self, found: &Found, wanted: Wanted, now: i64) -> Result<Link, Error> {
        let key = (found.identity.clone(), wanted);
        if let Some(link) = self.links.get(&key, now) {
            self.store
                .use_download(link.kind, link.download, now)
                .await?;
            return Ok(link);
        }
        let (kind, id, wait) = match &found.identity {
            Identity::Torrent(hash) => {
                let wait = if found.cached {
                    CACHED_WAIT
                } else {
                    torbox::UNCACHED_WAIT
                };
                (
                    DownloadKind::Torrent,
                    self.torrent(*hash, found.cached, now).await?,
                    wait,
                )
            }
            Identity::Nzb(identity) => (
                DownloadKind::Usenet,
                self.usenet(found, identity, now).await?,
                torbox::UNCACHED_WAIT,
            ),
        };
        let download = self.ready(kind, id, wait).await?;
        let file = pick(&download.files, wanted, found.filename.as_deref()).ok_or(Error::NoFile)?;
        let url = self.torbox.link(kind, id, file.id).await?;
        self.store.use_download(kind, id, now).await?;
        let link = Link {
            url,
            expires: now + LINK_LIFETIME_SECONDS,
            size: file.size,
            name: file.name.clone(),
            kind,
            download: id,
        };
        self.links.insert(key, link.clone());
        Ok(link)
    }

    pub async fn keep(&self, link: &Link, now: i64) -> Result<(), Error> {
        Ok(self
            .store
            .use_download(link.kind, link.download, now)
            .await?)
    }

    async fn owned(&self, hex: &str) -> Result<Option<i64>, Error> {
        Ok(self
            .torbox
            .downloads(DownloadKind::Torrent)
            .await?
            .into_iter()
            .find(|download| download.hash == hex)
            .map(|download| download.id))
    }

    async fn adopt(&self, hex: &str, id: i64, now: i64) -> Result<i64, Error> {
        if let Some(placeholder) = self.store.download_by_hash(DownloadKind::Torrent, hex)?
            && placeholder.remote_id < 0
        {
            self.store
                .remove_download(DownloadKind::Torrent, placeholder.remote_id)
                .await?;
            self.store
                .add_download(DownloadKind::Torrent, id, hex, now)
                .await?;
        }
        Ok(id)
    }

    async fn torrent(&self, hash: InfoHash, cached: bool, now: i64) -> Result<i64, Error> {
        let hex = hash.hex();
        if let Some(id) = self.owned(&hex).await? {
            return self.adopt(&hex, id, now).await;
        }
        let id = match self.torbox.create_torrent(hash, cached).await {
            Ok(id) => id,
            Err(error) if TorBox::<H>::is_duplicate(&error) => {
                let id = self.owned(&hex).await?.ok_or(error)?;
                return self.adopt(&hex, id, now).await;
            }
            Err(Error::Queued(queued)) => {
                self.store
                    .add_download(DownloadKind::Torrent, -queued, &hex, now)
                    .await?;
                return Err(Error::Queued(queued));
            }
            Err(error) => return Err(error),
        };
        self.store
            .add_download(DownloadKind::Torrent, id, &hex, now)
            .await?;
        Ok(id)
    }

    async fn usenet(&self, found: &Found, identity: &str, now: i64) -> Result<i64, Error> {
        if let Some(added) = self
            .store
            .download_by_hash(DownloadKind::Usenet, identity)?
        {
            match self
                .torbox
                .download(DownloadKind::Usenet, added.remote_id)
                .await
            {
                Ok(Some(_)) => return Ok(added.remote_id),
                Ok(None) | Err(Error::Api(_)) => {}
                Err(error) => return Err(error),
            }
            self.store
                .remove_download(DownloadKind::Usenet, added.remote_id)
                .await?;
        }
        let link = found.nzb.as_ref().ok_or(Error::NoLink)?;
        let reply = self
            .http
            .send(Call::get(link.route, link.url.clone(), MAX_NZB_BYTES))
            .await?;
        if reply.status != HTTP_OK {
            return Err(Error::Status(reply.status));
        }
        let id = self.torbox.create_usenet(reply.body, &found.title).await?;
        self.store
            .add_download(DownloadKind::Usenet, id, identity, now)
            .await?;
        Ok(id)
    }

    async fn ready(&self, kind: DownloadKind, id: i64, wait: Duration) -> Result<Download, Error> {
        let until = Instant::now() + wait;
        loop {
            match self.torbox.download(kind, id).await? {
                Some(download) if download.ready => return Ok(download),
                Some(_) => {}
                None => return Err(Error::Gone),
            }
            if Instant::now() + self.poll > until {
                return Err(Error::Timeout);
            }
            sleep(self.poll).await;
        }
    }

    async fn delete_checked(&self, kind: DownloadKind, id: i64) -> Result<(), Error> {
        let Err(error) = self.torbox.delete(kind, id).await else {
            return Ok(());
        };
        match self.torbox.download(kind, id).await {
            Ok(None) => Ok(()),
            _ => Err(error),
        }
    }

    pub async fn remove_idle(&self, now: i64) -> Result<usize, Error> {
        let idle = i64::try_from(torbox::IDLE_REMOVAL.as_secs()).unwrap_or(i64::MAX);
        let cutoff = now.saturating_sub(idle);
        let mut removed = 0;
        let mut last_error = None;
        for download in self.store.idle_downloads(cutoff)? {
            let (kind, remote_id) = (download.kind, download.remote_id);
            let current = self.store.added_download(kind, remote_id)?;
            if current.is_none_or(|row| row.used_at >= cutoff) {
                continue;
            }
            let target = if remote_id < 0 {
                match self.owned(&download.hash).await {
                    Ok(found) => found,
                    Err(error) => {
                        last_error = Some(error);
                        continue;
                    }
                }
            } else {
                Some(remote_id)
            };
            if let Some(id) = target {
                if let Err(error) = self.delete_checked(kind, id).await {
                    last_error = Some(error);
                    continue;
                }
                self.links.forget(kind, id);
            }
            self.store.remove_download(kind, remote_id).await?;
            removed += 1;
        }
        match last_error {
            Some(error) if removed == 0 => Err(error),
            _ => Ok(removed),
        }
    }

    #[cfg(test)]
    pub fn with_poll(mut self, poll: Duration) -> Self {
        self.poll = poll;
        self
    }
}
