use crate::Flavor;
use crate::pattern::bounded;
use crate::pattern::{Pattern, Replace};
use crate::text::{parse_int, remove_file_extension};
use crate::{radarr, sonarr};

pub(crate) struct Common {
    pub(crate) pre_substitution: &'static [Replace],
    pub(crate) website_prefix: &'static Replace,
    pub(crate) website_postfix: &'static Replace,
    pub(crate) clean_torrent_suffix: &'static Replace,
}

pub(crate) static MOVIE_COMMON: Common = Common {
    pre_substitution: &[],
    website_prefix: &radarr::WEBSITE_PREFIX,
    website_postfix: &radarr::WEBSITE_POSTFIX,
    clean_torrent_suffix: &radarr::CLEAN_TORRENT_SUFFIX,
};

pub(crate) static SERIES_COMMON: Common = Common {
    pre_substitution: &sonarr::PRE_SUBSTITUTION,
    website_prefix: &sonarr::WEBSITE_PREFIX,
    website_postfix: &sonarr::WEBSITE_POSTFIX,
    clean_torrent_suffix: &sonarr::CLEAN_TORRENT_SUFFIX,
};

pub(crate) fn common(flavor: Flavor) -> &'static Common {
    match flavor {
        Flavor::Movie => &MOVIE_COMMON,
        Flavor::Series => &SERIES_COMMON,
    }
}

struct Patterns {
    release_group: &'static Pattern,
    invalid: &'static Pattern,
    anime: &'static Pattern,
    exceptions: [&'static Pattern; 2],
    clean: &'static Replace,
}

static MOVIE_PATTERNS: Patterns = Patterns {
    release_group: &radarr::RELEASE_GROUP,
    invalid: &radarr::INVALID_RELEASE_GROUP,
    anime: &radarr::ANIME_RELEASE_GROUP,
    exceptions: [
        &radarr::EXCEPTION_RELEASE_GROUP_EXACT,
        &radarr::EXCEPTION_RELEASE_GROUP,
    ],
    clean: &radarr::CLEAN_RELEASE_GROUP,
};

static SERIES_PATTERNS: Patterns = Patterns {
    release_group: &sonarr::RELEASE_GROUP,
    invalid: &sonarr::INVALID_RELEASE_GROUP,
    anime: &sonarr::ANIME_RELEASE_GROUP,
    exceptions: [
        &sonarr::EXCEPTION_RELEASE_GROUP,
        &sonarr::EXCEPTION_RELEASE_GROUP_EXACT,
    ],
    clean: &sonarr::CLEAN_RELEASE_GROUP,
};

pub fn parse_release_group(flavor: Flavor, title: &str) -> Option<String> {
    bounded(|| release_group(flavor, title)).flatten()
}

fn release_group(flavor: Flavor, title: &str) -> Option<String> {
    let patterns = match flavor {
        Flavor::Movie => &MOVIE_PATTERNS,
        Flavor::Series => &SERIES_PATTERNS,
    };
    let common = common(flavor);
    let mut title = remove_file_extension(flavor, title.trim());
    for replace in common.pre_substitution {
        if replace.try_replace(&mut title) {
            break;
        }
    }
    let title = common.website_prefix.replace(&title);
    let title = common.clean_torrent_suffix.replace(&title);
    if let Some(found) = patterns.anime.find(&title) {
        return Some(found.value("subgroup").to_owned());
    }
    let title = patterns.clean.replace(&title);
    for exception in patterns.exceptions {
        if let Some(found) = exception.last(&title) {
            return Some(found.value("releasegroup").to_owned());
        }
    }
    let found = patterns.release_group.last(&title)?;
    let group = found.value("releasegroup");
    if parse_int(group).is_some() || patterns.invalid.is_match(group) {
        return None;
    }
    Some(group.to_owned())
}
