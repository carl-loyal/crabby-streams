use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use crabby_media::MediaInfo;
use crabby_pipeline::Spans;
use crabby_sources::{Found, Identity, Wanted};
use crabby_store::Store;

const FORMAT: u32 = 3;
const MAX_KNOWN: usize = 64;

type Stored = (MediaInfo, Vec<u64>, Vec<(u64, u64)>, Vec<u64>);

pub struct Probed {
    pub info: MediaInfo,
    pub keyframes: Vec<Duration>,
    pub points: Vec<(Duration, u64)>,
    pub cues: Vec<Duration>,
    pub spans: Option<Arc<Spans>>,
}

struct Known {
    info: MediaInfo,
    keyframes: Vec<Duration>,
    points: Vec<(Duration, u64)>,
    cues: Vec<Duration>,
    spans: Weak<Spans>,
}

pub struct Probes {
    store: Arc<Store>,
    known: Mutex<HashMap<String, Known>>,
}

impl Probes {
    pub fn new(store: Arc<Store>) -> Self {
        Self {
            store,
            known: Mutex::new(HashMap::new()),
        }
    }

    fn known(&self) -> MutexGuard<'_, HashMap<String, Known>> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn key(found: &Found, wanted: Wanted, size: u64) -> String {
        let identity = match &found.identity {
            Identity::Torrent(hash) => hash.hex(),
            Identity::Nzb(identity) => identity.clone(),
        };
        let wanted = match wanted {
            Wanted::Movie => "movie".to_owned(),
            Wanted::Episode {
                season,
                episode,
                absolute,
            } => format!("{season}x{episode}a{}", absolute.unwrap_or_default()),
        };
        format!(
            "probe/{FORMAT}/{identity}/{wanted}/{size}/{}",
            found.filename.as_deref().unwrap_or_default()
        )
    }

    pub fn get(&self, key: &str) -> Option<Probed> {
        if let Some(known) = self.known().get(key) {
            return Some(Probed {
                info: known.info.clone(),
                keyframes: known.keyframes.clone(),
                points: known.points.clone(),
                cues: known.cues.clone(),
                spans: known.spans.upgrade(),
            });
        }
        let data = match self.store.probe(key) {
            Ok(data) => data?,
            Err(error) => {
                eprintln!("{}: a saved probe cannot be read: {error}", crate::NAME);
                return None;
            }
        };
        let (info, keyframes, points, cues): Stored = serde_json::from_slice(&data).ok()?;
        Some(Probed {
            info,
            keyframes: times(keyframes),
            points: points
                .into_iter()
                .map(|(time, position)| (Duration::from_micros(time), position))
                .collect(),
            cues: times(cues),
            spans: None,
        })
    }

    pub fn remember(&self, key: &str, probed: &Probed, spans: &Arc<Spans>, save: bool, now: i64) {
        {
            let mut known = self.known();
            if known.len() >= MAX_KNOWN && !known.contains_key(key) {
                known.retain(|_, entry| entry.spans.strong_count() > 0);
                if known.len() >= MAX_KNOWN {
                    known.clear();
                }
            }
            known.insert(
                key.to_owned(),
                Known {
                    info: probed.info.clone(),
                    keyframes: probed.keyframes.clone(),
                    points: probed.points.clone(),
                    cues: probed.cues.clone(),
                    spans: Arc::downgrade(spans),
                },
            );
        }
        if !save {
            return;
        }
        let saved = serde_json::to_vec(&(
            &probed.info,
            micros(&probed.keyframes),
            probed
                .points
                .iter()
                .map(|(time, position)| (micro(*time), *position))
                .collect::<Vec<_>>(),
            micros(&probed.cues),
        ))
        .map_err(|error| error.to_string())
        .and_then(|data| {
            self.store
                .put_probe(key, data.into(), now)
                .map_err(|error| error.to_string())
        });
        if let Err(error) = saved {
            eprintln!("{}: a probe cannot be saved: {error}", crate::NAME);
        }
    }
}

fn micro(time: Duration) -> u64 {
    u64::try_from(time.as_micros()).unwrap_or(u64::MAX)
}

fn micros(times: &[Duration]) -> Vec<u64> {
    times.iter().copied().map(micro).collect()
}

fn times(micros: Vec<u64>) -> Vec<Duration> {
    micros.into_iter().map(Duration::from_micros).collect()
}
