pub mod credentials;
mod values;

pub use values::{AnimeAudio, Encoder, Language, Protocol, Quality, SigningAlgorithm};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IndexerLimits {
    pub concurrent_requests: Option<u32>,
    pub requests_per_day: Option<u32>,
    pub grabs_per_day: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Indexer {
    pub name: &'static str,
    pub url: &'static str,
    pub api_key: bool,
    pub spoof: bool,
    pub happy_eyeballs: bool,
    pub limits: IndexerLimits,
}

impl Indexer {
    pub fn credential_name(&self) -> String {
        format!("{}{}", credentials::INDEXER_PREFIX, self.name)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SubtitleLimits {
    pub concurrent_requests: u32,
    pub requests_per_second: Option<u32>,
    pub requests_per_minute: Option<u32>,
    pub requests_per_hour: Option<u32>,
    pub requests_per_day: Option<u32>,
    pub downloads_per_day: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubtitleSource {
    pub enabled: bool,
    pub url: &'static str,
    pub storage_url: Option<&'static str>,
    pub limits: SubtitleLimits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Addon {
    pub name: &'static str,
    pub url: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Listen {
    Tcp(std::net::SocketAddr),
    Unix(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileSet {
    pub en_1080p: &'static str,
    pub en_2160p: &'static str,
    pub de_1080p: &'static str,
    pub de_2160p: &'static str,
}

impl ProfileSet {
    pub const fn pick(&self, language: Language, quality: Quality) -> &'static str {
        match (language, quality) {
            (Language::En, Quality::P1080) => self.en_1080p,
            (Language::En, Quality::P2160) => self.en_2160p,
            (Language::De, Quality::P1080) => self.de_1080p,
            (Language::De, Quality::P2160) => self.de_2160p,
        }
    }
}

include!(concat!(env!("OUT_DIR"), "/settings.rs"));

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence_lists_cover_each_value_once() {
        assert_eq!(oidc::precedence::LANGUAGE.len(), Language::ALL.len());
        assert_eq!(oidc::precedence::QUALITY.len(), Quality::ALL.len());
        assert_eq!(oidc::precedence::ANIME_AUDIO.len(), AnimeAudio::ALL.len());
        for language in Language::ALL {
            assert!(oidc::precedence::LANGUAGE.contains(language));
        }
    }

    #[test]
    fn codes_round_trip() {
        for quality in Quality::ALL {
            assert_eq!(Quality::from_code(quality.code()), Some(*quality));
        }
        assert_eq!(Language::from_code("fr"), None);
    }

    #[test]
    fn profile_set_picks_by_language_and_quality() {
        let set = ProfileSet {
            en_1080p: "a",
            en_2160p: "b",
            de_1080p: "c",
            de_2160p: "d",
        };
        assert_eq!(set.pick(Language::De, Quality::P2160), "d");
        assert_eq!(set.pick(Language::En, Quality::P1080), "a");
    }

    #[test]
    fn urls_have_no_trailing_slash() {
        for url in [
            PUBLIC_URL,
            tmdb::API_URL,
            torbox::API_URL,
            segments::THEINTRODB_URL,
            subtitles::OPENSUBTITLES.url,
            subtitles::SUBDL.url,
            subtitles::SUBSOURCE.url,
            subtitles::GESTDOWN.url,
            subtitles::TSUKIHIME.url,
            subtitles::TSUKIHIME.storage_url.unwrap_or_default(),
        ] {
            assert!(!url.ends_with('/'), "{url}");
        }
    }

    #[test]
    fn torbox_hosts_carry_the_credentials() {
        assert!(torbox::CREDENTIAL_HOSTS.contains(&usenet::NNTP_HOST));
    }
}
