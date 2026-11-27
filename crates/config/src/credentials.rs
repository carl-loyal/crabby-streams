use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

use crate::{Indexer, sources, usenet};

pub const DIRECTORY_VARIABLE: &str = "CREDENTIALS_DIRECTORY";
pub const TORBOX_API_KEY: &str = "torbox-api-key";
pub const TORBOX_NNTP_USERNAME: &str = "torbox-nntp-username";
pub const TORBOX_NNTP_PASSWORD: &str = "torbox-nntp-password";
pub const TMDB_READ_TOKEN: &str = "tmdb-read-token";
pub const OIDC_CLIENT_SECRET: &str = "oidc-client-secret";
pub const STORAGE_KEY: &str = "storage-key";
pub const INDEXER_PREFIX: &str = "indexer-";

pub struct Secret(String);

impl Secret {
    pub fn expose(&self) -> &str {
        &self.0
    }

    #[cfg(any(test, feature = "test-secrets"))]
    pub fn for_tests(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Secret(redacted)")
    }
}

impl From<String> for Secret {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        let mut bytes = std::mem::take(&mut self.0).into_bytes();
        bytes.fill(0);
        std::hint::black_box(&bytes);
    }
}

#[derive(Debug)]
pub struct NntpLogin {
    pub username: Secret,
    pub password: Secret,
}

#[derive(Debug)]
pub struct IndexerKey {
    pub indexer: Indexer,
    pub key: Secret,
}

#[derive(Debug)]
pub struct Credentials {
    pub torbox_api_key: Secret,
    pub tmdb_read_token: Secret,
    pub oidc_client_secret: Secret,
    pub storage_key: Secret,
    pub nntp: Option<NntpLogin>,
    pub indexer_keys: Vec<IndexerKey>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    NoDirectory,
    RelativeDirectory,
    Missing(String),
    Unreadable { name: String, kind: io::ErrorKind },
    Empty(String),
    NotText(String),
    ControlCharacter(String),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoDirectory => write!(
                formatter,
                "{DIRECTORY_VARIABLE} is not set. Start the server with systemd credentials"
            ),
            Self::RelativeDirectory => {
                write!(formatter, "{DIRECTORY_VARIABLE} is not an absolute path")
            }
            Self::Missing(name) => write!(formatter, "the credential {name} is missing"),
            Self::Unreadable { name, kind } => {
                write!(formatter, "cannot read the credential {name}: {kind}")
            }
            Self::Empty(name) => write!(formatter, "the credential {name} is empty"),
            Self::NotText(name) => write!(formatter, "the credential {name} is not UTF-8 text"),
            Self::ControlCharacter(name) => {
                write!(
                    formatter,
                    "the credential {name} contains a control character"
                )
            }
        }
    }
}

impl std::error::Error for Error {}

pub fn load() -> Result<Credentials, Error> {
    let directory = std::env::var_os(DIRECTORY_VARIABLE).ok_or(Error::NoDirectory)?;
    load_from(Path::new(&directory))
}

pub fn load_from(directory: &Path) -> Result<Credentials, Error> {
    load_with(directory, usenet::DIRECT_STREAMING)
}

fn load_with(directory: &Path, nntp_required: bool) -> Result<Credentials, Error> {
    if !directory.is_absolute() {
        return Err(Error::RelativeDirectory);
    }
    let nntp = if nntp_required {
        Some(NntpLogin {
            username: read(directory, TORBOX_NNTP_USERNAME)?,
            password: read(directory, TORBOX_NNTP_PASSWORD)?,
        })
    } else {
        let username = read_optional(directory, TORBOX_NNTP_USERNAME)?;
        let password = read_optional(directory, TORBOX_NNTP_PASSWORD)?;
        username
            .zip(password)
            .map(|(username, password)| NntpLogin { username, password })
    };

    let indexer_keys = sources::TORZNAB
        .iter()
        .chain(sources::NEWZNAB)
        .filter(|indexer| indexer.api_key)
        .map(|indexer| {
            Ok(IndexerKey {
                indexer: *indexer,
                key: read(directory, &indexer.credential_name())?,
            })
        })
        .collect::<Result<_, Error>>()?;

    Ok(Credentials {
        torbox_api_key: read(directory, TORBOX_API_KEY)?,
        tmdb_read_token: read(directory, TMDB_READ_TOKEN)?,
        oidc_client_secret: read(directory, OIDC_CLIENT_SECRET)?,
        storage_key: read(directory, STORAGE_KEY)?,
        nntp,
        indexer_keys,
    })
}

fn read(directory: &Path, name: &str) -> Result<Secret, Error> {
    read_optional(directory, name)?.ok_or_else(|| Error::Missing(name.to_owned()))
}

fn read_optional(directory: &Path, name: &str) -> Result<Option<Secret>, Error> {
    let bytes = match fs::read(directory.join(name)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(Error::Unreadable {
                name: name.to_owned(),
                kind: error.kind(),
            });
        }
    };
    let text = String::from_utf8(bytes).map_err(|error| {
        let mut bytes = error.into_bytes();
        bytes.fill(0);
        Error::NotText(name.to_owned())
    })?;
    let secret = Secret(text);
    let trimmed = secret
        .expose()
        .trim_matches(|letter: char| letter.is_ascii_whitespace());
    if trimmed.is_empty() {
        return Err(Error::Empty(name.to_owned()));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(Error::ControlCharacter(name.to_owned()));
    }
    if trimmed.len() == secret.expose().len() {
        return Ok(Some(secret));
    }
    Ok(Some(Secret(trimmed.to_owned())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_DIRECTORY: AtomicUsize = AtomicUsize::new(0);

    struct Directory(PathBuf);

    impl Directory {
        fn new() -> Self {
            let number = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "crabby-credentials-{}-{number}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create the test directory");
            Self(path)
        }

        fn put(&self, name: &str, value: &[u8]) {
            fs::write(self.0.join(name), value).expect("write a test credential");
        }

        fn complete() -> Self {
            let directory = Self::new();
            for name in [
                TORBOX_API_KEY,
                TMDB_READ_TOKEN,
                OIDC_CLIENT_SECRET,
                STORAGE_KEY,
            ] {
                directory.put(name, format!("value-of-{name}\n").as_bytes());
            }
            for indexer in sources::TORZNAB.iter().chain(sources::NEWZNAB) {
                directory.put(&indexer.credential_name(), b"indexer-value");
            }
            if usenet::DIRECT_STREAMING {
                directory.put(TORBOX_NNTP_USERNAME, b"user");
                directory.put(TORBOX_NNTP_PASSWORD, b"password");
            }
            directory
        }
    }

    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn loads_and_trims_each_credential() {
        let directory = Directory::complete();
        let credentials = load_from(&directory.0).expect("load the credentials");
        assert_eq!(
            credentials.torbox_api_key.expose(),
            "value-of-torbox-api-key"
        );
        assert_eq!(credentials.storage_key.expose(), "value-of-storage-key");
    }

    #[test]
    fn debug_output_hides_the_values() {
        let directory = Directory::complete();
        let credentials = load_from(&directory.0).expect("load the credentials");
        let shown = format!("{credentials:?}");
        assert!(!shown.contains("value-of"), "{shown}");
        assert!(shown.contains("redacted"));
    }

    #[test]
    fn a_missing_credential_names_only_the_file() {
        let directory = Directory::complete();
        fs::remove_file(directory.0.join(TMDB_READ_TOKEN)).expect("remove a credential");
        let error = load_from(&directory.0).expect_err("the token is missing");
        assert_eq!(error, Error::Missing(TMDB_READ_TOKEN.to_owned()));
        assert_eq!(
            error.to_string(),
            "the credential tmdb-read-token is missing"
        );
    }

    #[test]
    fn an_empty_credential_is_an_error() {
        let directory = Directory::complete();
        directory.put(STORAGE_KEY, b" \n");
        let error = load_from(&directory.0).expect_err("the key is empty");
        assert_eq!(error, Error::Empty(STORAGE_KEY.to_owned()));
    }

    #[test]
    fn binary_data_is_not_shown() {
        let directory = Directory::complete();
        directory.put(OIDC_CLIENT_SECRET, &[0xff, 0xfe, 0x00]);
        let error = load_from(&directory.0).expect_err("the secret is binary");
        assert_eq!(error, Error::NotText(OIDC_CLIENT_SECRET.to_owned()));
    }

    #[test]
    fn optional_nntp_login_needs_both_files() {
        let directory = Directory::complete();
        directory.put(TORBOX_NNTP_USERNAME, b"user");
        let credentials = load_with(&directory.0, false).expect("load the credentials");
        assert!(credentials.nntp.is_none());
        directory.put(TORBOX_NNTP_PASSWORD, b"password");
        let credentials = load_with(&directory.0, false).expect("load the credentials");
        assert!(credentials.nntp.is_some());
    }

    #[test]
    fn required_nntp_login_must_exist() {
        let directory = Directory::complete();
        let _ = fs::remove_file(directory.0.join(TORBOX_NNTP_USERNAME));
        directory.put(TORBOX_NNTP_PASSWORD, b"password");
        let error = load_with(&directory.0, true).expect_err("the user name is missing");
        assert_eq!(error, Error::Missing(TORBOX_NNTP_USERNAME.to_owned()));
        directory.put(TORBOX_NNTP_USERNAME, b"user");
        let credentials = load_with(&directory.0, true).expect("load the credentials");
        assert_eq!(
            credentials.nntp.expect("the login").username.expose(),
            "user"
        );
    }

    #[test]
    fn a_relative_directory_is_an_error() {
        assert_eq!(
            load_from(Path::new("")).expect_err("the path is empty"),
            Error::RelativeDirectory
        );
        assert_eq!(
            load_from(Path::new("credentials")).expect_err("the path is relative"),
            Error::RelativeDirectory
        );
    }

    #[test]
    fn a_control_character_is_an_error() {
        let directory = Directory::complete();
        directory.put(TORBOX_API_KEY, b"first\r\nInjected: header");
        let error = load_from(&directory.0).expect_err("the key has a line break");
        assert_eq!(error, Error::ControlCharacter(TORBOX_API_KEY.to_owned()));
    }
}
