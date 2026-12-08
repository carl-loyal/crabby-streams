use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use crabby_config::credentials::Secret;
use crabby_store::{Device, NewDevice, Store, User, UserId};
use tokio::sync::Mutex as AsyncMutex;

use crate::claims::Warning;
use crate::oidc::{Identity, Login, Oidc, Transport};
use crate::quick_connect::{QuickConnect, Status};
use crate::sessions::Sessions;
use crate::{Client, DeviceToken, Error, base64url, token_hash};

const LOGIN_PURPOSE: &str = "login";

pub struct Auth<T> {
    store: Arc<Store>,
    oidc: Oidc<T>,
    quick_connect: QuickConnect,
    sessions: Sessions,
    refreshing: AsyncMutex<()>,
    unsaved: Mutex<HashMap<UserId, Secret>>,
}

pub struct LoginStart {
    pub url: String,
    pub state: String,
    pub cookie: String,
}

impl fmt::Debug for LoginStart {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("LoginStart").finish_non_exhaustive()
    }
}

fn same(left: &str, right: &str) -> bool {
    left.len() == right.len() && btls::memcmp::eq(left.as_bytes(), right.as_bytes())
}

pub struct Linked {
    pub user: User,
    pub session: String,
    pub warnings: Vec<Warning>,
}

impl fmt::Debug for Linked {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Linked")
            .field("user", &self.user.id)
            .field("warnings", &self.warnings)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub struct Authenticated {
    pub user: User,
    pub device_id: String,
    pub token: DeviceToken,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refreshed {
    Updated { warnings: Vec<Warning> },
    NoToken,
    Revoked,
}

impl<T: Transport> Auth<T> {
    pub fn new(store: Arc<Store>, transport: T, client_secret: Secret) -> Self {
        Self {
            store,
            oidc: Oidc::new(transport, client_secret),
            quick_connect: QuickConnect::new(),
            sessions: Sessions::default(),
            refreshing: AsyncMutex::new(()),
            unsaved: Mutex::new(HashMap::new()),
        }
    }

    #[cfg(test)]
    pub(crate) fn accept(&mut self, algorithms: &'static [crabby_config::SigningAlgorithm]) {
        self.oidc.algorithms = algorithms;
    }

    fn unsaved(&self) -> MutexGuard<'_, HashMap<UserId, Secret>> {
        self.unsaved
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn sessions(&self) -> &Sessions {
        &self.sessions
    }

    pub fn quick_connect(&self) -> &QuickConnect {
        &self.quick_connect
    }

    pub async fn begin_login(&self, now: i64) -> Result<LoginStart, Error> {
        let (url, login) = self.oidc.begin(now).await?;
        let sealed = self.store.seal(LOGIN_PURPOSE, login.to_text().as_bytes())?;
        Ok(LoginStart {
            url,
            state: login.state,
            cookie: base64url::encode(&sealed),
        })
    }

    fn open_login(&self, cookie: &str, state: &str) -> Result<Login, Error> {
        let login = base64url::decode(cookie)
            .and_then(|sealed| self.store.unseal(LOGIN_PURPOSE, &sealed).ok())
            .and_then(|text| String::from_utf8(text).ok())
            .and_then(|text| Login::parse(&text))
            .ok_or(Error::UnknownLogin)?;
        if !same(&login.state, state) {
            return Err(Error::UnknownLogin);
        }
        Ok(login)
    }

    async fn save_token(&self, user: UserId, token: Secret, now: i64) {
        match self.store.set_refresh_token(user, Some(&token), now).await {
            Ok(()) => {
                self.unsaved().remove(&user);
            }
            Err(error) => {
                eprintln!(
                    "crabby-auth: the refresh token of user {} is kept in memory: {error}",
                    user.0
                );
                self.unsaved().insert(user, token);
            }
        }
    }

    async fn upsert(&self, identity: &Identity, now: i64) -> Result<User, Error> {
        Ok(self
            .store
            .upsert_user(
                &identity.subject,
                &identity.name,
                &identity.preferences.to_json(),
                now,
            )
            .await?)
    }

    pub async fn finish_login(
        &self,
        cookie: &str,
        state: &str,
        code: &str,
        now: i64,
    ) -> Result<Linked, Error> {
        let login = self.open_login(cookie, state)?;
        let mut identity = self.oidc.finish(&login, code, now).await?;
        let token = identity.refresh_token.take().ok_or(Error::Provider(
            "the identity provider gave no refresh token",
        ))?;
        let user = {
            let _guard = self.refreshing.lock().await;
            let user = self.upsert(&identity, now).await?;
            self.save_token(user.id, token, now).await;
            user
        };
        let session = self.sessions.create(user.id, now)?;
        Ok(Linked {
            user,
            session,
            warnings: identity.warnings,
        })
    }

    pub async fn refresh(&self, user: UserId, now: i64) -> Result<Refreshed, Error> {
        let _guard = self.refreshing.lock().await;
        let Some(stored) = self.store.user(user)? else {
            return Ok(Refreshed::NoToken);
        };
        let unsaved = self.unsaved().remove(&user);
        let in_memory = unsaved.is_some();
        let token = match unsaved {
            Some(token) => token,
            None => match self.store.refresh_token(user)? {
                Some(token) => token,
                None => return Ok(Refreshed::NoToken),
            },
        };
        match self.oidc.refresh(&stored.subject, &token, now).await {
            Ok(mut identity) => {
                let rotated = identity.refresh_token.take();
                match rotated {
                    Some(rotated) => self.save_token(user, rotated, now).await,
                    None if in_memory => self.save_token(user, token, now).await,
                    None => {}
                }
                if identity.claims_known {
                    self.upsert(&identity, now).await?;
                }
                Ok(Refreshed::Updated {
                    warnings: identity.warnings,
                })
            }
            Err(Error::Revoked) => {
                self.revoke_user(user, now).await?;
                Ok(Refreshed::Revoked)
            }
            Err(error) => {
                if in_memory {
                    self.save_token(user, token, now).await;
                }
                Err(error)
            }
        }
    }

    async fn revoke_user(&self, user: UserId, now: i64) -> Result<(), Error> {
        self.unsaved().remove(&user);
        self.quick_connect.remove_user(user);
        self.store.revoke_devices(user).await?;
        self.store
            .set_refresh_token(user, None::<&Secret>, now)
            .await?;
        self.sessions.remove_user(user);
        Ok(())
    }

    pub fn initiate(&self, client: Client, now: i64) -> Result<Status, Error> {
        if client.device_id.is_empty() {
            return Err(Error::NotAuthorized);
        }
        self.quick_connect.initiate(client, now)
    }

    pub fn authorize(&self, user: UserId, code: &str, now: i64) -> Result<Client, Error> {
        self.quick_connect.authorize(code, user, now)
    }

    pub async fn authenticate(&self, secret: &str, now: i64) -> Result<Authenticated, Error> {
        let redeemed = self.quick_connect.redeem(secret, now)?;
        let user = self
            .store
            .user(redeemed.user)?
            .ok_or(Error::NotAuthorized)?;
        let linked =
            self.unsaved().contains_key(&user.id) || self.store.refresh_token(user.id)?.is_some();
        if !linked {
            return Err(Error::NotAuthorized);
        }
        let token = self.issue(user.id, &redeemed.client, now).await?;
        Ok(Authenticated {
            user,
            device_id: redeemed.client.device_id,
            token,
        })
    }

    pub async fn issue(
        &self,
        user: UserId,
        client: &Client,
        now: i64,
    ) -> Result<DeviceToken, Error> {
        if client.device_id.is_empty() {
            return Err(Error::NotAuthorized);
        }
        let token = DeviceToken::generate()?;
        self.store
            .put_device(
                NewDevice {
                    user,
                    device_id: &client.device_id,
                    name: &client.device_name,
                    client: &client.app_name,
                    version: &client.app_version,
                    token_hash: token.hash(),
                },
                now,
            )
            .await?;
        Ok(token)
    }

    pub fn device(&self, token: &str, now: i64) -> Result<Option<(User, Device)>, Error> {
        let hash = token_hash(token);
        let Some(device) = self.store.device_by_token(&hash)? else {
            return Ok(None);
        };
        let Some(user) = self.store.user(device.user)? else {
            return Ok(None);
        };
        self.store.touch_device(&hash, now)?;
        Ok(Some((user, device)))
    }

    pub async fn logout(&self, token: &str) -> Result<bool, Error> {
        let Some(device) = self.store.device_by_token(&token_hash(token))? else {
            return Ok(false);
        };
        self.store
            .revoke_device(device.user, &device.device_id)
            .await?;
        Ok(true)
    }
}
