use crate::pattern::Pattern;
use crate::{radarr, sonarr};

fn compile_all(patterns: &[&Pattern]) {
    for pattern in patterns {
        pattern.get();
    }
}

#[test]
fn every_ported_pattern_compiles() {
    compile_all(&[
        &radarr::SOURCE,
        &radarr::RAW_HD,
        &radarr::BRDISK,
        &radarr::PROPER,
        &radarr::REPACK,
        &radarr::VERSION,
        &radarr::REAL,
        &radarr::RESOLUTION,
        &radarr::ALTERNATIVE_RESOLUTION,
        &radarr::CODEC,
        &radarr::OTHER_SOURCE,
        &radarr::ANIME_BLURAY,
        &radarr::ANIME_WEB_DL,
        &radarr::HIGH_DEF_PDTV,
        &radarr::REMUX,
        &radarr::GERMAN_REMUX,
        &radarr::LANGUAGE,
        &radarr::CASE_SENSITIVE_LANGUAGE,
        &radarr::GERMAN_DUAL_LANGUAGE,
        &radarr::GERMAN_MULTI_LANGUAGE,
        &radarr::RELEASE_GROUP,
        &radarr::INVALID_RELEASE_GROUP,
        &radarr::ANIME_RELEASE_GROUP,
        &radarr::EXCEPTION_RELEASE_GROUP_EXACT,
        &radarr::EXCEPTION_RELEASE_GROUP,
        radarr::CLEAN_RELEASE_GROUP.pattern(),
        radarr::WEBSITE_PREFIX.pattern(),
        radarr::WEBSITE_POSTFIX.pattern(),
        radarr::CLEAN_TORRENT_SUFFIX.pattern(),
        &radarr::FILE_EXTENSION,
        &radarr::REVERSED_TITLE,
        &radarr::ALTERNATIVE_TITLE,
        &radarr::BRACKETED_ALTERNATIVE_TITLE,
        &radarr::NORMALIZE_ALTERNATIVE_TITLE,
        radarr::SIMPLE_TITLE.pattern(),
        &radarr::SIMPLE_RELEASE_TITLE,
        &radarr::CLEAN_QUALITY_BRACKETS,
        &radarr::REQUEST_INFO,
        &sonarr::SOURCE,
        &sonarr::RAW_HD,
        &sonarr::PROPER,
        &sonarr::REPACK,
        &sonarr::VERSION,
        &sonarr::REAL,
        &sonarr::RESOLUTION,
        &sonarr::ALTERNATIVE_RESOLUTION,
        &sonarr::CODEC,
        &sonarr::OTHER_SOURCE,
        &sonarr::ANIME_BLURAY,
        &sonarr::ANIME_WEB_DL,
        &sonarr::HIGH_DEF_PDTV,
        &sonarr::REMUX,
        &sonarr::LANGUAGES_ONLY,
        &sonarr::CASE_SENSITIVE_LANGUAGE,
        &sonarr::GERMAN_DUAL_LANGUAGE,
        &sonarr::GERMAN_MULTI_LANGUAGE,
        &sonarr::RELEASE_GROUP,
        &sonarr::INVALID_RELEASE_GROUP,
        &sonarr::ANIME_RELEASE_GROUP,
        &sonarr::EXCEPTION_RELEASE_GROUP_EXACT,
        &sonarr::EXCEPTION_RELEASE_GROUP,
        sonarr::CLEAN_RELEASE_GROUP.pattern(),
        sonarr::WEBSITE_PREFIX.pattern(),
        sonarr::WEBSITE_POSTFIX.pattern(),
        sonarr::CLEAN_TORRENT_SUFFIX.pattern(),
        &sonarr::FILE_EXTENSION,
        &sonarr::REVERSED_TITLE,
        sonarr::SIMPLE_TITLE.pattern(),
        &sonarr::SIX_DIGIT_AIR_DATE,
        &sonarr::CLEAN_QUALITY_BRACKETS,
        &sonarr::YEAR_IN_TITLE,
        &sonarr::TITLE_COMPONENTS,
        &sonarr::REQUEST_INFO,
    ]);
    for list in [
        &radarr::REPORT_MOVIE_TITLE[..],
        &radarr::REPORT_MOVIE_TITLE_FOLDER,
        &radarr::REJECT_HASHED_RELEASES,
        &sonarr::REPORT_TITLE,
        &sonarr::REJECT_HASHED_RELEASES,
        &sonarr::SEASON_FOLDER,
    ] {
        compile_all(&list.iter().collect::<Vec<_>>());
    }
    for list in [&sonarr::CLEAN_SERIES_TITLE[..], &sonarr::PRE_SUBSTITUTION] {
        for replace in list {
            replace.pattern().get();
        }
    }
}
