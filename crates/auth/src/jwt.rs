use btls::bn::BigNum;
use btls::ec::{EcGroup, EcKey};
use btls::ecdsa::EcdsaSig;
use btls::hash::MessageDigest;
use btls::hmac::Hmac;
use btls::memcmp;
use btls::nid::Nid;
use btls::pkey::{PKey, Public};
use btls::rsa::{Padding, Rsa};
use btls::sign::{RsaPssSaltlen, Verifier};
use crabby_config::SigningAlgorithm;
use serde_json::{Map, Value};

use crate::base64url;

const SIGNATURE_USE: &str = "sig";
const MIN_RSA_BITS: i32 = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Curve {
    P256,
    P384,
    P521,
}

impl Curve {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "P-256" => Some(Self::P256),
            "P-384" => Some(Self::P384),
            "P-521" => Some(Self::P521),
            _ => None,
        }
    }

    const fn nid(self) -> Nid {
        match self {
            Self::P256 => Nid::X9_62_PRIME256V1,
            Self::P384 => Nid::SECP384R1,
            Self::P521 => Nid::SECP521R1,
        }
    }

    const fn coordinate_bytes(self) -> usize {
        match self {
            Self::P256 => 32,
            Self::P384 => 48,
            Self::P521 => 66,
        }
    }
}

#[derive(Clone, Copy)]
enum Hash {
    Sha256,
    Sha384,
    Sha512,
}

impl Hash {
    fn digest(self) -> MessageDigest {
        match self {
            Self::Sha256 => MessageDigest::sha256(),
            Self::Sha384 => MessageDigest::sha384(),
            Self::Sha512 => MessageDigest::sha512(),
        }
    }
}

#[derive(Clone, Copy)]
enum Scheme {
    Hmac,
    Ecdsa(Curve),
    RsaPkcs1,
    RsaPss,
}

const fn method(algorithm: SigningAlgorithm) -> (Scheme, Hash) {
    match algorithm {
        SigningAlgorithm::Hs256 => (Scheme::Hmac, Hash::Sha256),
        SigningAlgorithm::Hs384 => (Scheme::Hmac, Hash::Sha384),
        SigningAlgorithm::Hs512 => (Scheme::Hmac, Hash::Sha512),
        SigningAlgorithm::Es256 => (Scheme::Ecdsa(Curve::P256), Hash::Sha256),
        SigningAlgorithm::Es384 => (Scheme::Ecdsa(Curve::P384), Hash::Sha384),
        SigningAlgorithm::Es512 => (Scheme::Ecdsa(Curve::P521), Hash::Sha512),
        SigningAlgorithm::Rs256 => (Scheme::RsaPkcs1, Hash::Sha256),
        SigningAlgorithm::Rs384 => (Scheme::RsaPkcs1, Hash::Sha384),
        SigningAlgorithm::Rs512 => (Scheme::RsaPkcs1, Hash::Sha512),
        SigningAlgorithm::Ps256 => (Scheme::RsaPss, Hash::Sha256),
        SigningAlgorithm::Ps384 => (Scheme::RsaPss, Hash::Sha384),
        SigningAlgorithm::Ps512 => (Scheme::RsaPss, Hash::Sha512),
    }
}

enum PublicKey {
    Ec { curve: Curve, key: EcKey<Public> },
    Rsa(PKey<Public>),
}

pub(crate) struct Key {
    id: Option<String>,
    algorithm: Option<SigningAlgorithm>,
    public: PublicKey,
}

impl Key {
    fn fits(&self, algorithm: SigningAlgorithm) -> bool {
        if self.algorithm.is_some_and(|own| own != algorithm) {
            return false;
        }
        match (&self.public, method(algorithm).0) {
            (PublicKey::Ec { curve, .. }, Scheme::Ecdsa(wanted)) => *curve == wanted,
            (PublicKey::Rsa(_), Scheme::RsaPkcs1 | Scheme::RsaPss) => true,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TokenError {
    Malformed,
    Algorithm,
    UnknownKey,
    Signature,
    ShortSecret,
}

fn text<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value.get(name).and_then(Value::as_str)
}

fn number(value: &Value, name: &str) -> Option<BigNum> {
    BigNum::from_slice(&base64url::decode(text(value, name)?)?).ok()
}

fn coordinate(value: &Value, name: &str, curve: Curve) -> Option<BigNum> {
    let bytes = base64url::decode(text(value, name)?)?;
    if bytes.len() != curve.coordinate_bytes() {
        return None;
    }
    BigNum::from_slice(&bytes).ok()
}

fn ec_key(value: &Value) -> Option<PublicKey> {
    let curve = Curve::from_name(text(value, "crv")?)?;
    let x = coordinate(value, "x", curve)?;
    let y = coordinate(value, "y", curve)?;
    let group = EcGroup::from_curve_name(curve.nid()).ok()?;
    let key = EcKey::from_public_key_affine_coordinates(&group, &x, &y).ok()?;
    Some(PublicKey::Ec { curve, key })
}

fn rsa_key(value: &Value) -> Option<PublicKey> {
    let modulus = number(value, "n")?;
    if modulus.num_bits() < MIN_RSA_BITS {
        return None;
    }
    let exponent = number(value, "e")?;
    let key = Rsa::from_public_components(modulus, exponent).ok()?;
    Some(PublicKey::Rsa(PKey::from_rsa(key).ok()?))
}

fn key(value: &Value) -> Option<Key> {
    if text(value, "use").is_some_and(|usage| usage != SIGNATURE_USE) {
        return None;
    }
    let algorithm = match text(value, "alg") {
        Some(code) => Some(SigningAlgorithm::from_code(code)?),
        None => None,
    };
    let public = match text(value, "kty")? {
        "EC" => ec_key(value)?,
        "RSA" => rsa_key(value)?,
        _ => return None,
    };
    let key = Key {
        id: text(value, "kid").map(str::to_owned),
        algorithm,
        public,
    };
    algorithm
        .is_none_or(|algorithm| key.fits(algorithm))
        .then_some(key)
}

pub(crate) fn keys(document: &Value) -> Vec<Key> {
    document
        .get("keys")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(key)
        .collect()
}

fn object(part: &str) -> Result<Map<String, Value>, TokenError> {
    let bytes = base64url::decode(part).ok_or(TokenError::Malformed)?;
    match serde_json::from_slice(&bytes) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(TokenError::Malformed),
    }
}

fn ecdsa_signature(bytes: &[u8], curve: Curve) -> Result<EcdsaSig, TokenError> {
    if bytes.len() != 2 * curve.coordinate_bytes() {
        return Err(TokenError::Malformed);
    }
    let (r, s) = bytes.split_at(curve.coordinate_bytes());
    let number = |half: &[u8]| BigNum::from_slice(half).map_err(|_| TokenError::Malformed);
    EcdsaSig::from_private_components(number(r)?, number(s)?).map_err(|_| TokenError::Malformed)
}

fn rsa_verifies(
    key: &PKey<Public>,
    scheme: Scheme,
    hash: Hash,
    signed: &[u8],
    signature: &[u8],
) -> bool {
    let Ok(mut verifier) = Verifier::new(hash.digest(), key) else {
        return false;
    };
    let configured = match scheme {
        Scheme::RsaPss => verifier
            .set_rsa_padding(Padding::PKCS1_PSS)
            .and_then(|()| verifier.set_rsa_pss_saltlen(RsaPssSaltlen::DIGEST_LENGTH))
            .and_then(|()| verifier.set_rsa_mgf1_md(hash.digest())),
        _ => verifier.set_rsa_padding(Padding::PKCS1),
    };
    configured.is_ok() && verifier.verify_oneshot(signature, signed).unwrap_or(false)
}

pub(crate) struct Token<'a> {
    algorithm: SigningAlgorithm,
    key_id: Option<String>,
    signed: &'a str,
    payload: &'a str,
    signature: Vec<u8>,
}

impl<'a> Token<'a> {
    pub(crate) fn parse(token: &'a str, accepted: &[SigningAlgorithm]) -> Result<Self, TokenError> {
        let mut parts = token.split('.');
        let (Some(header), Some(payload), Some(signature), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(TokenError::Malformed);
        };
        let fields = object(header)?;
        let algorithm = fields
            .get("alg")
            .and_then(Value::as_str)
            .and_then(SigningAlgorithm::from_code)
            .filter(|algorithm| accepted.contains(algorithm))
            .ok_or(TokenError::Algorithm)?;
        if fields.contains_key("crit") {
            return Err(TokenError::Malformed);
        }
        Ok(Self {
            algorithm,
            key_id: fields.get("kid").and_then(Value::as_str).map(str::to_owned),
            signed: &token[..header.len() + 1 + payload.len()],
            payload,
            signature: base64url::decode(signature).ok_or(TokenError::Malformed)?,
        })
    }

    pub(crate) const fn named(&self) -> bool {
        self.key_id.is_some()
    }

    pub(crate) const fn symmetric(&self) -> bool {
        matches!(method(self.algorithm).0, Scheme::Hmac)
    }

    pub(crate) fn verify_secret(&self, secret: &[u8]) -> Result<Map<String, Value>, TokenError> {
        let (Scheme::Hmac, hash) = method(self.algorithm) else {
            return Err(TokenError::Algorithm);
        };
        let failed = |_| TokenError::Signature;
        let mut mac = Hmac::init(secret, &hash.digest()).map_err(failed)?;
        mac.update(self.signed.as_bytes()).map_err(failed)?;
        let expected = mac.finalize().map_err(failed)?;
        if secret.len() < expected.len() {
            return Err(TokenError::ShortSecret);
        }
        if self.signature.len() != expected.len() || !memcmp::eq(&self.signature, &expected) {
            return Err(TokenError::Signature);
        }
        object(self.payload)
    }

    pub(crate) fn verify(&self, keys: &[Key]) -> Result<Map<String, Value>, TokenError> {
        let candidates: Vec<&Key> = keys
            .iter()
            .filter(|key| key.fits(self.algorithm))
            .filter(|key| self.key_id.is_none() || key.id == self.key_id)
            .collect();
        if candidates.is_empty() {
            return Err(TokenError::UnknownKey);
        }
        let (scheme, hash) = method(self.algorithm);
        let signed = self.signed.as_bytes();
        let valid = match scheme {
            Scheme::Ecdsa(curve) => {
                let signature = ecdsa_signature(&self.signature, curve)?;
                let digest =
                    btls::hash::hash(hash.digest(), signed).map_err(|_| TokenError::Malformed)?;
                candidates.iter().any(|candidate| match &candidate.public {
                    PublicKey::Ec { key, .. } => signature.verify(&digest, key).unwrap_or(false),
                    PublicKey::Rsa(_) => false,
                })
            }
            Scheme::RsaPkcs1 | Scheme::RsaPss => {
                candidates.iter().any(|candidate| match &candidate.public {
                    PublicKey::Rsa(key) => rsa_verifies(key, scheme, hash, signed, &self.signature),
                    PublicKey::Ec { .. } => false,
                })
            }
            Scheme::Hmac => false,
        };
        if !valid {
            return Err(TokenError::Signature);
        }
        object(self.payload)
    }
}
