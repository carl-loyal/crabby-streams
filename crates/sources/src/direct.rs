use std::cmp::Reverse;
use std::fmt;
use std::sync::Arc;

use crabby_egress::Bytes;
use crabby_usenet::{
    Connect, Error as UsenetError, Kind, Media, Pool, missing, open, recovery_blocks, sets,
    stat_all,
};

use crate::Error;
use crate::model::Wanted;
use crate::nzb::parse_nzb;
use crate::pick::{is_video, pick_with};
use crate::torbox::RemoteFile;

const MAX_SETS: usize = 3;
const MIN_UNNAMED_VIDEO_BYTES: u64 = 50 * 1024 * 1024;

pub struct Direct<C: Connect> {
    pool: Arc<Pool<C>>,
    media: Media,
}

impl<C: Connect> fmt::Debug for Direct<C> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Direct")
            .field("name", &self.media.name())
            .field("size", &self.media.size())
            .finish_non_exhaustive()
    }
}

impl<C: Connect> Direct<C> {
    pub fn name(&self) -> &str {
        self.media.name()
    }

    pub fn size(&self) -> u64 {
        self.media.size()
    }

    pub fn into_parts(self) -> (Arc<Pool<C>>, Media) {
        (self.pool, self.media)
    }

    pub async fn read(&self, offset: u64, max: usize) -> Result<Bytes, Error> {
        self.media
            .read(&self.pool, offset, max)
            .await
            .map_err(Error::Usenet)
    }
}

pub async fn repairable<C: Connect>(pool: &Arc<Pool<C>>, nzb: &[u8]) -> bool {
    let Ok(files) = parse_nzb(&String::from_utf8_lossy(nzb)) else {
        return false;
    };
    let ids: Vec<String> = files
        .iter()
        .filter(|file| recovery_blocks(std::slice::from_ref(file)) > 0)
        .filter_map(|file| file.segments.first().map(|segment| segment.id.clone()))
        .collect();
    let count = ids.len();
    count > 0 && stat_all(pool, ids).await.is_ok_and(|gone| gone < count)
}

pub async fn direct<C: Connect>(
    pool: &Arc<Pool<C>>,
    nzb: &[u8],
    wanted: Wanted,
    hint: Option<&str>,
) -> Result<Direct<C>, Error> {
    let files = parse_nzb(&String::from_utf8_lossy(nzb))?;
    let mut candidates = sets(&files);
    candidates.sort_by_key(|set| Reverse(set.encoded_size));
    let mut last = Error::NoFile;
    for set in candidates.iter().take(MAX_SETS) {
        let opened = match open(pool, &files, set).await {
            Ok(opened) => opened,
            Err(UsenetError::Missing) => {
                last = Error::Incomplete(1);
                continue;
            }
            Err(error) => {
                if !matches!(last, Error::Incomplete(_)) {
                    last = Error::Usenet(error);
                }
                continue;
            }
        };
        let entries: Vec<RemoteFile> = opened
            .entries
            .iter()
            .enumerate()
            .map(|(index, entry)| RemoteFile {
                id: i64::try_from(index).unwrap_or(i64::MAX),
                name: entry.name.clone(),
                size: entry.size,
            })
            .collect();
        let unnamed = set.kind == Kind::Unknown;
        let video =
            |file: &RemoteFile| is_video(file) || (unnamed && file.size >= MIN_UNNAMED_VIDEO_BYTES);
        let Some(chosen) = pick_with(&entries, wanted, hint, video) else {
            if let Some(refused) = opened.refused
                && !matches!(last, Error::Incomplete(_))
            {
                last = Error::Usenet(refused);
            }
            continue;
        };
        let index = usize::try_from(chosen.id).map_err(|_| Error::NoFile)?;
        let media = opened.media(index).map_err(Error::Usenet)?;
        let gone = missing(pool, &media).await.map_err(Error::Usenet)?;
        if gone > 0 {
            return Err(Error::Incomplete(gone));
        }
        return Ok(Direct {
            pool: Arc::clone(pool),
            media,
        });
    }
    Err(last)
}
