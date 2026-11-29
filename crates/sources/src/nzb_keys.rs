use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard};

use btls::hash::{MessageDigest, hash};

use crate::model::hex;
use crate::nzb::parse_nzb;

const MAX_MESSAGE_KEYS: usize = 4;
const MAX_REMEMBERED_NZBS: usize = 4096;

fn md5(bytes: &[u8]) -> Option<String> {
    hash(MessageDigest::md5(), bytes)
        .ok()
        .map(|digest| hex(&digest))
}

pub fn cache_keys(nzb: &[u8]) -> Vec<String> {
    let mut keys: Vec<String> = md5(nzb).into_iter().collect();
    if let Ok(files) = parse_nzb(&String::from_utf8_lossy(nzb)) {
        keys.extend(
            files
                .iter()
                .filter_map(|file| file.segments.first())
                .take(MAX_MESSAGE_KEYS)
                .filter_map(|segment| md5(segment.id.as_bytes())),
        );
    }
    keys.sort_unstable();
    keys.dedup();
    keys
}

#[derive(Default)]
struct Inner {
    keys: HashMap<String, Vec<String>>,
    order: VecDeque<String>,
}

#[derive(Default)]
pub struct NzbKeys {
    inner: Mutex<Inner>,
}

impl NzbKeys {
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn get(&self, identity: &str) -> Option<Vec<String>> {
        self.inner().keys.get(identity).cloned()
    }

    pub fn insert(&self, identity: &str, keys: Vec<String>) {
        let mut inner = self.inner();
        if inner.keys.insert(identity.to_owned(), keys).is_some() {
            return;
        }
        inner.order.push_back(identity.to_owned());
        while inner.order.len() > MAX_REMEMBERED_NZBS {
            if let Some(oldest) = inner.order.pop_front() {
                inner.keys.remove(&oldest);
            }
        }
    }
}
