use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crabby_config::{cache, torbox};
use crabby_egress::Bytes;
use crabby_store::{DownloadKind, Store};
use crabby_usenet::{Connect, NewsServer, Pool};
use tokio::time::{Instant, sleep};

use crate::Error;
use crate::direct::{Direct, direct, repairable};
use crate::http::{Call, Http};
use crate::links::{Link, Links};
use crate::model::{Found, Identity, InfoHash, Wanted};
use crate::nzb_keys::{NzbKeys, cache_keys};
use crate::pick::pick;
use crate::torbox::{Download, TorBox};

const POLL_INTERVAL: Duration = Duration::from_secs(5);
const CACHED_WAIT: Duration = Duration::from_secs(60);
const LINK_LIFETIME_SECONDS: i64 = 3 * 60 * 60;
pub const LINK_RESERVE_SECONDS: i64 = 90 * 60;
const MAX_NZB_BYTES: u64 = 64 * 1024 * 1024;
const HTTP_OK: u16 = 200;
const SECONDS_PER_HOUR: i64 = 60 * 60;
pub(crate) const TOUCH_RETRY_SECONDS: i64 = 6 * SECONDS_PER_HOUR;
pub(crate) const UNFINISHED_HOLD_SECONDS: i64 = 24 * SECONDS_PER_HOUR;
const MAX_TOUCHED: usize = 4096;
const LISTING_REUSE: Duration = Duration::from_secs(30);
const CLIENT_ERROR_FIRST: u16 = 400;
const CLIENT_ERROR_LAST: u16 = 499;
const STOPPED_REQUEST: &str = "the download request stopped";

async fn finished<T>(task: tokio::task::JoinHandle<Result<T, Error>>) -> Result<T, Error> {
    task.await
        .unwrap_or_else(|_| Err(Error::Transport(STOPPED_REQUEST.to_owned())))
}

const fn vanished(error: &Error) -> bool {
    matches!(
        error,
        Error::Api(_) | Error::Gone | Error::Status(CLIENT_ERROR_FIRST..=CLIENT_ERROR_LAST)
    )
}

pub(crate) struct Listing {
    pub(crate) asked: Instant,
    pub(crate) at: Instant,
    downloads: Arc<[Download]>,
}

#[derive(Default)]
pub(crate) struct Listings {
    pub(crate) known: HashMap<DownloadKind, Listing>,
    forgotten: HashMap<DownloadKind, Instant>,
}

impl Listings {
    pub(crate) fn keep(&mut self, kind: DownloadKind, asked: Instant, downloads: &Arc<[Download]>) {
        let forgotten_since = self
            .forgotten
            .get(&kind)
            .is_some_and(|forgotten| *forgotten >= asked);
        let newer_known = self
            .known
            .get(&kind)
            .is_some_and(|listing| listing.asked > asked);
        if !forgotten_since && !newer_known {
            self.known.insert(
                kind,
                Listing {
                    asked,
                    at: Instant::now(),
                    downloads: Arc::clone(downloads),
                },
            );
        }
    }

    pub(crate) fn forget(&mut self, kind: DownloadKind) {
        self.known.remove(&kind);
        self.forgotten.insert(kind, Instant::now());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Patience {
    Brief,
    Long,
}

pub enum Resolved<C: Connect> {
    Link(Link),
    Direct(Direct<C>),
}

impl<C: Connect> fmt::Debug for Resolved<C> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Link(link) => formatter.debug_tuple("Link").field(link).finish(),
            Self::Direct(direct) => formatter.debug_tuple("Direct").field(direct).finish(),
        }
    }
}

impl<C: Connect> Resolved<C> {
    pub fn into_link(self) -> Option<Link> {
        match self {
            Self::Link(link) => Some(link),
            Self::Direct(_) => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stored {
    Ready,
    Unfinished,
    Failed,
}

fn passing(error: &Error) -> bool {
    use crabby_usenet::Error as News;
    matches!(
        error,
        Error::Usenet(News::Io(_) | News::Timeout | News::Status(_) | News::Login | News::Busy)
    )
}

enum Usenet<C: Connect> {
    Download { id: i64, cached: bool },
    Direct(Direct<C>),
}

pub struct Resolver<H, C: Connect = NewsServer> {
    torbox: Arc<TorBox<H>>,
    http: Arc<H>,
    store: Arc<Store>,
    links: Links,
    nzb_keys: NzbKeys,
    touched: Mutex<HashMap<Identity, i64>>,
    listings: Mutex<Listings>,
    poll: Duration,
    direct: Option<Arc<Pool<C>>>,
}

impl<H: Http> Resolver<H> {
    pub fn new(http: Arc<H>, store: Arc<Store>) -> Self {
        Self {
            torbox: Arc::new(TorBox::new(Arc::clone(&http))),
            http,
            store,
            links: Links::new(cache::LINK_ENTRIES),
            nzb_keys: NzbKeys::default(),
            touched: Mutex::new(HashMap::new()),
            listings: Mutex::new(Listings::default()),
            poll: POLL_INTERVAL,
            direct: None,
        }
    }
}

impl<H: Http, C: Connect> Resolver<H, C> {
    pub fn forget(&self, found: &Found, wanted: Wanted) {
        self.links.remove(&(found.identity.clone(), wanted));
    }

    pub fn with_direct<D: Connect>(self, pool: Arc<Pool<D>>) -> Resolver<H, D> {
        Resolver {
            torbox: self.torbox,
            http: self.http,
            store: self.store,
            links: self.links,
            nzb_keys: self.nzb_keys,
            touched: self.touched,
            listings: self.listings,
            poll: self.poll,
            direct: Some(pool),
        }
    }

    pub const fn streams_usenet(&self) -> bool {
        self.direct.is_some()
    }

    fn fresh_listing(&self, kind: DownloadKind) -> Option<Arc<[Download]>> {
        let listings = self.listings.lock().unwrap_or_else(PoisonError::into_inner);
        listings
            .known
            .get(&kind)
            .filter(|listing| listing.at.elapsed() < LISTING_REUSE)
            .map(|listing| Arc::clone(&listing.downloads))
    }

    async fn refreshed_listing(&self, kind: DownloadKind) -> Result<Arc<[Download]>, Error> {
        let asked = Instant::now();
        let downloads: Arc<[Download]> = self.torbox.downloads(kind).await?.into();
        self.listings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .keep(kind, asked, &downloads);
        Ok(downloads)
    }

    async fn listing(&self, kind: DownloadKind) -> Result<Arc<[Download]>, Error> {
        match self.fresh_listing(kind) {
            Some(downloads) => Ok(downloads),
            None => self.refreshed_listing(kind).await,
        }
    }

    fn forget_listing(&self, kind: DownloadKind) {
        self.listings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .forget(kind);
    }

    pub async fn mark_cached(&self, found: &mut [Found]) -> Result<(), Error> {
        let torrents = self.mark_torrents(found).await;
        let usenet = self.mark_usenet(found).await;
        for item in found {
            item.preparing &= !item.cached;
        }
        torrents.and(usenet)
    }

    async fn mark_usenet(&self, found: &mut [Found]) -> Result<(), Error> {
        let mut owned = Vec::new();
        let mut remembered = Vec::new();
        for (index, item) in found.iter().enumerate() {
            let Identity::Nzb(identity) = &item.identity else {
                continue;
            };
            if let Some(added) = self
                .store
                .download_by_hash(DownloadKind::Usenet, identity)?
            {
                owned.push((index, added.remote_id));
            }
            if let Some(keys) = self.nzb_keys.get(identity) {
                remembered.push((index, keys));
            }
        }
        let mut result = Ok(());
        if !owned.is_empty() {
            match self.listing(DownloadKind::Usenet).await {
                Ok(downloads) => {
                    let unfinished: HashMap<i64, bool> = downloads
                        .iter()
                        .filter(|download| !download.failed)
                        .map(|download| (download.id, !download.ready))
                        .collect();
                    for (index, id) in owned {
                        match unfinished.get(&id) {
                            Some(true) => found[index].preparing = true,
                            Some(false) => found[index].cached = true,
                            None => {}
                        }
                    }
                }
                Err(error) => result = Err(error),
            }
        }
        let mut keys: Vec<String> = remembered
            .iter()
            .flat_map(|(_, keys)| keys.iter().cloned())
            .collect();
        keys.sort_unstable();
        keys.dedup();
        if !keys.is_empty() {
            match self.torbox.usenet_cached(&keys).await {
                Ok(cached) => {
                    for (index, keys) in remembered {
                        found[index].cached |= keys.iter().any(|key| cached.contains(key));
                    }
                }
                Err(error) => result = result.and(Err(error)),
            }
        }
        result
    }

    async fn mark_torrents(&self, found: &mut [Found]) -> Result<(), Error> {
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
        let (cached, listing) = tokio::join!(
            self.torbox.cached(&hashes),
            self.listing(DownloadKind::Torrent)
        );
        let cached = cached?;
        let listing = listing?;
        let mut unfinished: HashMap<&str, bool> = HashMap::new();
        for download in listing.iter().filter(|download| !download.failed) {
            *unfinished.entry(download.hash.as_str()).or_insert(true) &= !download.ready;
        }
        for item in found {
            let Identity::Torrent(hash) = item.identity else {
                continue;
            };
            match unfinished.get(hash.hex().as_str()) {
                Some(false) => item.cached = true,
                Some(true) => item.preparing = true,
                None => {}
            }
            item.cached |= cached.contains_key(&hash);
        }
        Ok(())
    }

    pub async fn resolve(
        &self,
        found: &Found,
        wanted: Wanted,
        now: i64,
        patience: Patience,
    ) -> Result<Resolved<C>, Error> {
        let key = (found.identity.clone(), wanted);
        if let Some(link) = self
            .links
            .get(&key, now.saturating_add(LINK_RESERVE_SECONDS))
        {
            self.store
                .use_download(link.kind, link.download, now)
                .await?;
            return Ok(Resolved::Link(link));
        }
        let (kind, id, cached) = match &found.identity {
            Identity::Torrent(hash) => (
                DownloadKind::Torrent,
                self.torrent(*hash, found.cached, now).await?,
                found.cached,
            ),
            Identity::Nzb(identity) => {
                match self.usenet(found, wanted, identity, now, patience).await? {
                    Usenet::Direct(direct) => return Ok(Resolved::Direct(direct)),
                    Usenet::Download { id, cached } => (DownloadKind::Usenet, id, cached),
                }
            }
        };
        let (wait, late) = match (cached, patience) {
            (true, _) => (CACHED_WAIT, Error::Timeout),
            (false, Patience::Long) => (torbox::UNCACHED_WAIT, Error::Timeout),
            (false, Patience::Brief) => (Duration::ZERO, Error::Preparing),
        };
        let download = self.ready(kind, id, wait, late).await?;
        let file = pick(&download.files, wanted, found.filename.as_deref()).ok_or(Error::NoFile)?;
        let url = self
            .torbox
            .link(kind, id, file.id)
            .await
            .inspect_err(|error| {
                if vanished(error) {
                    self.forget_listing(kind);
                }
            })?;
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
        Ok(Resolved::Link(link))
    }

    pub async fn keep(&self, link: &Link, now: i64) -> Result<(), Error> {
        Ok(self
            .store
            .use_download(link.kind, link.download, now)
            .await?)
    }

    fn owned_in(downloads: &[Download], hex: &str) -> Option<i64> {
        downloads
            .iter()
            .find(|download| download.hash == hex)
            .map(|download| download.id)
    }

    async fn owned(&self, hex: &str) -> Result<Option<i64>, Error> {
        Ok(Self::owned_in(
            &self.listing(DownloadKind::Torrent).await?,
            hex,
        ))
    }

    async fn owned_now(&self, hex: &str) -> Result<Option<i64>, Error> {
        Ok(Self::owned_in(
            &self.refreshed_listing(DownloadKind::Torrent).await?,
            hex,
        ))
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
        let torbox = Arc::clone(&self.torbox);
        let store = Arc::clone(&self.store);
        let recorded = hex.clone();
        let created = finished(tokio::spawn(async move {
            let (id, result) = match torbox.create_torrent(hash, cached).await {
                Ok(id) => (id, Ok(id)),
                Err(Error::Queued(queued)) => (-queued, Err(Error::Queued(queued))),
                Err(error) => return Err(error),
            };
            store
                .add_download(DownloadKind::Torrent, id, &recorded, now)
                .await?;
            result
        }))
        .await;
        self.forget_listing(DownloadKind::Torrent);
        match created {
            Err(error) if TorBox::<H>::is_duplicate(&error) => {
                let id = self.owned_now(&hex).await?.ok_or(error)?;
                self.adopt(&hex, id, now).await
            }
            created => created,
        }
    }

    pub async fn touch(&self, found: &Found, now: i64) -> Result<(), Error> {
        if found.cached || !self.claim_touch(&found.identity, now) {
            return Ok(());
        }
        match &found.identity {
            Identity::Torrent(hash) => match self.torrent(*hash, false, now).await {
                Ok(_) | Err(Error::Queued(_)) => Ok(()),
                Err(error) => Err(error),
            },
            Identity::Nzb(identity) => {
                if self.added_usenet(identity).await?.is_some() {
                    return Ok(());
                }
                let (nzb, cached) = self.grab(found, identity).await?;
                if !cached {
                    self.create_usenet(found, identity, nzb, false, now).await?;
                }
                Ok(())
            }
        }
    }

    fn claim_touch(&self, identity: &Identity, now: i64) -> bool {
        let recent = |at: &i64| now.saturating_sub(*at) < TOUCH_RETRY_SECONDS;
        let mut touched = self.touched.lock().unwrap_or_else(PoisonError::into_inner);
        if touched.get(identity).is_some_and(recent) {
            return false;
        }
        if touched.len() >= MAX_TOUCHED {
            touched.retain(|_, at| recent(at));
            if touched.len() >= MAX_TOUCHED {
                touched.clear();
            }
        }
        touched.insert(identity.clone(), now);
        true
    }

    async fn added_usenet(&self, identity: &str) -> Result<Option<(i64, Stored)>, Error> {
        let Some(added) = self
            .store
            .download_by_hash(DownloadKind::Usenet, identity)?
        else {
            return Ok(None);
        };
        match self
            .torbox
            .download(DownloadKind::Usenet, added.remote_id)
            .await
        {
            Ok(Some(download)) => {
                let state = if download.failed {
                    Stored::Failed
                } else if download.ready {
                    Stored::Ready
                } else {
                    Stored::Unfinished
                };
                return Ok(Some((added.remote_id, state)));
            }
            Ok(None) | Err(Error::Api(_)) => {}
            Err(error) => return Err(error),
        }
        self.store
            .remove_download(DownloadKind::Usenet, added.remote_id)
            .await?;
        Ok(None)
    }

    async fn grab(&self, found: &Found, identity: &str) -> Result<(Bytes, bool), Error> {
        let link = found.nzb.as_ref().ok_or(Error::NoLink)?;
        let reply = self
            .http
            .send(Call::get(link.route, link.url.clone(), MAX_NZB_BYTES).grab())
            .await?;
        if reply.status != HTTP_OK {
            return Err(Error::Status(reply.status));
        }
        let keys = cache_keys(&reply.body);
        let cached = self.usenet_cached(&keys).await;
        self.nzb_keys.insert(identity, keys);
        Ok((reply.body, cached))
    }

    async fn create_usenet(
        &self,
        found: &Found,
        identity: &str,
        nzb: Bytes,
        cached: bool,
        now: i64,
    ) -> Result<i64, Error> {
        let torbox = Arc::clone(&self.torbox);
        let store = Arc::clone(&self.store);
        let (title, identity) = (found.title.clone(), identity.to_owned());
        finished(tokio::spawn(async move {
            let id = torbox.create_usenet(nzb, &title, cached).await?;
            store
                .add_download(DownloadKind::Usenet, id, &identity, now)
                .await?;
            Ok(id)
        }))
        .await
    }

    async fn usenet(
        &self,
        found: &Found,
        wanted: Wanted,
        identity: &str,
        now: i64,
        patience: Patience,
    ) -> Result<Usenet<C>, Error> {
        let stored = self.added_usenet(identity).await?;
        if let Some((id, state)) = stored
            && (state == Stored::Ready
                || self.direct.is_none()
                || (state == Stored::Unfinished && patience == Patience::Long))
        {
            return Ok(Usenet::Download { id, cached: false });
        }
        let (nzb, cached) = match self.grab(found, identity).await {
            Ok(grabbed) => grabbed,
            Err(error) => {
                return match stored {
                    Some((id, Stored::Ready | Stored::Unfinished)) => {
                        Ok(Usenet::Download { id, cached: false })
                    }
                    Some((_, Stored::Failed)) | None => Err(error),
                };
            }
        };
        let failed = matches!(stored, Some((_, Stored::Failed)));
        if !cached && let Some(pool) = &self.direct {
            let hint = found.filename.as_deref();
            match direct(pool, &nzb, wanted, hint).await {
                Ok(direct) => return Ok(Usenet::Direct(direct)),
                Err(error @ Error::Incomplete(_)) => {
                    match stored {
                        Some((id, Stored::Failed)) => {
                            return Ok(Usenet::Download { id, cached: false });
                        }
                        Some(_) => return Err(Error::Repairing),
                        None => {}
                    }
                    if !repairable(pool, &nzb).await {
                        return Err(error);
                    }
                    let id = self.create_usenet(found, identity, nzb, false, now).await?;
                    return match patience {
                        Patience::Brief => Err(Error::Repairing),
                        Patience::Long => Ok(Usenet::Download { id, cached: false }),
                    };
                }
                Err(error) if failed && passing(&error) => return Err(error),
                Err(_) => {}
            }
        }
        match stored {
            Some((id, Stored::Failed)) if cached => {
                self.delete_checked(DownloadKind::Usenet, id).await?;
                self.store.remove_download(DownloadKind::Usenet, id).await?;
            }
            Some((id, _)) => return Ok(Usenet::Download { id, cached: false }),
            None => {}
        }
        let id = self
            .create_usenet(found, identity, nzb, cached, now)
            .await?;
        Ok(Usenet::Download { id, cached })
    }

    async fn usenet_cached(&self, keys: &[String]) -> bool {
        !keys.is_empty()
            && self
                .torbox
                .usenet_cached(keys)
                .await
                .is_ok_and(|cached| keys.iter().any(|key| cached.contains(key)))
    }

    async fn ready(
        &self,
        kind: DownloadKind,
        id: i64,
        wait: Duration,
        late: Error,
    ) -> Result<Download, Error> {
        if let Some(listed) = self.fresh_listing(kind).and_then(|downloads| {
            downloads
                .iter()
                .find(|download| download.id == id && download.ready && !download.failed)
                .cloned()
        }) {
            return Ok(listed);
        }
        let until = Instant::now() + wait;
        loop {
            match self.torbox.download(kind, id).await? {
                Some(download) if download.failed => {
                    if self.store.added_download(kind, id)?.is_some()
                        && self.delete_checked(kind, id).await.is_ok()
                    {
                        self.store.remove_download(kind, id).await?;
                    }
                    return Err(Error::Failed);
                }
                Some(download) if download.ready => return Ok(download),
                Some(_) => {}
                None => {
                    self.forget_listing(kind);
                    return Err(Error::Gone);
                }
            }
            if Instant::now() + self.poll > until {
                return Err(late);
            }
            sleep(self.poll).await;
        }
    }

    async fn finishing(&self, kind: DownloadKind, id: i64, used_at: i64, now: i64) -> bool {
        now.saturating_sub(used_at) < UNFINISHED_HOLD_SECONDS
            && self.torbox.download(kind, id).await.is_ok_and(|download| {
                download.is_some_and(|download| !download.ready && !download.failed)
            })
    }

    async fn delete_checked(&self, kind: DownloadKind, id: i64) -> Result<(), Error> {
        let deleted = self.torbox.delete(kind, id).await;
        self.forget_listing(kind);
        let Err(error) = deleted else {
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
            let Some(current) = self
                .store
                .added_download(kind, remote_id)?
                .filter(|row| row.used_at < cutoff)
            else {
                continue;
            };
            let target = if remote_id < 0 {
                match self.owned_now(&download.hash).await {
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
                if self.finishing(kind, id, current.used_at, now).await {
                    if remote_id < 0 {
                        self.store.remove_download(kind, remote_id).await?;
                        self.store
                            .add_download(kind, id, &download.hash, current.used_at)
                            .await?;
                    }
                    continue;
                }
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
