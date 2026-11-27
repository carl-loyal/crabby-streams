use btls::bn::BigNum;
use btls::ec::{EcGroup, EcKey};
use btls::ecdsa::EcdsaSig;
use btls::nid::Nid;
use btls::pkey::Public;
use serde_json::{Map, Value};

use crate::base64url;

const ALGORITHM: &str = "ES256";
const KEY_TYPE: &str = "EC";
const CURVE: &str = "P-256";
const SIGNATURE_USE: &str = "sig";
const COORDINATE_BYTES: usize = 32;
const SIGNATURE_BYTES: usize = 2 * COORDINATE_BYTES;

pub(crate) struct Key {
    id: Option<String>,
    key: EcKey<Public>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TokenError {
    Malformed,
    Algorithm,
    UnknownKey,
    Signature,
}

fn text<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value.get(name).and_then(Value::as_str)
}

fn coordinate(value: &Value, name: &str) -> Option<BigNum> {
    let bytes = base64url::decode(text(value, name)?)?;
    if bytes.len() != COORDINATE_BYTES {
        return None;
    }
    BigNum::from_slice(&bytes).ok()
}

fn key(value: &Value) -> Option<Key> {
    if text(value, "kty")? != KEY_TYPE || text(value, "crv")? != CURVE {
        return None;
    }
    if text(value, "alg").is_some_and(|algorithm| algorithm != ALGORITHM)
        || text(value, "use").is_some_and(|usage| usage != SIGNATURE_USE)
    {
        return None;
    }
    let x = coordinate(value, "x")?;
    let y = coordinate(value, "y")?;
    let group = EcGroup::from_curve_name(Nid::X9_62_PRIME256V1).ok()?;
    let key = EcKey::from_public_key_affine_coordinates(&group, &x, &y).ok()?;
    Some(Key {
        id: text(value, "kid").map(str::to_owned),
        key,
    })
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

fn signature(part: &str) -> Result<EcdsaSig, TokenError> {
    let bytes = base64url::decode(part).ok_or(TokenError::Malformed)?;
    if bytes.len() != SIGNATURE_BYTES {
        return Err(TokenError::Malformed);
    }
    let (r, s) = bytes.split_at(COORDINATE_BYTES);
    let number = |half: &[u8]| BigNum::from_slice(half).map_err(|_| TokenError::Malformed);
    EcdsaSig::from_private_components(number(r)?, number(s)?).map_err(|_| TokenError::Malformed)
}

pub(crate) fn key_id(token: &str) -> Option<String> {
    let header = object(token.split('.').next()?).ok()?;
    header.get("kid").and_then(Value::as_str).map(str::to_owned)
}

pub(crate) fn verify(token: &str, keys: &[Key]) -> Result<Map<String, Value>, TokenError> {
    let mut parts = token.split('.');
    let (Some(header), Some(payload), Some(signed), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(TokenError::Malformed);
    };
    let fields = object(header)?;
    if fields.get("alg").and_then(Value::as_str) != Some(ALGORITHM) {
        return Err(TokenError::Algorithm);
    }
    if fields.contains_key("crit") {
        return Err(TokenError::Malformed);
    }
    let wanted = fields.get("kid").and_then(Value::as_str);
    let candidates: Vec<&Key> = keys
        .iter()
        .filter(|key| wanted.is_none() || key.id.as_deref() == wanted)
        .collect();
    if candidates.is_empty() {
        return Err(TokenError::UnknownKey);
    }
    let signature = signature(signed)?;
    let digest = btls::sha::sha256(&token.as_bytes()[..header.len() + 1 + payload.len()]);
    let valid = candidates
        .iter()
        .any(|candidate| signature.verify(&digest, &candidate.key).unwrap_or(false));
    if !valid {
        return Err(TokenError::Signature);
    }
    object(payload)
}
