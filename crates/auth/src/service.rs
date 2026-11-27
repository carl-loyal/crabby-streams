use std::fmt;
use std::sync::Arc;

use crabby_config::credentials::Secret;
use crabby_store::{Device, NewDevice, Store, User, UserId};
use tokio::sync::Mutex as AsyncMutex;

use crate::claims::Warning;
use crate::oidc::{Identity, LoginStart, Oidc, Transport};
use crate::quick_connect::{QuickConnect, Status};
use crate::sessions::Sessions;
use crate::{Client, DeviceToken, Error, token_hash};

pub struct Auth<T> {
    store: Arc<Store>,
    oidc: Oidc<T>,
    quick_connect: QuickConnect,
    sessions: Sessions,
    refreshing: AsyncMutex<()>,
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
    pub fn new(store: Arc<Store>, transport: T) -> Self {
        Self {
            store,
            oidc: Oidc::new(transport),
            quick_connect: QuickConnect::new(),
            sessions: Sessions::default(),
            refreshing: AsyncMutex::new(()),
        }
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
        self.oidc.begin(now).await
    }

    async fn apply(&self, identity: &Identity, now: i64) -> Result<User, Error> {
        let user = self
            .store
            .upsert_user(
                &identity.subject,
                &identity.name,
                &identity.preferences.to_json(),
                now,
            )
            .await?;
        if let Some(token) = &identity.refresh_token {
            self.store
                .set_refresh_token(user.id, Some(token), now)
                .await?;
        }
        Ok(user)
    }

    pub async fn finish_login(&self, state: &str, code: &str, now: i64) -> Result<Linked, Error> {
        let identity = self.oidc.finish(state, code, now).await?;
        let user = {
            let _guard = self.refreshing.lock().await;
            self.apply(&identity, now).await?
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
        let Some(token) = self.store.refresh_token(user)? else {
            return Ok(Refreshed::NoToken);
        };
        match self.oidc.refresh(&stored.subject, &token, now).await {
            Ok(identity) => {
                self.apply(&identity, now).await?;
                Ok(Refreshed::Updated {
                    warnings: identity.warnings,
                })
            }
            Err(Error::Revoked) => {
                self.revoke_user(user, now).await?;
                Ok(Refreshed::Revoked)
            }
            Err(error) => Err(error),
        }
    }

    async fn revoke_user(&self, user: UserId, now: i64) -> Result<(), Error> {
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
        let token = DeviceToken::generate()?;
        let client = &redeemed.client;
        self.store
            .put_device(
                NewDevice {
                    user: user.id,
                    device_id: &client.device_id,
                    name: &client.device_name,
                    client: &client.app_name,
                    version: &client.app_version,
                    token_hash: token.hash(),
                },
                now,
            )
            .await?;
        Ok(Authenticated {
            user,
            device_id: redeemed.client.device_id,
            token,
        })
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
