//! Dates in Tasks query filters (`due before today`, `done in last week`,
//! `scheduled 2024-W10`), resolved to inclusive day ranges as the Tasks
//! plugin documents them: a single date is a one-day range, weeks are ISO
//! weeks from Monday to Sunday, and relative dates count from today.
//!
//! The plugin reads free text with the chrono library (chrono-node 2.3.9,
//! the version Tasks pins). Vulcan accepts the documented forms, plus
//! chrono's weekday and month-name dates, reproduced from chrono's
//! `ENWeekdayParser`, `ENMonthNameLittleEndianParser`,
//! `ENMonthNameMiddleEndianParser`, and `ENMonthNameParser` with their exact
//! rules. Any other text is rejected with an error naming the supported
//! forms, rather than guessing a day chrono would not pick.

/// A parsed date or date range, relative to today until resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TasksDateExpr {
    /// Absolute days since 1970-01-01, inclusive.
    Range(i64, i64),
    /// Today shifted by an amount of a unit (`yesterday`, `in two weeks`).
    Relative { amount: i64, unit: Unit },
    /// The last, this, or next week, month, quarter, or year.
    Period { shift: i64, unit: Unit },
    /// A weekday (0 is Sunday) as chrono reads it: `monday`, `next friday`.
    Weekday {
        weekday: i64,
        modifier: WeekdayModifier,
    },
    /// A day of a named month (`14 October`, `May 25th 2023`), or a month
    /// alone, which chrono reads as its first day (`May` is May 1st). Without
    /// a year, chrono takes the year that puts the day closest to today.
    MonthDay {
        month: i64,
        day: i64,
        year: Option<i64>,
    },
}

/// The word before a weekday. chrono's weeks run Sunday to Saturday.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WeekdayModifier {
    /// No word: the closest such weekday, up to three days either way.
    Closest,
    /// `this`: that weekday in the current week, even if it has passed.
    This,
    /// `next`: that weekday in the following week.
    Next,
    /// `last` or `past`: that weekday in the previous week.
    Last,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unit {
    Day,
    Week,
    Month,
    Quarter,
    Year,
}

const SUPPORTED: &str = "use YYYY-MM-DD, two YYYY-MM-DD dates, YYYY-Www, YYYY-MM, YYYY-Qq, \
     YYYY, today, tomorrow, yesterday, `N days|weeks|months|years ago`, \
     `in N days|weeks|months|years`, `last|this|next week|month|quarter|year`, a weekday \
     (`friday`, `next monday`, `last friday`), or a month name (`May`, `May 2024`, `14 October`, \
     `May 25th, 2023`)";

impl TasksDateExpr {
    /// Parses a filter's date, or explains which forms are supported.
    pub(crate) fn parse(value: &str) -> Result<Self, String> {
        let lower = value.trim().to_ascii_lowercase();
        let words: Vec<&str> = lower.split_whitespace().collect();
        if let Some(date) = chrono_date(&lower) {
            return date.map_err(|reason| {
                format!(
                    "unsupported date `{}` in a tasks filter: {reason}",
                    value.trim()
                )
            });
        }
        let unsupported = || {
            format!(
                "unsupported date `{}` in a tasks filter: {SUPPORTED}",
                value.trim()
            )
        };
        match words.as_slice() {
            ["today"] => Ok(Self::Relative {
                amount: 0,
                unit: Unit::Day,
            }),
            ["tomorrow"] => Ok(Self::Relative {
                amount: 1,
                unit: Unit::Day,
            }),
            ["yesterday"] => Ok(Self::Relative {
                amount: -1,
                unit: Unit::Day,
            }),
            [shift @ ("last" | "this" | "next"), unit] => Ok(Self::Period {
                shift: match *shift {
                    "last" => -1,
                    "this" => 0,
                    _ => 1,
                },
                unit: period_unit(unit).ok_or_else(unsupported)?,
            }),
            ["in", amount, unit] => Ok(Self::Relative {
                amount: number(amount).ok_or_else(unsupported)?,
                unit: amount_unit(unit).ok_or_else(unsupported)?,
            }),
            [amount, unit, "ago"] => Ok(Self::Relative {
                amount: -number(amount).ok_or_else(unsupported)?,
                unit: amount_unit(unit).ok_or_else(unsupported)?,
            }),
            [single] => absolute(single).ok_or_else(unsupported),
            // Two dates are a range; as in Tasks, an invalid one is ignored.
            [first, second] => match (iso_day(first), iso_day(second)) {
                (Some(first), Some(second)) => {
                    Ok(Self::Range(first.min(second), first.max(second)))
                }
                (Some(day), None) | (None, Some(day)) => Ok(Self::Range(day, day)),
                (None, None) => Err(unsupported()),
            },
            _ => Err(unsupported()),
        }
    }

    /// The inclusive range of days this expression covers when today is
    /// `today` (days since 1970-01-01).
    pub(crate) fn resolve(self, today: i64) -> (i64, i64) {
        match self {
            Self::Range(start, end) => (start, end),
            Self::Relative { amount, unit } => {
                let day = shift_day(today, amount, unit);
                (day, day)
            }
            Self::Period { shift, unit } => period_containing(shift_day(today, shift, unit), unit),
            Self::Weekday { weekday, modifier } => {
                let day = resolve_weekday(today, weekday, modifier);
                (day, day)
            }
            Self::MonthDay { month, day, year } => {
                let year = year.unwrap_or_else(|| closest_year(today, month, day));
                let day = days_from_civil(year, month, day);
                (day, day)
            }
        }
    }
}

/// A weekday or month-name date, if `lower` is one: `None` when the text is
/// not shaped like one, an error when it is but names no real day.
fn chrono_date(lower: &str) -> Option<Result<TasksDateExpr, String>> {
    // chrono allows commas between the parts (`May 25, 2023`); they change
    // nothing.
    let spaced = lower.replace(',', " ");
    let words: Vec<&str> = spaced.split_whitespace().collect();
    if let Some(expr) = weekday_date(&words) {
        return Some(Ok(expr));
    }
    let (month, day, year) = match words.as_slice() {
        // `ENMonthNameParser`: a month alone or with a year is its 1st. A
        // match of three characters or fewer must be a full name, so `may`
        // works but `jun` and `sep` do not.
        [name] => {
            let month = month_number(name)?;
            if name.len() <= 3 && !FULL_MONTHS.contains(name) {
                return None;
            }
            (month, "1", None)
        }
        [name, year] if year.len() == 4 => (month_number(name)?, "1", Some(*year)),
        // `ENMonthNameMiddleEndianParser`: `May 25th`, `May 25, 2023`.
        [name, day] if month_number(name).is_some() => (month_number(name)?, *day, None),
        [name, day, year] if month_number(name).is_some() => {
            (month_number(name)?, *day, Some(*year))
        }
        // `ENMonthNameLittleEndianParser`: `14 October`, `1st of May 2024`.
        [day, name] | [day, "of", name] => (month_number(name)?, *day, None),
        [day, name, year] | [day, "of", name, year] => (month_number(name)?, *day, Some(*year)),
        _ => return None,
    };
    let day = ordinal(day)?;
    let year = match year {
        Some(year) => Some(four_digit_year(year)?),
        None => None,
    };
    if !(1..=31).contains(&day) {
        return None;
    }
    // chrono drops a date that does not exist, so Tasks reports an error.
    let valid = match year {
        Some(year) => day <= days_in_month(year, month),
        None => day <= days_in_month(2001, month),
    };
    if !valid {
        let name = usize::try_from(month - 1)
            .ok()
            .and_then(|index| FULL_MONTHS.get(index))
            .unwrap_or(&"that month");
        return Some(Err(format!("{name} has no day {day}")));
    }
    if year.is_none() && month == 2 && day == 29 {
        // Whether chrono finds a leap year depends on today; give the year.
        return Some(Err(
            "February 29th needs a year (`February 29th 2028`)".to_string()
        ));
    }
    Some(Ok(TasksDateExpr::MonthDay { month, day, year }))
}

/// `ENWeekdayParser`: `friday`, `this|last|past|next friday`. chrono's
/// `friday next week` form is not accepted: Tasks reads it as the range
/// `next week`, which is what it would match.
fn weekday_date(words: &[&str]) -> Option<TasksDateExpr> {
    let (modifier, name) = match words {
        [name] => (WeekdayModifier::Closest, *name),
        ["this", name] => (WeekdayModifier::This, *name),
        ["next", name] => (WeekdayModifier::Next, *name),
        ["last" | "past", name] => (WeekdayModifier::Last, *name),
        _ => return None,
    };
    let weekday = match name.trim_end_matches('.') {
        "sunday" | "sun" => 0,
        "monday" | "mon" => 1,
        "tuesday" | "tue" => 2,
        "wednesday" | "wed" => 3,
        "thursday" | "thurs" | "thur" | "thu" => 4,
        "friday" | "fri" => 5,
        "saturday" | "sat" => 6,
        _ => return None,
    };
    // chrono's dictionary has `mon.` but not `monday.`.
    if name.ends_with('.') && name.len() > 6 {
        return None;
    }
    Some(TasksDateExpr::Weekday { weekday, modifier })
}

const FULL_MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

/// chrono's `MONTH_DICTIONARY`: full names, and three-letter abbreviations
/// (plus `sept`) with or without a period.
fn month_number(word: &str) -> Option<i64> {
    if let Some(index) = FULL_MONTHS.iter().position(|name| *name == word) {
        return i64::try_from(index + 1).ok();
    }
    let short = word.strip_suffix('.').unwrap_or(word);
    let month = match short {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" | "sept" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    };
    Some(month)
}

/// chrono's `ORDINAL_NUMBER_PATTERN`: one or two digits with an optional
/// `st`, `nd`, `rd`, or `th` (any of them, as in chrono), or an ordinal word
/// (`first`, `twenty-first`).
fn ordinal(word: &str) -> Option<i64> {
    const WORDS: [&str; 20] = [
        "first",
        "second",
        "third",
        "fourth",
        "fifth",
        "sixth",
        "seventh",
        "eighth",
        "ninth",
        "tenth",
        "eleventh",
        "twelfth",
        "thirteenth",
        "fourteenth",
        "fifteenth",
        "sixteenth",
        "seventeenth",
        "eighteenth",
        "nineteenth",
        "twentieth",
    ];
    if let Some(index) = WORDS.iter().position(|known| *known == word) {
        return i64::try_from(index + 1).ok();
    }
    if word == "thirtieth" {
        return Some(30);
    }
    if let Some(unit) = word.strip_prefix("twenty-") {
        let unit = WORDS[..9].iter().position(|known| *known == unit)?;
        return i64::try_from(21 + unit).ok();
    }
    if word == "thirty-first" {
        return Some(31);
    }
    let digits = ["st", "nd", "rd", "th"]
        .iter()
        .find_map(|suffix| word.strip_suffix(suffix))
        .unwrap_or(word);
    (matches!(digits.len(), 1 | 2) && digits.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| digits.parse().ok())
        .flatten()
}

/// A year as chrono's `YEAR_PATTERN` writes it with four digits
/// (1000-2999). Its two-digit and era forms (`99`, `2023 AD`) are not
/// accepted.
fn four_digit_year(word: &str) -> Option<i64> {
    (word.len() == 4 && matches!(word.as_bytes()[0], b'1' | b'2'))
        .then(|| digits(word, 4))
        .flatten()
}

/// chrono's `toDayJSWeekday`. dayjs's `day(n)` sets the weekday within the
/// Sunday-to-Saturday week, so `next monday` on a Sunday is eight days on.
fn resolve_weekday(today: i64, weekday: i64, modifier: WeekdayModifier) -> i64 {
    // 1970-01-01 was a Thursday (4).
    let current = (today + 4).rem_euclid(7);
    let sunday = today - current;
    match modifier {
        WeekdayModifier::This => sunday + weekday,
        WeekdayModifier::Next => sunday + weekday + 7,
        WeekdayModifier::Last => sunday + weekday - 7,
        // `toDayJSClosestWeekday`: ties stay in the current week.
        WeekdayModifier::Closest => {
            if (weekday - 7 - current).abs() < (weekday - current).abs() {
                sunday + weekday - 7
            } else if (weekday + 7 - current).abs() < (weekday - current).abs() {
                sunday + weekday + 7
            } else {
                sunday + weekday
            }
        }
    }
}

/// chrono's `findYearClosestToRef`: the day in today's year, unless the
/// same day a year later, or failing that a year earlier, is strictly
/// closer to today. February 29th never reaches here without a year.
fn closest_year(today: i64, month: i64, day: i64) -> i64 {
    let year = civil_from_days(today).0;
    let this = days_from_civil(year, month, day);
    let next = days_from_civil(year + 1, month, day);
    let last = days_from_civil(year - 1, month, day);
    if (next - today).abs() < (this - today).abs() {
        year + 1
    } else if (last - today).abs() < (this - today).abs() {
        year - 1
    } else {
        year
    }
}

fn period_unit(word: &str) -> Option<Unit> {
    match word {
        "week" => Some(Unit::Week),
        "month" => Some(Unit::Month),
        "quarter" => Some(Unit::Quarter),
        "year" => Some(Unit::Year),
        _ => None,
    }
}

fn amount_unit(word: &str) -> Option<Unit> {
    match word.strip_suffix('s').unwrap_or(word) {
        "day" => Some(Unit::Day),
        "week" => Some(Unit::Week),
        "month" => Some(Unit::Month),
        "year" => Some(Unit::Year),
        _ => None,
    }
}

fn number(word: &str) -> Option<i64> {
    const WORDS: [&str; 12] = [
        "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven",
        "twelve",
    ];
    if matches!(word, "a" | "an") {
        return Some(1);
    }
    if let Some(index) = WORDS.iter().position(|known| *known == word) {
        return i64::try_from(index + 1).ok();
    }
    word.parse::<u32>().ok().map(i64::from)
}

/// A single absolute date or numbered range: `2024-03-10`, `2024-W10`,
/// `2024-03`, `2024-Q1`, or `2024`.
fn absolute(word: &str) -> Option<TasksDateExpr> {
    if let Some(day) = iso_day(word) {
        return Some(TasksDateExpr::Range(day, day));
    }
    let bytes = word.as_bytes();
    let year = word.get(..4).filter(|_| bytes.len() >= 4)?;
    if !year.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let year: i64 = year.parse().ok()?;
    let rest = &word[4..];
    if rest.is_empty() {
        return Some(TasksDateExpr::Range(
            days_from_civil(year, 1, 1),
            days_from_civil(year, 12, 31),
        ));
    }
    let rest = rest.strip_prefix('-')?;
    if let Some(week) = rest.strip_prefix('w') {
        let week: i64 = digits(week, 2)?;
        let weeks_in_year = if iso_week_monday(year + 1, 1) - iso_week_monday(year, 1) == 53 * 7 {
            53
        } else {
            52
        };
        if !(1..=weeks_in_year).contains(&week) {
            return None;
        }
        let monday = iso_week_monday(year, week);
        return Some(TasksDateExpr::Range(monday, monday + 6));
    }
    if let Some(quarter) = rest.strip_prefix('q') {
        let quarter: i64 = digits(quarter, 1)?;
        if !(1..=4).contains(&quarter) {
            return None;
        }
        let first = days_from_civil(year, (quarter - 1) * 3 + 1, 1);
        return Some(TasksDateExpr::Range(
            first,
            period_containing(first, Unit::Quarter).1,
        ));
    }
    let month: i64 = digits(rest, 2)?;
    if !(1..=12).contains(&month) {
        return None;
    }
    let first = days_from_civil(year, month, 1);
    Some(TasksDateExpr::Range(
        first,
        period_containing(first, Unit::Month).1,
    ))
}

fn digits(text: &str, length: usize) -> Option<i64> {
    (text.len() == length && text.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

/// `YYYY-MM-DD` as days since 1970-01-01, if it names a real day.
pub(crate) fn iso_day(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year = digits(&text[..4], 4)?;
    let month = digits(&text[5..7], 2)?;
    let day = digits(&text[8..10], 2)?;
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return None;
    }
    Some(days_from_civil(year, month, day))
}

fn shift_day(day: i64, amount: i64, unit: Unit) -> i64 {
    match unit {
        Unit::Day => day + amount,
        Unit::Week => day + amount * 7,
        Unit::Month => add_months(day, amount),
        Unit::Quarter => add_months(day, amount * 3),
        Unit::Year => add_months(day, amount * 12),
    }
}

/// `day` moved by whole months, keeping the day of the month where the
/// target month has it and its last day otherwise (Jan 31 + 1 month is the
/// last of February).
fn add_months(day: i64, months: i64) -> i64 {
    let (year, month, day_of_month) = civil_from_days(day);
    let index = year * 12 + (month - 1) + months;
    let (year, month) = (index.div_euclid(12), index.rem_euclid(12) + 1);
    days_from_civil(year, month, day_of_month.min(days_in_month(year, month)))
}

/// The week (Monday to Sunday), month, quarter, or year containing `day`.
fn period_containing(day: i64, unit: Unit) -> (i64, i64) {
    let (year, month, _) = civil_from_days(day);
    match unit {
        Unit::Day => (day, day),
        Unit::Week => {
            // 1970-01-01 was a Thursday, so Monday is 3 days before it.
            let monday = day - (day + 3).rem_euclid(7);
            (monday, monday + 6)
        }
        Unit::Month => (
            days_from_civil(year, month, 1),
            days_from_civil(year, month, days_in_month(year, month)),
        ),
        Unit::Quarter => {
            let first = (month - 1) / 3 * 3 + 1;
            (
                days_from_civil(year, first, 1),
                days_from_civil(year, first + 2, days_in_month(year, first + 2)),
            )
        }
        Unit::Year => (days_from_civil(year, 1, 1), days_from_civil(year, 12, 31)),
    }
}

/// The Monday of ISO week `week` of `year`: week 1 holds January 4th.
fn iso_week_monday(year: i64, week: i64) -> i64 {
    let fourth = days_from_civil(year, 1, 4);
    period_containing(fourth, Unit::Week).0 + (week - 1) * 7
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a civil date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(text: &str) -> i64 {
        iso_day(text).expect("valid day")
    }

    fn resolve(value: &str, today: &str) -> (String, String) {
        let (start, end) = TasksDateExpr::parse(value)
            .unwrap_or_else(|error| panic!("{value}: {error}"))
            .resolve(day(today));
        let text = |days: i64| {
            let (year, month, day) = civil_from_days(days);
            format!("{year:04}-{month:02}-{day:02}")
        };
        (text(start), text(end))
    }

    fn range(start: &str, end: &str) -> (String, String) {
        (start.to_string(), end.to_string())
    }

    #[test]
    fn relative_dates_count_from_today() {
        // 2024-03-13 is a Wednesday.
        let today = "2024-03-13";
        assert_eq!(resolve("today", today), range("2024-03-13", "2024-03-13"));
        assert_eq!(
            resolve("Tomorrow", today),
            range("2024-03-14", "2024-03-14")
        );
        assert_eq!(
            resolve("yesterday", today),
            range("2024-03-12", "2024-03-12")
        );
        assert_eq!(
            resolve("14 days ago", today),
            range("2024-02-28", "2024-02-28")
        );
        assert_eq!(
            resolve("in two weeks", today),
            range("2024-03-27", "2024-03-27")
        );
        assert_eq!(
            resolve("in a month", "2024-01-31"),
            range("2024-02-29", "2024-02-29")
        );
        assert_eq!(
            resolve("1 year ago", "2024-02-29"),
            range("2023-02-28", "2023-02-28")
        );
    }

    #[test]
    fn periods_are_iso_weeks_months_quarters_and_years() {
        let today = "2024-03-13";
        assert_eq!(
            resolve("this week", today),
            range("2024-03-11", "2024-03-17")
        );
        assert_eq!(
            resolve("last week", today),
            range("2024-03-04", "2024-03-10")
        );
        assert_eq!(
            resolve("next week", "2024-03-17"),
            range("2024-03-18", "2024-03-24")
        );
        assert_eq!(
            resolve("this month", today),
            range("2024-03-01", "2024-03-31")
        );
        assert_eq!(
            resolve("last month", today),
            range("2024-02-01", "2024-02-29")
        );
        assert_eq!(
            resolve("next quarter", today),
            range("2024-04-01", "2024-06-30")
        );
        assert_eq!(
            resolve("last year", today),
            range("2023-01-01", "2023-12-31")
        );
    }

    #[test]
    fn absolute_dates_and_numbered_ranges() {
        let today = "2000-01-01";
        assert_eq!(
            resolve("2024-03-10", today),
            range("2024-03-10", "2024-03-10")
        );
        assert_eq!(
            resolve("2024-03-20 2024-03-10", today),
            range("2024-03-10", "2024-03-20")
        );
        // An invalid date in a range is ignored, as in Tasks.
        assert_eq!(
            resolve("2024-02-30 2024-03-10", today),
            range("2024-03-10", "2024-03-10")
        );
        assert_eq!(
            resolve("2022-W14", today),
            range("2022-04-04", "2022-04-10")
        );
        assert_eq!(
            resolve("2021-W01", today),
            range("2021-01-04", "2021-01-10")
        );
        assert_eq!(
            resolve("2020-W53", today),
            range("2020-12-28", "2021-01-03")
        );
        assert_eq!(resolve("2023-10", today), range("2023-10-01", "2023-10-31"));
        assert_eq!(resolve("2021-Q4", today), range("2021-10-01", "2021-12-31"));
        assert_eq!(resolve("2023", today), range("2023-01-01", "2023-12-31"));
    }

    #[test]
    fn unsupported_dates_name_the_supported_forms() {
        for value in [
            "monday next week",
            "next monday next friday",
            "jun",
            "sep",
            "May 99",
            "25 May 2023 AD",
            "twenty first of May",
            "2024-02-30",
            "2021-W53",
            "2024-13",
            "soon",
        ] {
            let error = TasksDateExpr::parse(value).expect_err(value);
            assert!(error.contains("unsupported date"), "{value}: {error}");
            assert!(error.contains("YYYY-Www"), "{value}: {error}");
        }
    }

    #[test]
    fn weekdays_follow_chronos_sunday_weeks() {
        // 2024-03-13 is a Wednesday; its chrono week runs from Sunday the
        // 10th to Saturday the 16th.
        let wednesday = "2024-03-13";
        let on = |value: &str, today: &str| resolve(value, today).0;
        assert_eq!(on("monday", wednesday), "2024-03-11");
        assert_eq!(on("Friday", wednesday), "2024-03-15");
        assert_eq!(on("sunday", wednesday), "2024-03-10");
        assert_eq!(on("sat", wednesday), "2024-03-16");
        assert_eq!(on("next monday", wednesday), "2024-03-18");
        assert_eq!(on("last friday", wednesday), "2024-03-08");
        assert_eq!(on("past fri.", wednesday), "2024-03-08");
        assert_eq!(on("this sunday", wednesday), "2024-03-10");
        assert_eq!(on("next sunday", wednesday), "2024-03-17");
        // The closest Friday to a Monday is the one three days before.
        assert_eq!(on("friday", "2024-03-11"), "2024-03-08");
        // On a Sunday, `next monday` is in the following Sunday week.
        assert_eq!(on("next monday", "2024-03-10"), "2024-03-18");
        assert_eq!(on("monday", "2024-03-10"), "2024-03-11");
    }

    #[test]
    fn month_names_take_the_year_closest_to_today() {
        let today = "2024-03-13";
        let on = |value: &str| {
            let (start, end) = resolve(value, today);
            assert_eq!(start, end, "{value} is one day");
            start
        };
        // October 2023 is 151 days back, October 2024 215 ahead.
        assert_eq!(on("14 October"), "2023-10-14");
        assert_eq!(on("May"), "2024-05-01");
        assert_eq!(on("sept"), "2024-09-01");
        assert_eq!(on("May 2023"), "2023-05-01");
        assert_eq!(on("25th May 2023"), "2023-05-25");
        assert_eq!(on("May 25th, 2023"), "2023-05-25");
        assert_eq!(on("1st of May"), "2024-05-01");
        assert_eq!(on("twenty-first of june"), "2024-06-21");
        assert_eq!(on("jun 5"), "2024-06-05");
        assert_eq!(on("Feb 29 2024"), "2024-02-29");
        assert_eq!(on("december 31"), "2023-12-31");
    }

    #[test]
    fn impossible_month_days_are_errors() {
        for value in ["31 April", "Feb 29", "Feb 29 2023", "32 May", "0 May"] {
            assert!(TasksDateExpr::parse(value).is_err(), "{value}");
        }
    }
}
