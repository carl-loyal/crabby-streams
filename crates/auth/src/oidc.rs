use std::fmt;
use std::future::Future;
use std::ops::Range;
use std::sync::Arc;

use crabby_config::credentials::Secret;
use crabby_config::{SigningAlgorithm, oidc};
use crabby_egress::{Credentialed, Method};
use serde_json::{Map, Value};
use tokio::sync::{Mutex as AsyncMutex, OnceCell};
use url::Url;

use crate::claims::{Preferences, Warning, preferences};
use crate::jwt::{self, Key, Token, TokenError};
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
const RANDOM_BYTES: usize = 32;
const HTTP_BAD_REQUEST: u16 = 400;
const HTTP_UNAUTHORIZED: u16 = 401;
const HTTP_SUCCESS: Range<u16> = 200..300;
const LOGIN_FIELDS: usize = 4;
const LOGIN_SEPARATOR: char = '.';

pub struct Reply {
    pub status: u16,
    pub body: Value,
}

impl fmt::Debug for Reply {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Reply")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl Reply {
    fn success(&self) -> bool {
        HTTP_SUCCESS.contains(&self.status)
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

    fn post_form<'a>(
        &'a self,
        url: &'a str,
        form: &'a [(&'a str, &'a str)],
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

    fn post_form<'a>(
        &'a self,
        url: &'a str,
        form: &'a [(&'a str, &'a str)],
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

pub struct Login {
    pub state: String,
    verifier: String,
    nonce: String,
    started: i64,
}

impl fmt::Debug for Login {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Login")
            .field("started", &self.started)
            .finish_non_exhaustive()
    }
}

fn token_text(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

impl Login {
    pub fn to_text(&self) -> String {
        [
            self.state.as_str(),
            &self.verifier,
            &self.nonce,
            &self.started.to_string(),
        ]
        .join(&LOGIN_SEPARATOR.to_string())
    }

    pub fn parse(text: &str) -> Option<Self> {
        let fields: Vec<&str> = text.split(LOGIN_SEPARATOR).collect();
        let [state, verifier, nonce, started] = <[&str; LOGIN_FIELDS]>::try_from(fields).ok()?;
        if ![state, verifier, nonce].into_iter().all(token_text) {
            return None;
        }
        Some(Self {
            state: state.to_owned(),
            verifier: verifier.to_owned(),
            nonce: nonce.to_owned(),
            started: started.parse().ok()?,
        })
    }
}

pub struct Identity {
    pub subject: String,
    pub name: String,
    pub preferences: Preferences,
    pub warnings: Vec<Warning>,
    pub refresh_token: Option<Secret>,
    pub claims_known: bool,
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
    if claims
        .get("azp")
        .is_some_and(|party| party.as_str() != Some(oidc::CLIENT_ID))
    {
        return false;
    }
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
    match number("iat") {
        Some(issued) if issued <= now + CLOCK_SKEW_SECONDS => {}
        _ => return Err(Error::Token("the token has no valid issue time")),
    }
    if number("nbf").is_some_and(|start| start > now + CLOCK_SKEW_SECONDS) {
        return Err(Error::Token("the token is not valid yet"));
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
        TokenError::Algorithm => "the token does not use an algorithm of the settings",
        TokenError::UnknownKey => "the token uses an unknown key",
        TokenError::Signature => "the token signature is not valid",
        TokenError::ShortSecret => "the client secret is too short for the algorithm",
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
    client_secret: Secret,
    pub(crate) algorithms: &'static [SigningAlgorithm],
    redirect_uri: String,
    endpoints: OnceCell<Endpoints>,
    keys: AsyncMutex<KeySet>,
}

impl<T: Transport> Oidc<T> {
    pub fn new(transport: T, client_secret: Secret) -> Self {
        Self {
            transport,
            client_secret,
            algorithms: oidc::SIGNING_ALGORITHMS,
            redirect_uri: redirect_uri(),
            endpoints: OnceCell::new(),
            keys: AsyncMutex::new(KeySet::default()),
        }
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

    pub async fn begin(&self, now: i64) -> Result<(String, Login), Error> {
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
        Ok((
            url.into(),
            Login {
                state,
                verifier,
                nonce,
                started: now,
            },
        ))
    }

    pub async fn finish(&self, login: &Login, code: &str, now: i64) -> Result<Identity, Error> {
        if now - login.started > login_timeout() || login.started > now + CLOCK_SKEW_SECONDS {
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
                Some(claims)
            }
            None => None,
        };
        if claims.is_none() && self.endpoints().await?.userinfo.is_none() {
            return Ok(Identity {
                subject: subject.to_owned(),
                name: String::new(),
                preferences: Preferences::default(),
                warnings: Vec::new(),
                refresh_token: tokens.refresh_token,
                claims_known: false,
            });
        }
        self.identity(subject.to_owned(), claims.unwrap_or_default(), tokens)
            .await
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
            claims_known: true,
        })
    }

    async fn verify(&self, token: &str, now: i64) -> Result<Map<String, Value>, Error> {
        let token = Token::parse(token, self.algorithms).map_err(token_error)?;
        if token.symmetric() {
            return token
                .verify_secret(self.client_secret.expose().as_bytes())
                .map_err(token_error);
        }
        let mut keys = self.keys.lock().await;
        if keys.fetched.is_none() {
            self.fetch_keys(&mut keys, now).await?;
        }
        let result = token.verify(&keys.keys);
        let stale_keys = match result {
            Err(TokenError::UnknownKey) => true,
            Err(TokenError::Signature) => !token.named(),
            _ => false,
        };
        let may_refetch = keys
            .fetched
            .is_none_or(|fetched| now - fetched >= KEY_REFETCH_SECONDS);
        if stale_keys && may_refetch {
            self.fetch_keys(&mut keys, now).await?;
            return token.verify(&keys.keys).map_err(token_error);
        }
        result.map_err(token_error)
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

pub fn login_timeout() -> i64 {
    i64::try_from(oidc::LOGIN_TIMEOUT.as_secs()).unwrap_or(i64::MAX)
}
