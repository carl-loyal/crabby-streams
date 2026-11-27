use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};

use crabby_config::credentials::Secret;
use crabby_config::oidc;
use crabby_egress::{Credentialed, Method};
use serde_json::{Map, Value};
use tokio::sync::{Mutex as AsyncMutex, OnceCell};
use url::Url;

use crate::claims::{Preferences, Warning, preferences};
use crate::jwt::{self, Key, TokenError};
use crate::{Error, base64url, random};

const DISCOVERY_PATH: &str = "/.well-known/openid-configuration";
const CALLBACK_PATH: &str = "/link/callback";
const CODE_CHALLENGE_METHOD: &str = "S256";
const RESPONSE_TYPE: &str = "code";
const AUTHORIZATION_CODE: &str = "authorization_code";
const REFRESH_TOKEN: &str = "refresh_token";
const INVALID_GRANT: &str = "invalid_grant";
const CLOCK_SKEW_SECONDS: i64 = 60;
const KEY_REFETCH_SECONDS: i64 = 60;
const MAX_PENDING_LOGINS: usize = 256;
const RANDOM_BYTES: usize = 32;
const HTTP_BAD_REQUEST: u16 = 400;
const HTTP_UNAUTHORIZED: u16 = 401;

#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    pub body: Value,
}

impl Reply {
    fn success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    fn error_code(&self) -> Option<&str> {
        self.body.get("error").and_then(Value::as_str)
    }
}

pub trait Transport: Send + Sync {
    fn get(
        &self,
        url: &str,
        bearer: Option<&Secret>,
    ) -> impl Future<Output = Result<Reply, Error>> + Send;

    fn post_form(
        &self,
        url: &str,
        form: &[(&str, &str)],
    ) -> impl Future<Output = Result<Reply, Error>> + Send;
}

impl<T: Transport> Transport for Arc<T> {
    fn get(
        &self,
        url: &str,
        bearer: Option<&Secret>,
    ) -> impl Future<Output = Result<Reply, Error>> + Send {
        self.as_ref().get(url, bearer)
    }

    fn post_form(
        &self,
        url: &str,
        form: &[(&str, &str)],
    ) -> impl Future<Output = Result<Reply, Error>> + Send {
        self.as_ref().post_form(url, form)
    }
}

pub struct Egress {
    client: Credentialed,
}

impl Egress {
    pub fn new(client_secret: Secret) -> Result<Self, Error> {
        Ok(Self {
            client: Credentialed::oidc(client_secret).map_err(transport)?,
        })
    }
}

fn transport(error: crabby_egress::Error) -> Error {
    Error::Transport(error.to_string())
}

async fn reply(response: crabby_egress::Response) -> Result<Reply, Error> {
    let status = response.status().as_u16();
    let bytes = response.bytes().await.map_err(transport)?;
    Ok(Reply {
        status,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    })
}

impl Transport for Egress {
    async fn get(&self, url: &str, bearer: Option<&Secret>) -> Result<Reply, Error> {
        let request = match bearer {
            Some(token) => self.client.with_bearer(Method::GET, url, token),
            None => self.client.public(Method::GET, url),
        }
        .map_err(transport)?;
        reply(request.send().await.map_err(transport)?).await
    }

    async fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<Reply, Error> {
        let request = self.client.post(url).map_err(transport)?.form(form);
        reply(request.send().await.map_err(transport)?).await
    }
}

struct Endpoints {
    authorization: String,
    token: String,
    userinfo: Option<String>,
    keys: String,
}

#[derive(Default)]
struct KeySet {
    keys: Vec<Key>,
    fetched: Option<i64>,
}

struct PendingLogin {
    verifier: String,
    nonce: String,
    started: i64,
}

pub struct LoginStart {
    pub url: String,
    pub state: String,
}

impl fmt::Debug for LoginStart {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("LoginStart").finish_non_exhaustive()
    }
}

pub struct Identity {
    pub subject: String,
    pub name: String,
    pub preferences: Preferences,
    pub warnings: Vec<Warning>,
    pub refresh_token: Option<Secret>,
}

impl fmt::Debug for Identity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Identity")
            .field("subject", &self.subject)
            .field("name", &self.name)
            .field("preferences", &self.preferences)
            .field("warnings", &self.warnings)
            .finish_non_exhaustive()
    }
}

struct Tokens {
    id_token: Option<String>,
    access_token: Secret,
    refresh_token: Option<Secret>,
}

fn text(body: &Value, name: &str) -> Option<String> {
    body.get(name)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

impl Tokens {
    fn read(body: &Value) -> Result<Self, Error> {
        Ok(Self {
            id_token: text(body, "id_token"),
            access_token: Secret::from(
                text(body, "access_token").ok_or(Error::Provider("no access token"))?,
            ),
            refresh_token: text(body, REFRESH_TOKEN).map(Secret::from),
        })
    }
}

fn audience_matches(claims: &Map<String, Value>) -> bool {
    match claims.get("aud") {
        Some(Value::String(audience)) => audience == oidc::CLIENT_ID,
        Some(Value::Array(audiences)) => {
            audiences
                .iter()
                .any(|audience| audience.as_str() == Some(oidc::CLIENT_ID))
                && (audiences.len() == 1
                    || claims.get("azp").and_then(Value::as_str) == Some(oidc::CLIENT_ID))
        }
        _ => false,
    }
}

fn validate(claims: &Map<String, Value>, nonce: Option<&str>, now: i64) -> Result<String, Error> {
    let number = |name: &str| claims.get(name).and_then(Value::as_i64);
    if claims.get("iss").and_then(Value::as_str) != Some(oidc::ISSUER) {
        return Err(Error::Token("the issuer is wrong"));
    }
    if !audience_matches(claims) {
        return Err(Error::Token("the audience is wrong"));
    }
    match number("exp") {
        Some(expiry) if expiry + CLOCK_SKEW_SECONDS > now => {}
        _ => return Err(Error::Token("the token has expired")),
    }
    if number("iat").is_some_and(|issued| issued > now + CLOCK_SKEW_SECONDS) {
        return Err(Error::Token("the token is from the future"));
    }
    if let Some(expected) = nonce
        && claims.get("nonce").and_then(Value::as_str) != Some(expected)
    {
        return Err(Error::Token("the nonce is wrong"));
    }
    claims
        .get("sub")
        .and_then(Value::as_str)
        .filter(|subject| !subject.is_empty())
        .map(str::to_owned)
        .ok_or(Error::Token("the token has no subject"))
}

fn display_name(claims: &Map<String, Value>, subject: &str) -> String {
    ["preferred_username", "name"]
        .iter()
        .find_map(|name| {
            claims
                .get(*name)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
        .unwrap_or(subject)
        .to_owned()
}

fn token_error(error: TokenError) -> Error {
    Error::Token(match error {
        TokenError::Malformed => "the token is malformed",
        TokenError::Algorithm => "the token does not use ES256",
        TokenError::UnknownKey => "the token uses an unknown key",
        TokenError::Signature => "the token signature is not valid",
    })
}

pub fn redirect_uri() -> String {
    format!(
        "{}{CALLBACK_PATH}",
        crabby_config::PUBLIC_URL.trim_end_matches('/')
    )
}

pub struct Oidc<T> {
    transport: T,
    redirect_uri: String,
    endpoints: OnceCell<Endpoints>,
    keys: AsyncMutex<KeySet>,
    logins: Mutex<HashMap<String, PendingLogin>>,
}

impl<T: Transport> Oidc<T> {
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            redirect_uri: redirect_uri(),
            endpoints: OnceCell::new(),
            keys: AsyncMutex::new(KeySet::default()),
            logins: Mutex::new(HashMap::new()),
        }
    }

    fn logins(&self) -> MutexGuard<'_, HashMap<String, PendingLogin>> {
        self.logins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    async fn endpoints(&self) -> Result<&Endpoints, Error> {
        self.endpoints
            .get_or_try_init(|| async {
                let url = format!("{}{DISCOVERY_PATH}", oidc::ISSUER);
                let reply = self.transport.get(&url, None).await?;
                if !reply.success() {
                    return Err(Error::Provider("the discovery document is not available"));
                }
                let body = &reply.body;
                if text(body, "issuer").as_deref() != Some(oidc::ISSUER) {
                    return Err(Error::Provider("the discovery document has another issuer"));
                }
                let required =
                    |name| text(body, name).ok_or(Error::Provider("an endpoint is missing"));
                Ok(Endpoints {
                    authorization: required("authorization_endpoint")?,
                    token: required("token_endpoint")?,
                    userinfo: text(body, "userinfo_endpoint"),
                    keys: required("jwks_uri")?,
                })
            })
            .await
    }

    pub async fn begin(&self, now: i64) -> Result<LoginStart, Error> {
        let endpoints = self.endpoints().await?;
        let state = random::url_token::<RANDOM_BYTES>()?;
        let verifier = random::url_token::<RANDOM_BYTES>()?;
        let nonce = random::url_token::<RANDOM_BYTES>()?;
        let challenge = base64url::encode(&btls::sha::sha256(verifier.as_bytes()));
        let mut url = Url::parse(&endpoints.authorization)
            .map_err(|_| Error::Provider("the authorization endpoint is not a URL"))?;
        url.query_pairs_mut()
            .append_pair("response_type", RESPONSE_TYPE)
            .append_pair("client_id", oidc::CLIENT_ID)
            .append_pair("redirect_uri", &self.redirect_uri)
            .append_pair("scope", &oidc::SCOPES.join(" "))
            .append_pair("state", &state)
            .append_pair("nonce", &nonce)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", CODE_CHALLENGE_METHOD);
        let mut logins = self.logins();
        let timeout = login_timeout();
        logins.retain(|_, login| now - login.started <= timeout);
        if logins.len() >= MAX_PENDING_LOGINS {
            return Err(Error::Busy);
        }
        logins.insert(
            state.clone(),
            PendingLogin {
                verifier,
                nonce,
                started: now,
            },
        );
        Ok(LoginStart {
            url: url.into(),
            state,
        })
    }

    pub async fn finish(&self, state: &str, code: &str, now: i64) -> Result<Identity, Error> {
        let login = self.logins().remove(state).ok_or(Error::UnknownLogin)?;
        if now - login.started > login_timeout() {
            return Err(Error::Expired);
        }
        let endpoints = self.endpoints().await?;
        let reply = self
            .transport
            .post_form(
                &endpoints.token,
                &[
                    ("grant_type", AUTHORIZATION_CODE),
                    ("code", code),
                    ("redirect_uri", &self.redirect_uri),
                    ("code_verifier", &login.verifier),
                ],
            )
            .await?;
        if !reply.success() {
            return Err(Error::Provider("the token request failed"));
        }
        let tokens = Tokens::read(&reply.body)?;
        let id_token = tokens
            .id_token
            .as_deref()
            .ok_or(Error::Provider("no ID token"))?;
        let claims = self.verify(id_token, now).await?;
        let subject = validate(&claims, Some(&login.nonce), now)?;
        self.identity(subject, claims, tokens).await
    }

    pub async fn refresh(
        &self,
        subject: &str,
        refresh_token: &Secret,
        now: i64,
    ) -> Result<Identity, Error> {
        let endpoints = self.endpoints().await?;
        let reply = self
            .transport
            .post_form(
                &endpoints.token,
                &[
                    ("grant_type", REFRESH_TOKEN),
                    (REFRESH_TOKEN, refresh_token.expose()),
                ],
            )
            .await?;
        if matches!(reply.status, HTTP_BAD_REQUEST | HTTP_UNAUTHORIZED)
            && reply.error_code() == Some(INVALID_GRANT)
        {
            return Err(Error::Revoked);
        }
        if !reply.success() {
            return Err(Error::Provider("the refresh request failed"));
        }
        let tokens = Tokens::read(&reply.body)?;
        let claims = match tokens.id_token.as_deref() {
            Some(id_token) => {
                let claims = self.verify(id_token, now).await?;
                if validate(&claims, None, now)? != subject {
                    return Err(Error::Token("the subject changed"));
                }
                claims
            }
            None => Map::new(),
        };
        self.identity(subject.to_owned(), claims, tokens).await
    }

    async fn identity(
        &self,
        subject: String,
        mut claims: Map<String, Value>,
        tokens: Tokens,
    ) -> Result<Identity, Error> {
        if let Some(userinfo) = &self.endpoints().await?.userinfo {
            let reply = self
                .transport
                .get(userinfo, Some(&tokens.access_token))
                .await?;
            let success = reply.success();
            let (true, Value::Object(extra)) = (success, reply.body) else {
                return Err(Error::Provider("the userinfo request failed"));
            };
            if extra.get("sub").and_then(Value::as_str) != Some(subject.as_str()) {
                return Err(Error::Token("the userinfo subject is wrong"));
            }
            claims.extend(extra);
        }
        let (preferences, warnings) = preferences(&claims);
        Ok(Identity {
            name: display_name(&claims, &subject),
            subject,
            preferences,
            warnings,
            refresh_token: tokens.refresh_token,
        })
    }

    async fn verify(&self, token: &str, now: i64) -> Result<Map<String, Value>, Error> {
        let mut keys = self.keys.lock().await;
        if keys.fetched.is_none() {
            self.fetch_keys(&mut keys, now).await?;
        }
        match jwt::verify(token, &keys.keys) {
            Err(TokenError::UnknownKey)
                if keys
                    .fetched
                    .is_none_or(|fetched| now - fetched >= KEY_REFETCH_SECONDS)
                    && jwt::key_id(token).is_some() =>
            {
                self.fetch_keys(&mut keys, now).await?;
                jwt::verify(token, &keys.keys).map_err(token_error)
            }
            result => result.map_err(token_error),
        }
    }

    async fn fetch_keys(&self, keys: &mut KeySet, now: i64) -> Result<(), Error> {
        let url = &self.endpoints().await?.keys;
        let reply = self.transport.get(url, None).await?;
        if !reply.success() {
            return Err(Error::Provider("the signing keys are not available"));
        }
        keys.keys = jwt::keys(&reply.body);
        keys.fetched = Some(now);
        Ok(())
    }
}

fn login_timeout() -> i64 {
    i64::try_from(oidc::LOGIN_TIMEOUT.as_secs()).unwrap_or(i64::MAX)
}
