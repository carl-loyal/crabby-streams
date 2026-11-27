use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Mutex, MutexGuard};

use crabby_config::quick_connect::{ATTEMPTS_PER_MINUTE, CODE_LIFETIME};
use crabby_store::UserId;

use crate::{Client, Error, random};

const SECRET_BYTES: usize = 32;
const MAX_PENDING_REQUESTS: usize = 1024;
const MAX_CODE_TRIES: usize = 16;
const RATE_WINDOW_SECONDS: i64 = 60;

#[derive(Clone)]
pub struct Status {
    pub secret: String,
    pub code: String,
    pub client: Client,
    pub created: i64,
    pub authorized: bool,
}

impl fmt::Debug for Status {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Status")
            .field("client", &self.client)
            .field("created", &self.created)
            .field("authorized", &self.authorized)
            .finish_non_exhaustive()
    }
}

struct Pending {
    code: String,
    client: Client,
    created: i64,
    user: Option<UserId>,
}

impl Pending {
    fn status(&self, secret: &str) -> Status {
        Status {
            secret: secret.to_owned(),
            code: self.code.clone(),
            client: self.client.clone(),
            created: self.created,
            authorized: self.user.is_some(),
        }
    }
}

#[derive(Default)]
struct State {
    requests: HashMap<String, Pending>,
    codes: HashMap<String, String>,
    attempts: HashMap<UserId, VecDeque<i64>>,
}

impl State {
    fn prune(&mut self, now: i64) {
        let lifetime = lifetime();
        let codes = &mut self.codes;
        self.requests.retain(|_, pending| {
            let live = now - pending.created < lifetime;
            if !live {
                codes.remove(&pending.code);
            }
            live
        });
        self.attempts.retain(|_, times| {
            while times
                .front()
                .is_some_and(|time| now - time >= RATE_WINDOW_SECONDS)
            {
                times.pop_front();
            }
            !times.is_empty()
        });
    }
}

fn lifetime() -> i64 {
    i64::try_from(CODE_LIFETIME.as_secs()).unwrap_or(i64::MAX)
}

#[derive(Default)]
pub struct QuickConnect {
    state: Mutex<State>,
}

pub struct Redeemed {
    pub user: UserId,
    pub client: Client,
}

impl QuickConnect {
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn initiate(&self, client: Client, now: i64) -> Result<Status, Error> {
        let mut state = self.state();
        state.prune(now);
        if state.requests.len() >= MAX_PENDING_REQUESTS {
            return Err(Error::Busy);
        }
        let mut code = None;
        for _ in 0..MAX_CODE_TRIES {
            let candidate = random::digits()?;
            if !state.codes.contains_key(&candidate) {
                code = Some(candidate);
                break;
            }
        }
        let code = code.ok_or(Error::Busy)?;
        let secret = random::hex(&random::bytes::<SECRET_BYTES>()?);
        let pending = Pending {
            code: code.clone(),
            client,
            created: now,
            user: None,
        };
        let status = pending.status(&secret);
        state.codes.insert(code, secret.clone());
        state.requests.insert(secret, pending);
        Ok(status)
    }

    pub fn status(&self, secret: &str, now: i64) -> Option<Status> {
        let mut state = self.state();
        state.prune(now);
        state
            .requests
            .get(secret)
            .map(|pending| pending.status(secret))
    }

    pub fn authorize(&self, code: &str, user: UserId, now: i64) -> Result<Client, Error> {
        let mut state = self.state();
        state.prune(now);
        let attempts = state.attempts.entry(user).or_default();
        if attempts.len() >= ATTEMPTS_PER_MINUTE as usize {
            return Err(Error::TooManyAttempts);
        }
        attempts.push_back(now);
        let secret = state
            .codes
            .get(code.trim())
            .ok_or(Error::UnknownCode)?
            .clone();
        let pending = state.requests.get_mut(&secret).ok_or(Error::UnknownCode)?;
        if pending.user.is_some() {
            return Err(Error::UnknownCode);
        }
        pending.user = Some(user);
        Ok(pending.client.clone())
    }

    pub fn remove_user(&self, user: UserId) {
        let mut state = self.state();
        let State {
            requests, codes, ..
        } = &mut *state;
        requests.retain(|_, pending| {
            let keep = pending.user != Some(user);
            if !keep {
                codes.remove(&pending.code);
            }
            keep
        });
    }

    pub fn redeem(&self, secret: &str, now: i64) -> Result<Redeemed, Error> {
        let mut state = self.state();
        state.prune(now);
        let user = state
            .requests
            .get(secret)
            .ok_or(Error::UnknownCode)?
            .user
            .ok_or(Error::NotAuthorized)?;
        let pending = state.requests.remove(secret).ok_or(Error::UnknownCode)?;
        state.codes.remove(&pending.code);
        Ok(Redeemed {
            user,
            client: pending.client,
        })
    }
}
