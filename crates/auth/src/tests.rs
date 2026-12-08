use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use btls::bn::{BigNum, BigNumContext};
use btls::ec::{EcGroup, EcKey};
use btls::ecdsa::EcdsaSig;
use btls::hash::MessageDigest;
use btls::hmac::Hmac;
use btls::nid::Nid;
use btls::pkey::{PKey, Private};
use btls::rsa::{Padding, Rsa};
use btls::sign::{RsaPssSaltlen, Signer};
use crabby_config::credentials::Secret;
use crabby_config::{AnimeAudio, Language, Quality, SigningAlgorithm, oidc};
use crabby_store::Store;
use serde_json::{Map, Value, json};
use url::Url;

use crate::jwt::{self, Token, TokenError};
use crate::*;

const NOW: i64 = 1_800_000_000;
const STORAGE_SECRET: &str = "0123456789abcdef0123456789abcdef-auth-test";
const TOKEN_LIFETIME: i64 = 300;
const AUTHORIZATION_URL: &str = "https://idm.example.org/ui/oauth2";
const TOKEN_URL: &str = "https://idm.example.org/oauth2/token";
const SUBJECT: &str = "00000000-0000-4000-8000-000000000001";
const RSA_BITS: u32 = 2048;
const SHORT_RSA_BITS: u32 = 1024;
const CLIENT_SECRET: &str =
    "client-secret-0123456789abcdef0123456789abcdef0123456789abcdef-auth-test";
const SHORT_SECRET: &[u8] = b"0123456789abcdef0123456789abcdef";

static DIRECTORY_COUNTER: AtomicU64 = AtomicU64::new(0);

fn client_secret() -> Secret {
    Secret::from(CLIENT_SECRET.to_owned())
}

fn hmac_token(algorithm: &str, secret: &[u8], header: &Value, payload: &Value) -> String {
    let signed = signed_part(header, payload);
    let digest = match algorithm {
        "HS256" => MessageDigest::sha256(),
        "HS384" => MessageDigest::sha384(),
        _ => MessageDigest::sha512(),
    };
    let mut mac = Hmac::init(secret, &digest).expect("a MAC");
    mac.update(signed.as_bytes()).expect("the data");
    let signature = mac.finalize().expect("the MAC");
    format!("{signed}.{}", base64url::encode(&signature))
}

fn userinfo_url() -> String {
    format!("{}/userinfo", oidc::ISSUER)
}

fn keys_url() -> String {
    format!("{}/public_key.jwk", oidc::ISSUER)
}

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let number = DIRECTORY_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("crabby-auth-{}-{number}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("a test directory");
        Self(path)
    }

    fn store(&self) -> Arc<Store> {
        Arc::new(
            Store::open(
                &self.0.join("state.sqlite"),
                &Secret::from(STORAGE_SECRET.to_owned()),
            )
            .expect("open the store"),
        )
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Curve {
    algorithm: &'static str,
    name: &'static str,
    nid: Nid,
    coordinate_bytes: usize,
    digest: fn() -> MessageDigest,
}

const P256: Curve = Curve {
    algorithm: "ES256",
    name: "P-256",
    nid: Nid::X9_62_PRIME256V1,
    coordinate_bytes: 32,
    digest: MessageDigest::sha256,
};
const P384: Curve = Curve {
    algorithm: "ES384",
    name: "P-384",
    nid: Nid::SECP384R1,
    coordinate_bytes: 48,
    digest: MessageDigest::sha384,
};
const P521: Curve = Curve {
    algorithm: "ES512",
    name: "P-521",
    nid: Nid::SECP521R1,
    coordinate_bytes: 66,
    digest: MessageDigest::sha512,
};

fn signed_part(header: &Value, payload: &Value) -> String {
    format!(
        "{}.{}",
        base64url::encode(header.to_string().as_bytes()),
        base64url::encode(payload.to_string().as_bytes())
    )
}

struct SigningKey {
    id: String,
    curve: &'static Curve,
    key: EcKey<Private>,
}

impl SigningKey {
    fn new(id: &str) -> Self {
        Self::on(id, &P256)
    }

    fn on(id: &str, curve: &'static Curve) -> Self {
        let group = EcGroup::from_curve_name(curve.nid).expect("the curve");
        Self {
            id: id.to_owned(),
            curve,
            key: EcKey::generate(&group).expect("a key"),
        }
    }

    fn public(&self) -> Value {
        let group = EcGroup::from_curve_name(self.curve.nid).expect("the curve");
        let mut x = BigNum::new().expect("a number");
        let mut y = BigNum::new().expect("a number");
        let mut context = BigNumContext::new().expect("a context");
        self.key
            .public_key()
            .affine_coordinates_gfp(&group, &mut x, &mut y, &mut context)
            .expect("the coordinates");
        let encode = |number: &BigNum| {
            base64url::encode(
                &number
                    .to_vec_padded(self.curve.coordinate_bytes)
                    .expect("the bytes"),
            )
        };
        json!({
            "kty": "EC",
            "crv": self.curve.name,
            "use": "sig",
            "alg": self.curve.algorithm,
            "kid": self.id,
            "x": encode(&x),
            "y": encode(&y),
        })
    }

    fn sign_raw(&self, header: &Value, payload: &Value) -> String {
        let signed = signed_part(header, payload);
        let digest = btls::hash::hash((self.curve.digest)(), signed.as_bytes()).expect("a digest");
        let signature = EcdsaSig::sign(&digest, &self.key).expect("a signature");
        let size = self.curve.coordinate_bytes;
        let mut bytes = signature.r().to_vec_padded(size).expect("r");
        bytes.extend(signature.s().to_vec_padded(size).expect("s"));
        format!("{signed}.{}", base64url::encode(&bytes))
    }

    fn sign(&self, payload: &Value) -> String {
        self.sign_raw(
            &json!({"alg": self.curve.algorithm, "kid": self.id}),
            payload,
        )
    }
}

struct RsaKey {
    key: PKey<Private>,
}

impl RsaKey {
    fn new(bits: u32) -> Self {
        Self {
            key: PKey::from_rsa(Rsa::generate(bits).expect("an RSA key")).expect("a key"),
        }
    }

    fn public(&self, id: &str) -> Value {
        let rsa = self.key.rsa().expect("an RSA key");
        json!({
            "kty": "RSA",
            "kid": id,
            "n": base64url::encode(&rsa.n().to_vec()),
            "e": base64url::encode(&rsa.e().to_vec()),
        })
    }

    fn sign(&self, algorithm: &str, payload: &Value) -> String {
        self.sign_as(algorithm, algorithm, payload)
    }

    fn sign_ps256(&self, salt: RsaPssSaltlen, mask: MessageDigest, payload: &Value) -> String {
        let signed = signed_part(&json!({"alg": "PS256", "kid": "rsa"}), payload);
        let mut signer = Signer::new(MessageDigest::sha256(), &self.key).expect("a signer");
        signer
            .set_rsa_padding(Padding::PKCS1_PSS)
            .expect("the padding");
        signer.set_rsa_pss_saltlen(salt).expect("the salt length");
        signer.set_rsa_mgf1_md(mask).expect("the mask digest");
        let signature = signer
            .sign_oneshot_to_vec(signed.as_bytes())
            .expect("a signature");
        format!("{signed}.{}", base64url::encode(&signature))
    }

    fn sign_as(&self, header_algorithm: &str, algorithm: &str, payload: &Value) -> String {
        let signed = signed_part(&json!({"alg": header_algorithm, "kid": "rsa"}), payload);
        let digest = match &algorithm[2..] {
            "256" => MessageDigest::sha256(),
            "384" => MessageDigest::sha384(),
            _ => MessageDigest::sha512(),
        };
        let mut signer = Signer::new(digest, &self.key).expect("a signer");
        if algorithm.starts_with("PS") {
            signer
                .set_rsa_padding(Padding::PKCS1_PSS)
                .expect("the padding");
            signer
                .set_rsa_pss_saltlen(RsaPssSaltlen::DIGEST_LENGTH)
                .expect("the salt length");
            signer.set_rsa_mgf1_md(digest).expect("the mask digest");
        }
        let signature = signer
            .sign_oneshot_to_vec(signed.as_bytes())
            .expect("a signature");
        format!("{signed}.{}", base64url::encode(&signature))
    }
}

struct Grant {
    challenge: String,
    nonce: String,
    redirect_uri: String,
}

struct ProviderState {
    keys: Vec<SigningKey>,
    published: usize,
    claims: Map<String, Value>,
    grants: HashMap<String, Grant>,
    refresh_token: Option<String>,
    access_token: Option<String>,
    revoked: bool,
    nonce_override: Option<String>,
    issuer_override: Option<String>,
    key_fetches: u32,
    serial: u32,
    token_lifetime: i64,
    without_userinfo: bool,
    refresh_without_id_token: bool,
    without_refresh_token: bool,
    without_key_id: bool,
    hmac: Option<&'static str>,
    extra_payload: Map<String, Value>,
    refresh_failure: Option<(u16, &'static str)>,
}

struct Provider {
    state: Mutex<ProviderState>,
}

impl Provider {
    fn new() -> Arc<Self> {
        let mut claims = Map::new();
        claims.insert("preferred_username".into(), json!("alice"));
        Arc::new(Self {
            state: Mutex::new(ProviderState {
                keys: vec![SigningKey::new("first")],
                published: 1,
                claims,
                grants: HashMap::new(),
                refresh_token: None,
                access_token: None,
                revoked: false,
                nonce_override: None,
                issuer_override: None,
                key_fetches: 0,
                serial: 0,
                token_lifetime: TOKEN_LIFETIME,
                without_userinfo: false,
                refresh_without_id_token: false,
                without_refresh_token: false,
                without_key_id: false,
                hmac: None,
                extra_payload: Map::new(),
                refresh_failure: None,
            }),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, ProviderState> {
        self.state.lock().expect("the provider state")
    }

    fn approve(&self, authorization: &str) -> String {
        let url = Url::parse(authorization).expect("an authorization URL");
        let query: HashMap<String, String> = url.query_pairs().into_owned().collect();
        assert_eq!(query["response_type"], "code");
        assert_eq!(query["client_id"], oidc::CLIENT_ID);
        assert_eq!(query["code_challenge_method"], "S256");
        assert_eq!(query["scope"], oidc::SCOPES.join(" "));
        let mut state = self.state();
        state.serial += 1;
        let code = format!("code-{}", state.serial);
        state.grants.insert(
            code.clone(),
            Grant {
                challenge: query["code_challenge"].clone(),
                nonce: query["nonce"].clone(),
                redirect_uri: query["redirect_uri"].clone(),
            },
        );
        code
    }

    fn set_claim(&self, name: &str, value: Value) {
        self.state().claims.insert(name.to_owned(), value);
    }

    fn issue(state: &mut ProviderState, nonce: Option<String>) -> Value {
        state.serial += 1;
        let refresh = format!("refresh-{}", state.serial);
        let access = format!("access-{}", state.serial);
        state.refresh_token = Some(refresh.clone());
        state.access_token = Some(access.clone());
        let mut payload = json!({
            "iss": state.issuer_override.clone().unwrap_or_else(|| oidc::ISSUER.to_owned()),
            "aud": oidc::CLIENT_ID,
            "sub": SUBJECT,
            "iat": NOW,
            "exp": NOW + state.token_lifetime,
        });
        let login = nonce.is_some();
        if let Some(nonce) = state.nonce_override.clone().or(nonce) {
            payload["nonce"] = json!(nonce);
        }
        for (name, value) in &state.extra_payload {
            payload[name] = value.clone();
        }
        let key = state.keys.last().expect("a signing key");
        let id_token = if let Some(algorithm) = state.hmac {
            hmac_token(
                algorithm,
                CLIENT_SECRET.as_bytes(),
                &json!({"alg": algorithm, "kid": "first"}),
                &payload,
            )
        } else if state.without_key_id {
            key.sign_raw(&json!({"alg": "ES256"}), &payload)
        } else {
            key.sign(&payload)
        };
        let mut body = json!({
            "token_type": "Bearer",
            "access_token": access,
        });
        if !state.without_refresh_token {
            body["refresh_token"] = json!(refresh);
        }
        if login || !state.refresh_without_id_token {
            body["id_token"] = json!(id_token);
        }
        body
    }

    fn token(&self, form: &HashMap<String, String>) -> Reply {
        let mut state = self.state();
        let invalid = Reply {
            status: 400,
            body: json!({"error": "invalid_grant"}),
        };
        match form["grant_type"].as_str() {
            "authorization_code" => {
                let Some(grant) = state.grants.remove(&form["code"]) else {
                    return invalid;
                };
                let challenge =
                    base64url::encode(&btls::sha::sha256(form["code_verifier"].as_bytes()));
                if challenge != grant.challenge || form["redirect_uri"] != grant.redirect_uri {
                    return invalid;
                }
                Reply {
                    status: 200,
                    body: Self::issue(&mut state, Some(grant.nonce)),
                }
            }
            "refresh_token" => {
                if let Some((status, error)) = state.refresh_failure {
                    return Reply {
                        status,
                        body: json!({"error": error}),
                    };
                }
                if state.revoked || state.refresh_token.as_ref() != Some(&form["refresh_token"]) {
                    return invalid;
                }
                Reply {
                    status: 200,
                    body: Self::issue(&mut state, None),
                }
            }
            _ => invalid,
        }
    }
}

impl Transport for Provider {
    async fn get(&self, url: &str, bearer: Option<&Secret>) -> Result<Reply, Error> {
        let mut state = self.state();
        if url == format!("{}/.well-known/openid-configuration", oidc::ISSUER) {
            let mut body = json!({
                "issuer": oidc::ISSUER,
                "authorization_endpoint": AUTHORIZATION_URL,
                "token_endpoint": TOKEN_URL,
                "jwks_uri": keys_url(),
            });
            if !state.without_userinfo {
                body["userinfo_endpoint"] = json!(userinfo_url());
            }
            return Ok(Reply { status: 200, body });
        }
        if url == keys_url() {
            state.key_fetches += 1;
            let keys: Vec<Value> = state.keys[..state.published]
                .iter()
                .map(SigningKey::public)
                .collect();
            return Ok(Reply {
                status: 200,
                body: json!({"keys": keys}),
            });
        }
        if url == userinfo_url() {
            if bearer.map(Secret::expose) != state.access_token.as_deref() {
                return Ok(Reply {
                    status: 401,
                    body: json!({"error": "invalid_token"}),
                });
            }
            let mut body = state.claims.clone();
            body.insert("sub".into(), json!(SUBJECT));
            return Ok(Reply {
                status: 200,
                body: Value::Object(body),
            });
        }
        Ok(Reply {
            status: 404,
            body: Value::Null,
        })
    }

    async fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<Reply, Error> {
        assert_eq!(url, TOKEN_URL);
        let form = form
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        Ok(self.token(&form))
    }
}

fn client(device_id: &str) -> Client {
    Client {
        app_name: "Jellyfin Web".into(),
        app_version: "10.11.0".into(),
        device_id: device_id.into(),
        device_name: "Firefox".into(),
    }
}

async fn linked(auth: &Auth<Arc<Provider>>, provider: &Provider) -> Linked {
    let start = auth.begin_login(NOW).await.expect("a login");
    let code = provider.approve(&start.url);
    auth.finish_login(&start.cookie, &start.state, &code, NOW)
        .await
        .expect("a finished login")
}

#[test]
fn base64url_round_trips_and_rejects_bad_input() {
    for length in 0..40 {
        let bytes: Vec<u8> = (0..length).map(|index| (index * 37 + 11) as u8).collect();
        assert_eq!(base64url::decode(&base64url::encode(&bytes)), Some(bytes));
    }
    assert_eq!(base64url::encode(b"\xfb\xff"), "-_8");
    assert_eq!(base64url::decode("ab=="), None);
    assert_eq!(base64url::decode("a+b/"), None);
    assert_eq!(base64url::decode("a"), None);
    assert_eq!(base64url::decode("AB"), None);
    assert_eq!(base64url::decode("AA"), Some(vec![0]));
}

#[test]
fn codes_have_six_digits() {
    for _ in 0..200 {
        let code = random::digits().expect("a code");
        assert_eq!(code.len(), 6);
        assert!(code.bytes().all(|byte| byte.is_ascii_digit()));
    }
}

#[test]
fn the_authorization_header_gives_the_client_and_the_token() {
    let header = r#"MediaBrowser Client="Jellyfin Web", Device="Firefox%20on%20Linux", DeviceId="abc,123", Version="10.11.0", Token="secret-token""#;
    let parsed = Authorization::parse(header).expect("a header");
    assert_eq!(parsed.client.app_name, "Jellyfin Web");
    assert_eq!(parsed.client.device_name, "Firefox on Linux");
    assert_eq!(parsed.client.device_id, "abc,123");
    assert_eq!(parsed.client.app_version, "10.11.0");
    assert_eq!(parsed.token.as_deref(), Some("secret-token"));
    assert!(!format!("{parsed:?}").contains("secret-token"));
    let plain = Authorization::parse("Emby client=Kodi, deviceid=x1, token=").expect("a header");
    assert_eq!(plain.client.app_name, "Kodi");
    assert_eq!(plain.client.device_id, "x1");
    assert_eq!(plain.token, None);
    assert!(Authorization::parse("Bearer abc").is_none());
    assert!(Authorization::parse("MediaBrowser").is_none());
}

fn claims(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect()
}

#[test]
fn claims_accept_arrays_commas_and_spaces() {
    let names = oidc::claims::LANGUAGE;
    for value in [json!(["de"]), json!("de"), json!(" de ")] {
        let (found, warnings) = preferences(&claims(&[(names, value)]));
        assert_eq!(found.language, Language::De);
        assert!(warnings.is_empty(), "{warnings:?}");
    }
    let (found, _) = preferences(&claims(&[(
        oidc::claims::CATEGORIES,
        json!("anime, other"),
    )]));
    assert!(found.categories.contains(&Category::Anime));
    let (found, warnings) = preferences(&claims(&[
        (oidc::claims::QUALITY, json!("1080p 2160p")),
        (oidc::claims::ANIME_AUDIO, json!(["dub", "sub"])),
        (oidc::claims::LANGUAGE, json!("en,de")),
    ]));
    assert_eq!(found.quality, oidc::precedence::QUALITY[0]);
    assert_eq!(found.anime_audio, oidc::precedence::ANIME_AUDIO[0]);
    assert_eq!(found.language, oidc::precedence::LANGUAGE[0]);
    assert_eq!(
        warnings
            .iter()
            .filter(|warning| matches!(warning, Warning::Conflict { .. }))
            .count(),
        3
    );
}

#[test]
fn bad_claims_give_warnings_and_defaults() {
    let (found, warnings) = preferences(&claims(&[
        (oidc::claims::LANGUAGE, json!(42)),
        (oidc::claims::QUALITY, json!(["720p", 7])),
        (oidc::claims::CATEGORIES, json!("cartoons")),
    ]));
    assert_eq!(found, Preferences::default());
    assert!(warnings.contains(&Warning::Malformed {
        claim: oidc::claims::LANGUAGE
    }));
    assert!(warnings.contains(&Warning::Malformed {
        claim: oidc::claims::QUALITY
    }));
    assert!(warnings.contains(&Warning::Unknown {
        claim: oidc::claims::QUALITY,
        value: "720p".into()
    }));
    assert!(warnings.contains(&Warning::Unknown {
        claim: oidc::claims::CATEGORIES,
        value: "cartoons".into()
    }));
}

#[test]
fn preferences_round_trip_through_json() {
    let preferences = Preferences {
        language: Language::De,
        quality: Quality::P2160,
        categories: [Category::Anime].into(),
        anime_audio: AnimeAudio::Dub,
    };
    assert_eq!(Preferences::from_json(&preferences.to_json()), preferences);
    assert_eq!(Preferences::from_json("not json"), Preferences::default());
}

fn token_keys(key: &SigningKey) -> Vec<jwt::Key> {
    jwt::keys(&json!({"keys": [key.public()]}))
}

fn verify_with(
    token: &str,
    keys: &[jwt::Key],
    accepted: &[SigningAlgorithm],
) -> Result<Map<String, Value>, TokenError> {
    Token::parse(token, accepted)?.verify(keys)
}

fn verify(token: &str, keys: &[jwt::Key]) -> Result<Map<String, Value>, TokenError> {
    verify_with(token, keys, &[SigningAlgorithm::Es256])
}

#[test]
fn only_valid_es256_tokens_pass() {
    let key = SigningKey::new("one");
    let keys = token_keys(&key);
    let payload = json!({"sub": "x"});
    let token = key.sign(&payload);
    assert_eq!(verify(&token, &keys).expect("a valid token")["sub"], "x");
    let parts: Vec<&str> = token.split('.').collect();
    let forged = format!(
        "{}.{}.{}",
        parts[0],
        base64url::encode(br#"{"sub":"y"}"#),
        parts[2]
    );
    assert_eq!(verify(&forged, &keys), Err(TokenError::Signature));
    for header in [
        json!({"alg": "none"}),
        json!({"alg": "HS256", "kid": "one"}),
        json!({"alg": "RS256", "kid": "one"}),
    ] {
        let token = key.sign_raw(&header, &payload);
        assert_eq!(verify(&token, &keys), Err(TokenError::Algorithm));
    }
    let unsigned = format!("{}.{}.", parts[0], parts[1]);
    assert_eq!(verify(&unsigned, &keys), Err(TokenError::Malformed));
    let critical = key.sign_raw(&json!({"alg": "ES256", "crit": ["x"]}), &payload);
    assert_eq!(verify(&critical, &keys), Err(TokenError::Malformed));
    let other = SigningKey::new("two");
    assert_eq!(
        verify(&other.sign(&payload), &keys),
        Err(TokenError::UnknownKey)
    );
    let wrong = other.sign_raw(&json!({"alg": "ES256", "kid": "one"}), &payload);
    assert_eq!(verify(&wrong, &keys), Err(TokenError::Signature));
    assert_eq!(
        verify(&format!("{token}.extra"), &keys),
        Err(TokenError::Malformed)
    );
}

#[test]
fn the_key_set_skips_unusable_keys() {
    let key = SigningKey::new("one");
    let mut wrong_curve = key.public();
    wrong_curve["crv"] = json!("P-384");
    let mut encryption = key.public();
    encryption["use"] = json!("enc");
    let mut short = key.public();
    short["x"] = json!("AAAA");
    let rsa = json!({"kty": "RSA", "kid": "r", "n": "AQAB", "e": "AQAB"});
    let short_rsa = RsaKey::new(SHORT_RSA_BITS).public("s");
    let mut other_algorithm = key.public();
    other_algorithm["alg"] = json!("RS256");
    let mut unknown_algorithm = key.public();
    unknown_algorithm["alg"] = json!("ES999");
    let symmetric = json!({"kty": "oct", "kid": "h", "alg": "HS256", "k": "c2VjcmV0"});
    let document = json!({"keys": [
        wrong_curve,
        encryption,
        short,
        rsa,
        short_rsa,
        other_algorithm,
        unknown_algorithm,
        symmetric,
        key.public(),
    ]});
    assert_eq!(jwt::keys(&document).len(), 1);
}

#[test]
fn larger_curves_need_their_own_algorithm_and_curve() {
    let all = SigningAlgorithm::ALL;
    for curve in [&P256, &P384, &P521] {
        let key = SigningKey::on("one", curve);
        let keys = token_keys(&key);
        let payload = json!({"sub": "x"});
        let token = key.sign(&payload);
        assert_eq!(
            verify_with(&token, &keys, all).expect("a valid token")["sub"],
            "x",
            "{}",
            curve.algorithm
        );
        let others: Vec<SigningAlgorithm> = all
            .iter()
            .copied()
            .filter(|algorithm| algorithm.code() != curve.algorithm)
            .collect();
        assert_eq!(
            verify_with(&token, &keys, &others),
            Err(TokenError::Algorithm)
        );
        for other in [&P256, &P384, &P521] {
            if other.algorithm == curve.algorithm {
                continue;
            }
            let header = json!({"alg": other.algorithm, "kid": "one"});
            assert_eq!(
                verify_with(&key.sign_raw(&header, &payload), &keys, all),
                Err(TokenError::UnknownKey)
            );
            let mut relabelled = key.public();
            relabelled["alg"] = json!(other.algorithm);
            assert!(jwt::keys(&json!({"keys": [relabelled]})).is_empty());
        }
    }
}

#[test]
fn hmac_tokens_pass_only_with_the_client_secret() {
    let all = SigningAlgorithm::ALL;
    let secret = CLIENT_SECRET.as_bytes();
    let payload = json!({"sub": "x"});
    let ec = SigningKey::new("one");
    let keys = token_keys(&ec);
    for algorithm in ["HS256", "HS384", "HS512"] {
        let header = json!({"alg": algorithm, "kid": "one"});
        let token = hmac_token(algorithm, secret, &header, &payload);
        let parsed = Token::parse(&token, all).expect("a token");
        assert!(parsed.symmetric());
        assert_eq!(
            parsed.verify_secret(secret).expect("a valid token")["sub"],
            "x",
            "{algorithm}"
        );
        assert_eq!(parsed.verify(&keys), Err(TokenError::UnknownKey));
        assert_eq!(verify(&token, &keys), Err(TokenError::Algorithm));
        let other = hmac_token(
            algorithm,
            b"another secret that is long enough for HS512 when it is repeated, another secret",
            &header,
            &payload,
        );
        assert_eq!(
            Token::parse(&other, all).and_then(|token| token.verify_secret(secret)),
            Err(TokenError::Signature)
        );
        let (signed, signature) = token.rsplit_once('.').expect("a token");
        let bytes = base64url::decode(signature).expect("a signature");
        for cut in [&bytes[..bytes.len() - 1], &[]] {
            let truncated = format!("{signed}.{}", base64url::encode(cut));
            assert_eq!(
                Token::parse(&truncated, all).and_then(|token| token.verify_secret(secret)),
                Err(TokenError::Signature)
            );
        }
        let short = hmac_token(algorithm, SHORT_SECRET, &header, &payload);
        let expected = if algorithm == "HS256" {
            Ok("x".to_owned())
        } else {
            Err(TokenError::ShortSecret)
        };
        assert_eq!(
            Token::parse(&short, all)
                .and_then(|token| token.verify_secret(SHORT_SECRET))
                .map(|claims| claims["sub"].as_str().unwrap_or_default().to_owned()),
            expected
        );
    }
    let short = hmac_token(
        "HS256",
        &SHORT_SECRET[1..],
        &json!({"alg": "HS256"}),
        &payload,
    );
    assert_eq!(
        Token::parse(&short, all).and_then(|token| token.verify_secret(&SHORT_SECRET[1..])),
        Err(TokenError::ShortSecret)
    );
    let signed = ec.sign(&payload);
    let asymmetric = Token::parse(&signed, all).expect("a token");
    assert!(!asymmetric.symmetric());
    assert_eq!(asymmetric.verify_secret(secret), Err(TokenError::Algorithm));
}

#[tokio::test]
async fn an_hmac_login_uses_the_client_secret_and_no_signing_keys() {
    let directory = TestDirectory::new();
    let provider = Provider::new();
    provider.state().hmac = Some("HS512");
    let mut auth = Auth::new(directory.store(), provider.clone(), client_secret());
    auth.accept(&[SigningAlgorithm::Es256, SigningAlgorithm::Hs512]);
    let linked = linked(&auth, &provider).await;
    assert_eq!(linked.user.subject, SUBJECT);
    assert_eq!(
        auth.refresh(linked.user.id, NOW + 10)
            .await
            .expect("a refresh"),
        Refreshed::Updated {
            warnings: Vec::new()
        }
    );
    assert_eq!(provider.state().key_fetches, 0);
    for (algorithms, secret, reason) in [
        (
            &[SigningAlgorithm::Es256][..],
            CLIENT_SECRET,
            "the token does not use an algorithm of the settings",
        ),
        (
            &[SigningAlgorithm::Hs512][..],
            "another-client-secret-0123456789abcdef0123456789abcdef0123456789",
            "the token signature is not valid",
        ),
    ] {
        let mut other = Auth::new(
            directory.store(),
            provider.clone(),
            Secret::from(secret.to_owned()),
        );
        other.accept(algorithms);
        let start = other.begin_login(NOW).await.expect("a login");
        let code = provider.approve(&start.url);
        assert!(matches!(
            other
                .finish_login(&start.cookie, &start.state, &code, NOW)
                .await,
            Err(Error::Token(found)) if found == reason
        ));
    }
}

#[test]
fn pss_tokens_need_a_salt_and_mask_of_their_hash() {
    let key = RsaKey::new(RSA_BITS);
    let keys = jwt::keys(&json!({"keys": [key.public("rsa")]}));
    let payload = json!({"sub": "x"});
    let all = SigningAlgorithm::ALL;
    let sha256 = MessageDigest::sha256;
    let valid = key.sign_ps256(RsaPssSaltlen::DIGEST_LENGTH, sha256(), &payload);
    assert!(verify_with(&valid, &keys, all).is_ok());
    for token in [
        key.sign_ps256(RsaPssSaltlen::MAXIMUM_LENGTH, sha256(), &payload),
        key.sign_ps256(RsaPssSaltlen::custom(0), sha256(), &payload),
        key.sign_ps256(
            RsaPssSaltlen::DIGEST_LENGTH,
            MessageDigest::sha512(),
            &payload,
        ),
    ] {
        assert_eq!(verify_with(&token, &keys, all), Err(TokenError::Signature));
    }
}

#[test]
fn rsa_keys_need_at_least_2048_bits() {
    let modulus = |top: u8| {
        let mut bytes = vec![u8::MAX; RSA_BITS as usize / 8];
        bytes[0] = top;
        base64url::encode(&bytes)
    };
    let below = 0x7f;
    let exact = 0x80;
    for (top, usable) in [(below, 0), (exact, 1)] {
        let key = json!({"kty": "RSA", "n": modulus(top), "e": "AQAB"});
        assert_eq!(jwt::keys(&json!({"keys": [key]})).len(), usable);
    }
}

#[tokio::test]
async fn the_settings_choose_the_accepted_algorithms() {
    assert_eq!(oidc::SIGNING_ALGORITHMS, [SigningAlgorithm::Es256]);
    let directory = TestDirectory::new();
    let provider = Provider::new();
    provider.state().hmac = Some("HS256");
    let auth = Auth::new(directory.store(), provider.clone(), client_secret());
    let start = auth.begin_login(NOW).await.expect("a login");
    let code = provider.approve(&start.url);
    assert!(matches!(
        auth.finish_login(&start.cookie, &start.state, &code, NOW)
            .await,
        Err(Error::Token(
            "the token does not use an algorithm of the settings"
        ))
    ));
}

#[test]
fn rsa_tokens_pass_with_the_padding_of_their_algorithm() {
    let key = RsaKey::new(RSA_BITS);
    let keys = jwt::keys(&json!({"keys": [key.public("rsa")]}));
    assert_eq!(keys.len(), 1);
    let payload = json!({"sub": "x"});
    let all = SigningAlgorithm::ALL;
    for algorithm in ["RS256", "RS384", "RS512", "PS256", "PS384", "PS512"] {
        let token = key.sign(algorithm, &payload);
        assert_eq!(
            verify_with(&token, &keys, all).expect("a valid token")["sub"],
            "x",
            "{algorithm}"
        );
        let swapped = if algorithm.starts_with("RS") {
            algorithm.replacen("RS", "PS", 1)
        } else {
            algorithm.replacen("PS", "RS", 1)
        };
        let other_padding = key.sign_as(&swapped, algorithm, &payload);
        assert_eq!(
            verify_with(&other_padding, &keys, all),
            Err(TokenError::Signature),
            "{algorithm}"
        );
        assert_eq!(verify(&token, &keys), Err(TokenError::Algorithm));
    }
    let ec = SigningKey::new("rsa");
    assert_eq!(
        verify_with(&ec.sign(&payload), &keys, all),
        Err(TokenError::UnknownKey)
    );
    let mut pinned = key.public("rsa");
    pinned["alg"] = json!("PS256");
    let pinned = jwt::keys(&json!({"keys": [pinned]}));
    assert_eq!(
        verify_with(&key.sign("RS256", &payload), &pinned, all),
        Err(TokenError::UnknownKey)
    );
    assert!(verify_with(&key.sign("PS256", &payload), &pinned, all).is_ok());
}

#[tokio::test]
async fn a_login_makes_the_user_with_preferences() {
    let directory = TestDirectory::new();
    let provider = Provider::new();
    provider.set_claim(oidc::claims::LANGUAGE, json!("de"));
    provider.set_claim(oidc::claims::CATEGORIES, json!(["anime"]));
    let auth = Auth::new(directory.store(), provider.clone(), client_secret());
    let linked = linked(&auth, &provider).await;
    assert_eq!(linked.user.subject, SUBJECT);
    assert_eq!(linked.user.name, "alice");
    let preferences = Preferences::from_json(&linked.user.preferences);
    assert_eq!(preferences.language, Language::De);
    assert!(preferences.anime());
    assert!(
        auth.store()
            .refresh_token(linked.user.id)
            .expect("a read")
            .is_some()
    );
    let session = auth
        .sessions()
        .get(&linked.session, NOW)
        .expect("a helper session");
    assert_eq!(session.user, linked.user.id);
    assert!(!format!("{linked:?}").contains(&linked.session));
}

#[tokio::test]
async fn the_display_name_falls_back_to_name() {
    let directory = TestDirectory::new();
    let provider = Provider::new();
    provider.state().claims = claims(&[("name", json!("Alice Example"))]);
    let auth = Auth::new(directory.store(), provider.clone(), client_secret());
    assert_eq!(linked(&auth, &provider).await.user.name, "Alice Example");
}

#[tokio::test]
async fn a_login_state_works_one_time() {
    let directory = TestDirectory::new();
    let provider = Provider::new();
    let auth = Auth::new(directory.store(), provider.clone(), client_secret());
    let start = auth.begin_login(NOW).await.expect("a login");
    let code = provider.approve(&start.url);
    assert!(matches!(
        auth.finish_login(&start.cookie, "other-state", &code, NOW)
            .await,
        Err(Error::UnknownLogin)
    ));
    auth.finish_login(&start.cookie, &start.state, &code, NOW)
        .await
        .expect("a login");
    assert!(matches!(
        auth.finish_login(&start.cookie, &start.state, &code, NOW)
            .await,
        Err(Error::Provider(_))
    ));
}

#[tokio::test]
async fn a_changed_login_cookie_fails() {
    let directory = TestDirectory::new();
    let provider = Provider::new();
    let auth = Auth::new(directory.store(), provider.clone(), client_secret());
    let other_directory = TestDirectory::new();
    let other = Auth::new(other_directory.store(), provider.clone(), client_secret());
    let start = auth.begin_login(NOW).await.expect("a login");
    let code = provider.approve(&start.url);
    let mut changed = start.cookie.clone().into_bytes();
    let last = changed.len() - 2;
    changed[last] = if changed[last] == b'A' { b'B' } else { b'A' };
    let changed = String::from_utf8(changed).expect("ASCII");
    for cookie in ["", "not-a-cookie", changed.as_str()] {
        assert!(matches!(
            auth.finish_login(cookie, &start.state, &code, NOW).await,
            Err(Error::UnknownLogin)
        ));
    }
    assert!(matches!(
        other
            .finish_login(&start.cookie, &start.state, &code, NOW)
            .await,
        Ok(_) | Err(Error::UnknownLogin)
    ));
    assert!(!start.cookie.contains(&start.state));
}

#[tokio::test]
async fn many_started_logins_do_not_block_a_login() {
    let directory = TestDirectory::new();
    let provider = Provider::new();
    let auth = Auth::new(directory.store(), provider.clone(), client_secret());
    for _ in 0..1000 {
        auth.begin_login(NOW).await.expect("a login");
    }
    linked(&auth, &provider).await;
}

#[tokio::test]
async fn a_login_without_a_refresh_token_fails() {
    let directory = TestDirectory::new();
    let provider = Provider::new();
    provider.state().without_refresh_token = true;
    let auth = Auth::new(directory.store(), provider.clone(), client_secret());
    let start = auth.begin_login(NOW).await.expect("a login");
    let code = provider.approve(&start.url);
    assert!(matches!(
        auth.finish_login(&start.cookie, &start.state, &code, NOW)
            .await,
        Err(Error::Provider(_))
    ));
    assert!(auth.store().users().expect("a read").is_empty());
}

#[tokio::test]
async fn wrong_token_claims_fail() {
    let changes: [(&str, Value); 4] = [
        ("azp", json!("other-client")),
        ("nbf", json!(NOW + 3600)),
        ("iat", Value::Null),
        ("aud", json!(["other-client", oidc::CLIENT_ID])),
    ];
    for (name, value) in changes {
        let directory = TestDirectory::new();
        let provider = Provider::new();
        provider
            .state()
            .extra_payload
            .insert(name.to_owned(), value);
        let auth = Auth::new(directory.store(), provider.clone(), client_secret());
        let start = auth.begin_login(NOW).await.expect("a login");
        let code = provider.approve(&start.url);
        assert!(
            matches!(
                auth.finish_login(&start.cookie, &start.state, &code, NOW)
                    .await,
                Err(Error::Token(_))
            ),
            "{name}"
        );
    }
}

#[tokio::test]
async fn a_token_without_a_key_id_gets_new_keys() {
    let directory = TestDirectory::new();
    let provider = Provider::new();
    provider.state().without_key_id = true;
    let auth = Auth::new(directory.store(), provider.clone(), client_secret());
    linked(&auth, &provider).await;
    {
        let mut state = provider.state();
        state.keys.push(SigningKey::new("second"));
        state.published = 2;
    }
    let start = auth.begin_login(NOW + 120).await.expect("a login");
    let code = provider.approve(&start.url);
    auth.finish_login(&start.cookie, &start.state, &code, NOW + 120)
        .await
        .expect("a login with the new key");
    assert_eq!(provider.state().key_fetches, 2);
}

#[tokio::test]
async fn a_token_without_a_key_id_and_no_usable_key_gets_new_keys() {
    let directory = TestDirectory::new();
    let provider = Provider::new();
    {
        let mut state = provider.state();
        state.without_key_id = true;
        state.published = 0;
    }
    let auth = Auth::new(directory.store(), provider.clone(), client_secret());
    let start = auth.begin_login(NOW).await.expect("a login");
    let code = provider.approve(&start.url);
    assert!(matches!(
        auth.finish_login(&start.cookie, &start.state, &code, NOW)
            .await,
        Err(Error::Token(_))
    ));
    provider.state().published = 1;
    let start = auth.begin_login(NOW + 120).await.expect("a login");
    let code = provider.approve(&start.url);
    auth.finish_login(&start.cookie, &start.state, &code, NOW + 120)
        .await
        .expect("a login with the published key");
    assert_eq!(provider.state().key_fetches, 2);
}

#[tokio::test]
async fn a_late_login_expires() {
    let directory = TestDirectory::new();
    let provider = Provider::new();
    let auth = Auth::new(directory.store(), provider.clone(), client_secret());
    let start = auth.begin_login(NOW).await.expect("a login");
    let code = provider.approve(&start.url);
    let late = NOW + oidc::LOGIN_TIMEOUT.as_secs() as i64 + 1;
    assert!(matches!(
        auth.finish_login(&start.cookie, &start.state, &code, late)
            .await,
        Err(Error::Expired | Error::UnknownLogin)
    ));
}

#[tokio::test]
async fn a_wrong_nonce_or_issuer_or_expiry_fails() {
    for change in 0..3 {
        let directory = TestDirectory::new();
        let provider = Provider::new();
        {
            let mut state = provider.state();
            match change {
                0 => state.nonce_override = Some("other".into()),
                1 => state.issuer_override = Some("https://evil.example.org".into()),
                _ => state.token_lifetime = -3600,
            }
        }
        let auth = Auth::new(directory.store(), provider.clone(), client_secret());
        let start = auth.begin_login(NOW).await.expect("a login");
        let code = provider.approve(&start.url);
        assert!(
            matches!(
                auth.finish_login(&start.cookie, &start.state, &code, NOW)
                    .await,
                Err(Error::Token(_))
            ),
            "{change}"
        );
        assert!(auth.store().users().expect("a read").is_empty());
    }
}

#[tokio::test]
async fn a_new_signing_key_is_fetched_once() {
    let directory = TestDirectory::new();
    let provider = Provider::new();
    let auth = Auth::new(directory.store(), provider.clone(), client_secret());
    linked(&auth, &provider).await;
    assert_eq!(provider.state().key_fetches, 1);
    {
        let mut state = provider.state();
        state.keys.push(SigningKey::new("second"));
        state.published = 2;
    }
    let start = auth.begin_login(NOW + 120).await.expect("a login");
    let code = provider.approve(&start.url);
    auth.finish_login(&start.cookie, &start.state, &code, NOW + 120)
        .await
        .expect("a login with the new key");
    assert_eq!(provider.state().key_fetches, 2);
    {
        let mut state = provider.state();
        state.keys.push(SigningKey::new("third"));
    }
    let start = auth.begin_login(NOW + 130).await.expect("a login");
    let code = provider.approve(&start.url);
    assert!(matches!(
        auth.finish_login(&start.cookie, &start.state, &code, NOW + 130)
            .await,
        Err(Error::Token(_))
    ));
    assert_eq!(provider.state().key_fetches, 2);
}

#[tokio::test]
async fn quick_connect_gives_a_device_token_one_time() {
    let directory = TestDirectory::new();
    let provider = Provider::new();
    let auth = Auth::new(directory.store(), provider.clone(), client_secret());
    let user = linked(&auth, &provider).await.user;
    let status = auth.initiate(client("device-1"), NOW).expect("a request");
    assert!(!status.authorized);
    assert!(!format!("{status:?}").contains(&status.secret));
    assert!(!format!("{status:?}").contains(&status.code));
    assert!(matches!(
        auth.authenticate(&status.secret, NOW).await,
        Err(Error::NotAuthorized)
    ));
    auth.authorize(user.id, &status.code, NOW + 1)
        .expect("authorized");
    assert!(
        auth.quick_connect()
            .status(&status.secret, NOW + 2)
            .expect("a status")
            .authorized
    );
    let authenticated = auth
        .authenticate(&status.secret, NOW + 3)
        .await
        .expect("a token");
    assert_eq!(authenticated.user.id, user.id);
    let token = authenticated.token.expose().to_owned();
    assert_eq!(token.len(), 64);
    let (found, device) = auth
        .device(&token, NOW + 4)
        .expect("a read")
        .expect("a device");
    assert_eq!(found.id, user.id);
    assert_eq!(device.device_id, "device-1");
    assert!(matches!(
        auth.authenticate(&status.secret, NOW + 5).await,
        Err(Error::UnknownCode)
    ));
    assert!(matches!(
        auth.authorize(user.id, &status.code, NOW + 6),
        Err(Error::UnknownCode)
    ));
    assert!(auth.logout(&token).await.expect("a logout"));
    assert!(auth.device(&token, NOW + 7).expect("a read").is_none());
}

#[tokio::test]
async fn a_code_expires() {
    let directory = TestDirectory::new();
    let provider = Provider::new();
    let auth = Auth::new(directory.store(), provider.clone(), client_secret());
    let user = linked(&auth, &provider).await.user;
    let status = auth.initiate(client("device-1"), NOW).expect("a request");
    let late = NOW + crabby_config::quick_connect::CODE_LIFETIME.as_secs() as i64;
    assert!(matches!(
        auth.authorize(user.id, &status.code, late),
        Err(Error::UnknownCode)
    ));
    assert!(auth.quick_connect().status(&status.secret, late).is_none());
}

#[tokio::test]
async fn code_attempts_are_limited() {
    let directory = TestDirectory::new();
    let provider = Provider::new();
    let auth = Auth::new(directory.store(), provider.clone(), client_secret());
    let user = linked(&auth, &provider).await.user;
    let status = auth.initiate(client("device-1"), NOW).expect("a request");
    let wrong = if status.code == "000000" {
        "000001"
    } else {
        "000000"
    };
    let limit = crabby_config::quick_connect::ATTEMPTS_PER_MINUTE;
    for _ in 0..limit {
        assert!(matches!(
            auth.authorize(user.id, wrong, NOW),
            Err(Error::UnknownCode)
        ));
    }
    assert!(matches!(
        auth.authorize(user.id, &status.code, NOW),
        Err(Error::TooManyAttempts)
    ));
    auth.authorize(user.id, &status.code, NOW + 60)
        .expect("authorized after a minute");
}

#[tokio::test]
async fn a_request_needs_a_device_id() {
    let directory = TestDirectory::new();
    let auth = Auth::new(directory.store(), Provider::new(), client_secret());
    assert!(auth.initiate(client(""), NOW).is_err());
}

#[tokio::test]
async fn a_refresh_applies_new_claims_and_rotates_the_token() {
    let directory = TestDirectory::new();
    let provider = Provider::new();
    let auth = Auth::new(directory.store(), provider.clone(), client_secret());
    let user = linked(&auth, &provider).await.user;
    let before = auth
        .store()
        .refresh_token(user.id)
        .expect("a read")
        .expect("a token")
        .expose()
        .to_owned();
    provider.set_claim(oidc::claims::QUALITY, json!("2160p"));
    provider.set_claim("preferred_username", json!("alice2"));
    assert_eq!(
        auth.refresh(user.id, NOW + 10).await.expect("a refresh"),
        Refreshed::Updated {
            warnings: Vec::new()
        }
    );
    let after = auth.store().user(user.id).expect("a read").expect("a user");
    assert_eq!(after.name, "alice2");
    assert_eq!(
        Preferences::from_json(&after.preferences).quality,
        Quality::P2160
    );
    let rotated = auth
        .store()
        .refresh_token(user.id)
        .expect("a read")
        .expect("a token");
    assert_ne!(rotated.expose(), before);
}

#[tokio::test]
async fn a_revoked_user_loses_all_devices() {
    let directory = TestDirectory::new();
    let provider = Provider::new();
    let auth = Auth::new(directory.store(), provider.clone(), client_secret());
    let linked = linked(&auth, &provider).await;
    let user = linked.user;
    let mut tokens = Vec::new();
    for device in ["device-1", "device-2"] {
        let status = auth.initiate(client(device), NOW).expect("a request");
        auth.authorize(user.id, &status.code, NOW)
            .expect("authorized");
        tokens.push(
            auth.authenticate(&status.secret, NOW)
                .await
                .expect("a token")
                .token,
        );
    }
    assert_eq!(auth.store().devices(user.id).expect("a read").len(), 2);
    provider.state().revoked = true;
    assert_eq!(
        auth.refresh(user.id, NOW + 10).await.expect("a refresh"),
        Refreshed::Revoked
    );
    assert!(auth.store().devices(user.id).expect("a read").is_empty());
    for token in &tokens {
        assert!(
            auth.device(token.expose(), NOW + 11)
                .expect("a read")
                .is_none()
        );
    }
    assert!(
        auth.store()
            .refresh_token(user.id)
            .expect("a read")
            .is_none()
    );
    assert!(auth.sessions().get(&linked.session, NOW + 11).is_none());
    assert_eq!(
        auth.refresh(user.id, NOW + 20).await.expect("a refresh"),
        Refreshed::NoToken
    );
}

#[tokio::test]
async fn an_unreachable_provider_keeps_the_devices() {
    let directory = TestDirectory::new();
    let provider = Provider::new();
    let auth = Auth::new(directory.store(), provider.clone(), client_secret());
    let user = linked(&auth, &provider).await.user;
    let status = auth.initiate(client("device-1"), NOW).expect("a request");
    auth.authorize(user.id, &status.code, NOW)
        .expect("authorized");
    auth.authenticate(&status.secret, NOW)
        .await
        .expect("a token");
    provider.state().issuer_override = Some("https://evil.example.org".into());
    assert!(auth.refresh(user.id, NOW + 10).await.is_err());
    assert_eq!(auth.store().devices(user.id).expect("a read").len(), 1);
    assert!(
        auth.store()
            .refresh_token(user.id)
            .expect("a read")
            .is_some()
    );
}

#[tokio::test]
async fn a_code_authorized_before_a_revocation_gives_no_token() {
    let directory = TestDirectory::new();
    let provider = Provider::new();
    let auth = Auth::new(directory.store(), provider.clone(), client_secret());
    let user = linked(&auth, &provider).await.user;
    let status = auth.initiate(client("device-1"), NOW).expect("a request");
    auth.authorize(user.id, &status.code, NOW)
        .expect("authorized");
    provider.state().revoked = true;
    assert_eq!(
        auth.refresh(user.id, NOW + 10).await.expect("a refresh"),
        Refreshed::Revoked
    );
    assert!(auth.authenticate(&status.secret, NOW + 11).await.is_err());
    assert!(auth.store().devices(user.id).expect("a read").is_empty());
}

#[tokio::test]
async fn a_refresh_without_claims_keeps_the_user() {
    let directory = TestDirectory::new();
    let provider = Provider::new();
    provider.set_claim(oidc::claims::QUALITY, json!("2160p"));
    let auth = Auth::new(directory.store(), provider.clone(), client_secret());
    let user = linked(&auth, &provider).await.user;
    {
        let mut state = provider.state();
        state.without_userinfo = true;
        state.refresh_without_id_token = true;
    }
    let fresh = Auth::new(directory.store(), provider.clone(), client_secret());
    let before = fresh
        .store()
        .refresh_token(user.id)
        .expect("a read")
        .expect("a token")
        .expose()
        .to_owned();
    assert_eq!(
        fresh.refresh(user.id, NOW + 10).await.expect("a refresh"),
        Refreshed::Updated {
            warnings: Vec::new()
        }
    );
    let after = fresh
        .store()
        .user(user.id)
        .expect("a read")
        .expect("a user");
    assert_eq!(after.name, "alice");
    assert_eq!(
        Preferences::from_json(&after.preferences).quality,
        Quality::P2160
    );
    let rotated = fresh
        .store()
        .refresh_token(user.id)
        .expect("a read")
        .expect("a token");
    assert_ne!(rotated.expose(), before);
}

#[tokio::test]
async fn provider_errors_other_than_invalid_grant_keep_the_devices() {
    for failure in [
        (500, "server_error"),
        (400, "invalid_client"),
        (401, "invalid_request"),
    ] {
        let directory = TestDirectory::new();
        let provider = Provider::new();
        let auth = Auth::new(directory.store(), provider.clone(), client_secret());
        let user = linked(&auth, &provider).await.user;
        let status = auth.initiate(client("device-1"), NOW).expect("a request");
        auth.authorize(user.id, &status.code, NOW)
            .expect("authorized");
        auth.authenticate(&status.secret, NOW)
            .await
            .expect("a token");
        provider.state().refresh_failure = Some(failure);
        assert!(
            auth.refresh(user.id, NOW + 10).await.is_err(),
            "{failure:?}"
        );
        assert_eq!(auth.store().devices(user.id).expect("a read").len(), 1);
        provider.state().refresh_failure = None;
        assert!(matches!(
            auth.refresh(user.id, NOW + 20).await,
            Ok(Refreshed::Updated { .. })
        ));
    }
}

#[test]
fn a_reply_hides_its_body() {
    let reply = Reply {
        status: 200,
        body: json!({"refresh_token": "secret-token"}),
    };
    assert!(!format!("{reply:?}").contains("secret-token"));
}
