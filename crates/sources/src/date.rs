const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const SECONDS_PER_MINUTE: i64 = 60;
const SECONDS_PER_HOUR: i64 = 3600;
const SECONDS_PER_DAY: i64 = 86_400;
const DAYS_PER_ERA: i64 = 146_097;
const YEARS_PER_ERA: i64 = 400;
const DAYS_BEFORE_EPOCH: i64 = 719_468;
const TWENTY_FIRST_CENTURY: i64 = 2000;
const TWENTIETH_CENTURY: i64 = 1900;
const ZONE_DIGITS: usize = 4;
const HOURS_DIVISOR: i64 = 100;
const MAX_DAY: u32 = 31;
const TWO_DIGIT_YEAR_LIMIT: i64 = 100;
const TWO_DIGIT_YEAR_PIVOT: i64 = 50;
const MONTHS_PER_YEAR: i64 = 12;
const MONTHS_FROM_MARCH: i64 = 9;
const LAST_MONTH_BEFORE_MARCH: i64 = 2;
const DAYS_PER_YEAR: i64 = 365;
const DAYS_IN_FIVE_MONTHS_FROM_MARCH: i64 = 153;
const MONTH_GROUP: i64 = 5;
const MONTH_ROUNDING: i64 = 2;
const LEAP_EVERY: i64 = 4;
const CENTURY: i64 = 100;
const MONTH_LETTERS: usize = 3;
const YEARS: std::ops::RangeInclusive<i64> = 1900..=9999;
const HOURS: std::ops::RangeInclusive<i64> = 0..=23;
const MINUTES: std::ops::RangeInclusive<i64> = 0..=59;
const SECONDS: std::ops::RangeInclusive<i64> = 0..=60;

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= LAST_MONTH_BEFORE_MARCH {
        year - 1
    } else {
        year
    };
    let era = year.div_euclid(YEARS_PER_ERA);
    let year_of_era = year - era * YEARS_PER_ERA;
    let shifted_month = (month + MONTHS_FROM_MARCH) % MONTHS_PER_YEAR;
    let day_of_year =
        (DAYS_IN_FIVE_MONTHS_FROM_MARCH * shifted_month + MONTH_ROUNDING) / MONTH_GROUP + day - 1;
    let day_of_era = year_of_era * DAYS_PER_YEAR + year_of_era / LEAP_EVERY - year_of_era / CENTURY
        + day_of_year;
    era * DAYS_PER_ERA + day_of_era - DAYS_BEFORE_EPOCH
}

fn zone(text: &str) -> Option<i64> {
    match text.to_ascii_uppercase().as_str() {
        "GMT" | "UT" | "UTC" | "Z" => return Some(0),
        _ => {}
    }
    let (sign, digits) = match text.as_bytes().first()? {
        b'+' => (1, &text[1..]),
        b'-' => (-1, &text[1..]),
        _ => return None,
    };
    if digits.len() != ZONE_DIGITS || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value: i64 = digits.parse().ok()?;
    Some(
        sign * ((value / HOURS_DIVISOR) * SECONDS_PER_HOUR
            + (value % HOURS_DIVISOR) * SECONDS_PER_MINUTE),
    )
}

pub fn rfc2822(text: &str) -> Option<i64> {
    let mut parts: Vec<&str> = text.split_ascii_whitespace().collect();
    if parts.first().is_some_and(|first| first.ends_with(',')) {
        parts.remove(0);
    }
    let [day, month, year, time, rest @ ..] = parts.as_slice() else {
        return None;
    };
    let day: u32 = day.parse().ok().filter(|day| (1..=MAX_DAY).contains(day))?;
    let month = MONTHS.iter().position(|name| {
        month
            .get(..MONTH_LETTERS)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(name))
    })?;
    let mut year: i64 = year.parse().ok()?;
    if year < TWO_DIGIT_YEAR_LIMIT {
        year += if year < TWO_DIGIT_YEAR_PIVOT {
            TWENTY_FIRST_CENTURY
        } else {
            TWENTIETH_CENTURY
        };
    }
    if !YEARS.contains(&year) {
        return None;
    }
    let mut clock = time.split(':');
    let hours: i64 = clock
        .next()?
        .parse()
        .ok()
        .filter(|hours| HOURS.contains(hours))?;
    let minutes: i64 = clock
        .next()?
        .parse()
        .ok()
        .filter(|minutes| MINUTES.contains(minutes))?;
    let seconds: i64 = clock
        .next()
        .map_or(Some(0), |seconds| seconds.parse().ok())
        .filter(|seconds| SECONDS.contains(seconds))?;
    let offset = rest.first().map_or(Some(0), |text| zone(text))?;
    let month = i64::try_from(month).ok()? + 1;
    let days = days_from_civil(year, month, i64::from(day));
    Some(
        days * SECONDS_PER_DAY + hours * SECONDS_PER_HOUR + minutes * SECONDS_PER_MINUTE + seconds
            - offset,
    )
}
