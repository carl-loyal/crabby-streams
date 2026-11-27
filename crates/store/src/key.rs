use btls::aead::{AeadCtx, Algorithm};
use btls::hash::hmac_sha256;
use btls::rand::rand_bytes;

use crate::Error;

const KEY_SALT: &[u8] = b"crabby-streams storage";
const KEY_INFO: &[u8] = b"crabby-streams storage key 1";
const MINIMUM_SECRET_BYTES: usize = 32;
const FORMAT_VERSION: u8 = 1;
const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 24;
const TAG_BYTES: usize = 16;
const HEADER_BYTES: usize = 1 + NONCE_BYTES;
const FIRST_BLOCK: u8 = 1;

pub(crate) fn hkdf_sha256(
    salt: &[u8],
    secret: &[u8],
    info: &[u8],
) -> Result<[u8; KEY_BYTES], Error> {
    let pseudo_random_key = hmac_sha256(salt, secret).map_err(|_| Error::Crypto)?;
    let mut block = Vec::with_capacity(info.len() + 1);
    block.extend_from_slice(info);
    block.push(FIRST_BLOCK);
    hmac_sha256(&pseudo_random_key, &block).map_err(|_| Error::Crypto)
}

pub struct StorageKey {
    bytes: [u8; KEY_BYTES],
}

impl StorageKey {
    pub fn derive(secret: &str) -> Result<Self, Error> {
        if secret.len() < MINIMUM_SECRET_BYTES {
            return Err(Error::WeakKey {
                minimum: MINIMUM_SECRET_BYTES,
            });
        }
        Ok(Self {
            bytes: hkdf_sha256(KEY_SALT, secret.as_bytes(), KEY_INFO)?,
        })
    }

    fn context(&self) -> Result<AeadCtx, Error> {
        AeadCtx::new_default_tag(&Algorithm::xchacha20_poly1305(), &self.bytes)
            .map_err(|_| Error::Crypto)
    }

    fn associated_data(purpose: &[u8]) -> Vec<u8> {
        let mut data = Vec::with_capacity(purpose.len() + 1);
        data.push(FORMAT_VERSION);
        data.extend_from_slice(purpose);
        data
    }

    pub fn seal(&self, purpose: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, Error> {
        let mut sealed = vec![0; HEADER_BYTES + plaintext.len() + TAG_BYTES];
        let (header, rest) = sealed.split_at_mut(HEADER_BYTES);
        header[0] = FORMAT_VERSION;
        let nonce = &mut header[1..];
        rand_bytes(nonce).map_err(|_| Error::Crypto)?;
        let (body, tag) = rest.split_at_mut(plaintext.len());
        body.copy_from_slice(plaintext);
        let written = self
            .context()?
            .seal_in_place(nonce, body, tag, &Self::associated_data(purpose))
            .map_err(|_| Error::Crypto)?
            .len();
        if written != TAG_BYTES {
            return Err(Error::Crypto);
        }
        Ok(sealed)
    }

    pub fn open(&self, purpose: &[u8], sealed: &[u8]) -> Result<Vec<u8>, Error> {
        if sealed.len() < HEADER_BYTES + TAG_BYTES || sealed[0] != FORMAT_VERSION {
            return Err(Error::Crypto);
        }
        let (header, rest) = sealed.split_at(HEADER_BYTES);
        let (body, tag) = rest.split_at(rest.len() - TAG_BYTES);
        let mut plaintext = body.to_vec();
        self.context()?
            .open_in_place(
                &header[1..],
                &mut plaintext,
                tag,
                &Self::associated_data(purpose),
            )
            .map_err(|_| Error::Crypto)?;
        Ok(plaintext)
    }
}

impl Drop for StorageKey {
    fn drop(&mut self) {
        self.bytes.fill(0);
        std::hint::black_box(&self.bytes);
    }
}
