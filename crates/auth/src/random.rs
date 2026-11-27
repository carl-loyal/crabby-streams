use std::fmt::Write as _;

use crate::{Error, base64url};

const CODE_DIGITS: u32 = 6;
const CODE_RANGE: u32 = 10u32.pow(CODE_DIGITS);
const UNBIASED_LIMIT: u32 = u32::MAX - u32::MAX % CODE_RANGE;

pub(crate) fn bytes<const N: usize>() -> Result<[u8; N], Error> {
    let mut bytes = [0u8; N];
    btls::rand::rand_bytes(&mut bytes).map_err(|_| Error::Random)?;
    Ok(bytes)
}

pub(crate) fn url_token<const N: usize>() -> Result<String, Error> {
    Ok(base64url::encode(&bytes::<N>()?))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

pub(crate) fn digits() -> Result<String, Error> {
    loop {
        let value = u32::from_le_bytes(bytes::<4>()?);
        if value < UNBIASED_LIMIT {
            let width = CODE_DIGITS as usize;
            return Ok(format!("{:0width$}", value % CODE_RANGE));
        }
    }
}
