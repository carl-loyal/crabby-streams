use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, MutexGuard};

use crabby_store::{TokenHash, UserId};

use crate::{Error, random, token_hash};

const SESSION_BYTES: usize = 32;
const SESSION_LIFETIME_SECONDS: i64 = 12 * 60 * 60;
const MAX_SESSIONS: usize = 1024;

#[derive(Clone)]
pub struct HelperSession {
    pub user: UserId,
    pub csrf: String,
    pub created: i64,
}

impl fmt::Debug for HelperSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HelperSession")
            .field("user", &self.user)
            .field("created", &self.created)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
pub struct Sessions {
    sessions: Mutex<HashMap<TokenHash, HelperSession>>,
}

impl Sessions {
    fn sessions(&self) -> MutexGuard<'_, HashMap<TokenHash, HelperSession>> {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn prune(sessions: &mut HashMap<TokenHash, HelperSession>, now: i64) {
        sessions.retain(|_, session| now - session.created < SESSION_LIFETIME_SECONDS);
    }

    pub fn create(&self, user: UserId, now: i64) -> Result<String, Error> {
        let token = random::url_token::<SESSION_BYTES>()?;
        let csrf = random::url_token::<SESSION_BYTES>()?;
        let mut sessions = self.sessions();
        Self::prune(&mut sessions, now);
        if sessions.len() >= MAX_SESSIONS {
            let oldest = sessions
                .iter()
                .min_by_key(|(_, session)| session.created)
                .map(|(key, _)| *key);
            if let Some(oldest) = oldest {
                sessions.remove(&oldest);
            }
        }
        sessions.insert(
            token_hash(&token),
            HelperSession {
                user,
                csrf,
                created: now,
            },
        );
        Ok(token)
    }

    pub fn get(&self, token: &str, now: i64) -> Option<HelperSession> {
        let mut sessions = self.sessions();
        Self::prune(&mut sessions, now);
        sessions.get(&token_hash(token)).cloned()
    }

    pub fn remove(&self, token: &str) {
        self.sessions().remove(&token_hash(token));
    }

    pub fn remove_user(&self, user: UserId) {
        self.sessions().retain(|_, session| session.user != user);
    }

    pub fn lifetime_seconds() -> i64 {
        SESSION_LIFETIME_SECONDS
    }
}
