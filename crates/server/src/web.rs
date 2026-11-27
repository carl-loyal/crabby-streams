use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::{HeaderMap, Uri};
use crabby_auth::Authorization;

const AUTHORIZATION_HEADERS: [&str; 2] = ["authorization", "x-emby-authorization"];
const TOKEN_HEADERS: [&str; 2] = ["x-emby-token", "x-mediabrowser-token"];
const TOKEN_PARAMETERS: [&str; 2] = ["api_key", "apikey"];
const SECONDS_PER_DAY: i64 = 86_400;
const SECONDS_PER_HOUR: i64 = 3600;
const SECONDS_PER_MINUTE: i64 = 60;
const MINUTES_PER_HOUR: i64 = 60;
const DAYS_PER_YEAR: i64 = 365;
const DAYS_PER_FOUR_YEARS: i64 = 1460;
const DAYS_PER_CENTURY: i64 = 36_524;
const DAYS_PER_ERA: i64 = 146_097;
const YEARS_PER_LEAP: i64 = 4;
const YEARS_PER_CENTURY: i64 = 100;
const YEARS_PER_ERA: i64 = 400;
const DAYS_FROM_YEAR_ZERO: i64 = 719_468;
const DAYS_PER_FIVE_MONTHS: i64 = 153;
const MONTHS_PER_CYCLE: i64 = 5;
const MONTH_ROUNDING: i64 = 2;
const MARCH: i64 = 3;
const MONTHS_FROM_MARCH_TO_DECEMBER: i64 = 10;
const MONTHS_BEFORE_MARCH: i64 = 2;
const MONTHS_FROM_JANUARY: i64 = 9;

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

pub fn pairs(text: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(text.as_bytes())
        .map(|(key, value)| (key.to_ascii_lowercase(), value.into_owned()))
        .collect()
}

pub fn query(uri: &Uri) -> HashMap<String, String> {
    pairs(uri.query().unwrap_or_default())
}

pub fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all("cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value)
}

pub fn authorization(headers: &HeaderMap) -> Authorization {
    AUTHORIZATION_HEADERS
        .iter()
        .filter_map(|name| headers.get(*name)?.to_str().ok())
        .find_map(Authorization::parse)
        .unwrap_or_default()
}

pub fn token(headers: &HeaderMap, uri: &Uri) -> (Authorization, Option<String>) {
    let mut authorization = authorization(headers);
    let token = authorization
        .token
        .take()
        .or_else(|| {
            TOKEN_HEADERS
                .iter()
                .filter_map(|name| headers.get(*name)?.to_str().ok())
                .map(str::trim)
                .find(|value| !value.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            let mut parameters = query(uri);
            TOKEN_PARAMETERS
                .iter()
                .find_map(|name| parameters.remove(*name))
                .filter(|value| !value.is_empty())
        });
    (authorization, token)
}

pub fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for letter in text.chars() {
        match letter {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(letter),
        }
    }
    escaped
}

fn civil(days: i64) -> (i64, i64, i64) {
    let shifted = days + DAYS_FROM_YEAR_ZERO;
    let era = shifted.div_euclid(DAYS_PER_ERA);
    let day_of_era = shifted.rem_euclid(DAYS_PER_ERA);
    let year_of_era = (day_of_era - day_of_era / DAYS_PER_FOUR_YEARS
        + day_of_era / DAYS_PER_CENTURY
        - day_of_era / (DAYS_PER_ERA - 1))
        / DAYS_PER_YEAR;
    let day_of_year = day_of_era
        - (DAYS_PER_YEAR * year_of_era + year_of_era / YEARS_PER_LEAP
            - year_of_era / YEARS_PER_CENTURY);
    let month_index = (MONTHS_PER_CYCLE * day_of_year + MONTH_ROUNDING) / DAYS_PER_FIVE_MONTHS;
    let day =
        day_of_year - (DAYS_PER_FIVE_MONTHS * month_index + MONTH_ROUNDING) / MONTHS_PER_CYCLE + 1;
    let month = if month_index < MONTHS_FROM_MARCH_TO_DECEMBER {
        month_index + MARCH
    } else {
        month_index - MONTHS_FROM_JANUARY
    };
    let year = year_of_era + era * YEARS_PER_ERA + i64::from(month <= MONTHS_BEFORE_MARCH);
    (year, month, day)
}

pub fn iso8601(seconds: i64) -> String {
    let (year, month, day) = civil(seconds.div_euclid(SECONDS_PER_DAY));
    let time = seconds.rem_euclid(SECONDS_PER_DAY);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.0000000Z",
        time / SECONDS_PER_HOUR,
        time / SECONDS_PER_MINUTE % MINUTES_PER_HOUR,
        time % SECONDS_PER_MINUTE
    )
}

pub fn same_secret(left: &str, right: &str) -> bool {
    left.len() == right.len() && btls::memcmp::eq(left.as_bytes(), right.as_bytes())
}
