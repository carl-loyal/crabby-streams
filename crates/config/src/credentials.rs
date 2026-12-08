use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

use crate::{Indexer, SigningAlgorithm, oidc, sources, subtitles, usenet};

pub const DIRECTORY_VARIABLE: &str = "CREDENTIALS_DIRECTORY";
pub const TORBOX_API_KEY: &str = "torbox-api-key";
pub const TORBOX_NNTP_USERNAME: &str = "torbox-nntp-username";
pub const TORBOX_NNTP_PASSWORD: &str = "torbox-nntp-password";
pub const TMDB_READ_TOKEN: &str = "tmdb-read-token";
pub const OIDC_CLIENT_SECRET: &str = "oidc-client-secret";
pub const STORAGE_KEY: &str = "storage-key";
pub const INDEXER_PREFIX: &str = "indexer-";
pub const OPENSUBTITLES_API_KEY: &str = "opensubtitles-api-key";
pub const OPENSUBTITLES_USERNAME: &str = "opensubtitles-username";
pub const OPENSUBTITLES_PASSWORD: &str = "opensubtitles-password";
pub const SUBDL_API_KEY: &str = "subdl-api-key";
pub const SUBSOURCE_API_KEY: &str = "subsource-api-key";
pub const THEINTRODB_API_KEY: &str = "theintrodb-api-key";

pub struct Secret(String);

impl Secret {
    pub fn expose(&self) -> &str {
        &self.0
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
pub struct OpenSubtitlesLogin {
    pub api_key: Secret,
    pub username: Secret,
    pub password: Secret,
}

#[derive(Debug, Default)]
pub struct SubtitleKeys {
    pub opensubtitles: Option<OpenSubtitlesLogin>,
    pub subdl: Option<Secret>,
    pub subsource: Option<Secret>,
}

#[derive(Debug)]
pub struct Credentials {
    pub torbox_api_key: Secret,
    pub tmdb_read_token: Secret,
    pub oidc_client_secret: Secret,
    pub storage_key: Secret,
    pub nntp: Option<NntpLogin>,
    pub indexer_keys: Vec<IndexerKey>,
    pub subtitles: SubtitleKeys,
    pub theintrodb_api_key: Option<Secret>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Needs {
    nntp: bool,
    opensubtitles: bool,
    subdl: bool,
    subsource: bool,
    client_secret_bytes: usize,
}

const SHA256_BYTES: usize = 32;
const SHA384_BYTES: usize = 48;
const SHA512_BYTES: usize = 64;

const fn hmac_key_bytes(algorithms: &[SigningAlgorithm]) -> usize {
    let mut longest = 0;
    let mut index = 0;
    while index < algorithms.len() {
        let bytes = match algorithms[index] {
            SigningAlgorithm::Hs256 => SHA256_BYTES,
            SigningAlgorithm::Hs384 => SHA384_BYTES,
            SigningAlgorithm::Hs512 => SHA512_BYTES,
            _ => 0,
        };
        if bytes > longest {
            longest = bytes;
        }
        index += 1;
    }
    longest
}

const NEEDS: Needs = Needs {
    nntp: usenet::DIRECT_STREAMING,
    opensubtitles: subtitles::OPENSUBTITLES.enabled,
    subdl: subtitles::SUBDL.enabled,
    subsource: subtitles::SUBSOURCE.enabled,
    client_secret_bytes: hmac_key_bytes(oidc::SIGNING_ALGORITHMS),
};

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    NoDirectory,
    RelativeDirectory,
    Missing(String),
    Unreadable { name: String, kind: io::ErrorKind },
    Empty(String),
    NotText(String),
    ControlCharacter(String),
    Short { name: String, bytes: usize },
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
            Self::Short { name, bytes } => write!(
                formatter,
                "the credential {name} must have at least {bytes} bytes for the HMAC \
                 algorithms of oidc.signing-algorithms"
            ),
        }
    }
}

impl std::error::Error for Error {}

pub fn load() -> Result<Credentials, Error> {
    let directory = std::env::var_os(DIRECTORY_VARIABLE).ok_or(Error::NoDirectory)?;
    load_from(Path::new(&directory))
}

pub fn load_from(directory: &Path) -> Result<Credentials, Error> {
    load_with(directory, NEEDS)
}

fn read_if(directory: &Path, needed: bool, name: &str) -> Result<Option<Secret>, Error> {
    needed.then(|| read(directory, name)).transpose()
}

fn subtitle_keys(directory: &Path, needs: Needs) -> Result<SubtitleKeys, Error> {
    let opensubtitles = if needs.opensubtitles {
        Some(OpenSubtitlesLogin {
            api_key: read(directory, OPENSUBTITLES_API_KEY)?,
            username: read(directory, OPENSUBTITLES_USERNAME)?,
            password: read(directory, OPENSUBTITLES_PASSWORD)?,
        })
    } else {
        None
    };
    Ok(SubtitleKeys {
        opensubtitles,
        subdl: read_if(directory, needs.subdl, SUBDL_API_KEY)?,
        subsource: read_if(directory, needs.subsource, SUBSOURCE_API_KEY)?,
    })
}

fn load_with(directory: &Path, needs: Needs) -> Result<Credentials, Error> {
    if !directory.is_absolute() {
        return Err(Error::RelativeDirectory);
    }
    let nntp = if needs.nntp {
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
        oidc_client_secret: client_secret(directory, needs)?,
        storage_key: read(directory, STORAGE_KEY)?,
        nntp,
        indexer_keys,
        subtitles: subtitle_keys(directory, needs)?,
        theintrodb_api_key: read_optional(directory, THEINTRODB_API_KEY)?,
    })
}

fn client_secret(directory: &Path, needs: Needs) -> Result<Secret, Error> {
    let secret = read(directory, OIDC_CLIENT_SECRET)?;
    if secret.expose().len() < needs.client_secret_bytes {
        return Err(Error::Short {
            name: OIDC_CLIENT_SECRET.to_owned(),
            bytes: needs.client_secret_bytes,
        });
    }
    Ok(secret)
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
            for name in [
                OPENSUBTITLES_API_KEY,
                OPENSUBTITLES_USERNAME,
                OPENSUBTITLES_PASSWORD,
                SUBDL_API_KEY,
                SUBSOURCE_API_KEY,
            ] {
                directory.put(name, format!("value-of-{name}").as_bytes());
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

    const NNTP: Needs = Needs {
        nntp: true,
        opensubtitles: false,
        subdl: false,
        subsource: false,
        client_secret_bytes: 0,
    };

    const ALL_SUBTITLES: Needs = Needs {
        nntp: false,
        opensubtitles: true,
        subdl: true,
        subsource: true,
        client_secret_bytes: 0,
    };

    #[test]
    fn the_hmac_algorithms_set_the_shortest_client_secret() {
        use SigningAlgorithm::{Es256, Hs256, Hs384, Hs512, Ps512};
        assert_eq!(hmac_key_bytes(&[Es256, Ps512]), 0);
        assert_eq!(hmac_key_bytes(&[Es256, Hs256]), SHA256_BYTES);
        assert_eq!(hmac_key_bytes(&[Hs384, Es256]), SHA384_BYTES);
        assert_eq!(hmac_key_bytes(&[Hs256, Hs512, Hs384]), SHA512_BYTES);
        let directory = Directory::complete();
        let length = format!("value-of-{OIDC_CLIENT_SECRET}").len();
        let needs = |bytes| Needs {
            client_secret_bytes: bytes,
            ..Needs::default()
        };
        assert!(load_with(&directory.0, needs(length)).is_ok());
        let error = load_with(&directory.0, needs(length + 1)).expect_err("a short secret");
        assert_eq!(
            error,
            Error::Short {
                name: OIDC_CLIENT_SECRET.to_owned(),
                bytes: length + 1,
            }
        );
        assert!(!error.to_string().contains("value-of"));
    }

    #[test]
    fn optional_nntp_login_needs_both_files() {
        let directory = Directory::complete();
        let _ = fs::remove_file(directory.0.join(TORBOX_NNTP_PASSWORD));
        directory.put(TORBOX_NNTP_USERNAME, b"user");
        let credentials = load_with(&directory.0, Needs::default()).expect("load the credentials");
        assert!(credentials.nntp.is_none());
        directory.put(TORBOX_NNTP_PASSWORD, b"password");
        let credentials = load_with(&directory.0, Needs::default()).expect("load the credentials");
        assert!(credentials.nntp.is_some());
    }

    #[test]
    fn required_nntp_login_must_exist() {
        let directory = Directory::complete();
        let _ = fs::remove_file(directory.0.join(TORBOX_NNTP_USERNAME));
        directory.put(TORBOX_NNTP_PASSWORD, b"password");
        let error = load_with(&directory.0, NNTP).expect_err("the user name is missing");
        assert_eq!(error, Error::Missing(TORBOX_NNTP_USERNAME.to_owned()));
        directory.put(TORBOX_NNTP_USERNAME, b"user");
        let credentials = load_with(&directory.0, NNTP).expect("load the credentials");
        assert_eq!(
            credentials.nntp.expect("the login").username.expose(),
            "user"
        );
    }

    #[test]
    fn the_theintrodb_key_is_read_only_when_it_is_there() {
        let directory = Directory::complete();
        let credentials = load_with(&directory.0, NEEDS).expect("load the credentials");
        assert!(credentials.theintrodb_api_key.is_none());
        directory.put(THEINTRODB_API_KEY, b"value-of-theintrodb-api-key\n");
        let credentials = load_with(&directory.0, NEEDS).expect("load the credentials");
        assert_eq!(
            credentials
                .theintrodb_api_key
                .expect("the TheIntroDB key")
                .expose(),
            "value-of-theintrodb-api-key"
        );
    }

    #[test]
    fn a_disabled_subtitle_source_reads_no_key() {
        let directory = Directory::complete();
        let credentials = load_with(&directory.0, Needs::default()).expect("load the credentials");
        assert!(credentials.subtitles.opensubtitles.is_none());
        assert!(credentials.subtitles.subdl.is_none());
        assert!(credentials.subtitles.subsource.is_none());
    }

    #[test]
    fn an_enabled_subtitle_source_reads_its_keys() {
        let directory = Directory::complete();
        let credentials = load_with(&directory.0, ALL_SUBTITLES).expect("load the credentials");
        let login = credentials
            .subtitles
            .opensubtitles
            .expect("the OpenSubtitles login");
        assert_eq!(login.username.expose(), "value-of-opensubtitles-username");
        assert_eq!(
            credentials.subtitles.subdl.expect("the SubDL key").expose(),
            "value-of-subdl-api-key"
        );
        assert!(credentials.subtitles.subsource.is_some());
    }

    #[test]
    fn an_enabled_subtitle_source_needs_each_key() {
        for name in [
            OPENSUBTITLES_API_KEY,
            OPENSUBTITLES_USERNAME,
            OPENSUBTITLES_PASSWORD,
            SUBDL_API_KEY,
            SUBSOURCE_API_KEY,
        ] {
            let directory = Directory::complete();
            fs::remove_file(directory.0.join(name)).expect("remove a key");
            let error = load_with(&directory.0, ALL_SUBTITLES).expect_err("a key is missing");
            assert_eq!(error, Error::Missing(name.to_owned()));
        }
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
