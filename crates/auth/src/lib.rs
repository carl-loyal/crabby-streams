pub mod base64url;
mod claims;
mod client;
mod jwt;
mod oidc;
mod quick_connect;
mod random;
mod service;
mod sessions;

use std::fmt;

pub use claims::{Category, Preferences, Warning, preferences};
pub use client::{Authorization, Client, clean_field};
pub use oidc::{Egress, Identity, Login, Oidc, Reply, Transport, login_timeout, redirect_uri};
pub use quick_connect::{QuickConnect, Redeemed, Status};
pub use service::{Auth, Authenticated, Linked, LoginStart, Refreshed};
pub use sessions::{HelperSession, Sessions};

const DEVICE_TOKEN_BYTES: usize = 32;

#[derive(Debug)]
pub enum Error {
    Random,
    Transport(String),
    Provider(&'static str),
    Token(&'static str),
    Busy,
    UnknownLogin,
    Expired,
    Revoked,
    UnknownCode,
    NotAuthorized,
    TooManyAttempts,
    Store(crabby_store::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Random => formatter.write_str("the random generator failed"),
            Self::Transport(reason) => {
                write!(
                    formatter,
                    "the identity provider is not reachable: {reason}"
                )
            }
            Self::Provider(reason) | Self::Token(reason) => formatter.write_str(reason),
            Self::Busy => formatter.write_str("too many requests are pending"),
            Self::UnknownLogin => formatter.write_str("the login is unknown"),
            Self::Expired => formatter.write_str("the login has expired"),
            Self::Revoked => formatter.write_str("the identity provider revoked the user"),
            Self::UnknownCode => formatter.write_str("the code is not valid"),
            Self::NotAuthorized => formatter.write_str("the code is not authorized"),
            Self::TooManyAttempts => formatter.write_str("too many attempts"),
            Self::Store(error) => write!(formatter, "the store failed: {error}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<crabby_store::Error> for Error {
    fn from(error: crabby_store::Error) -> Self {
        Self::Store(error)
    }
}

pub struct DeviceToken(String);

impl DeviceToken {
    pub fn generate() -> Result<Self, Error> {
        Ok(Self(random::hex(&random::bytes::<DEVICE_TOKEN_BYTES>()?)))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn hash(&self) -> crabby_store::TokenHash {
        token_hash(&self.0)
    }
}

impl fmt::Debug for DeviceToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("DeviceToken(hidden)")
    }
}

pub fn token_hash(token: &str) -> crabby_store::TokenHash {
    btls::sha::sha256(token.as_bytes())
}

#[cfg(test)]
mod tests;
