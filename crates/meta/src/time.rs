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

pub fn date(seconds: i64) -> String {
    let (year, month, day) = civil(seconds.div_euclid(SECONDS_PER_DAY));
    format!("{year:04}-{month:02}-{day:02}")
}

pub fn days_before(seconds: i64, days: i64) -> String {
    date(seconds.saturating_sub(days.saturating_mul(SECONDS_PER_DAY)))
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
