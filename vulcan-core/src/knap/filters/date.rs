//! Date filters: `date`, `date_modify`, and `duration`, specified against
//! what upstream runs: dayjs 1.11 (with its `customParseFormat`,
//! `advancedFormat`, `isoWeek`, `weekOfYear`, and `duration` plugins) on
//! JavaScript's `Date` in V8 (`docs/design/knap.md` §4.14).
//!
//! A JavaScript date is a millisecond count; the render's time zone (the
//! system zone unless the engine names one) supplies local time through
//! jiff, resolving times that fall in a DST gap forward and ambiguous times
//! to the earlier instant, as V8 does. Strings dayjs does not parse itself
//! go to a port of V8's date parser: the ISO 8601 form of the
//! specification, then V8's legacy rules for forms such as
//! `Dec 1, 2024 10:30 PM` or `Sun, 01 Dec 2024 10:00:00 GMT`.

// Dates are JavaScript numbers: the arithmetic moves between doubles and
// integer fields whose ranges the code bounds (years within ±400,000, times
// within ±8.64e15 ms), as JavaScript's `Date` does.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

use std::sync::LazyLock;

use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use jiff::Timestamp;

use super::params::{clean_scalar_param, js_trim, parse_int, unquoted_params};
use super::regex::JsRegex;
use super::text::{compiled, replace_with};
use super::{
    filter, text_result, validated, FilterContext, FilterFailure, FilterInput, FilterRegistry,
};
use crate::knap::value::{format_number, Value};
use crate::knap::WarningCode;

pub(super) fn register(registry: &mut FilterRegistry) {
    registry.insert("date", filter(date));
    registry.insert("date_modify", validated(date_modify, validate_date_modify));
    registry.insert("duration", filter(duration));
}

type Result<T> = std::result::Result<T, FilterFailure>;

/// The time zone and current time a render's date filters use.
#[derive(Clone, Debug)]
pub struct Clock {
    pub time_zone: TimeZone,
    pub now: Timestamp,
}

const MS_PER_DAY: f64 = 86_400_000.0;
const MAX_TIME: f64 = 8.64e15;

/// A JavaScript time value: milliseconds since the epoch, `None` for an
/// invalid date.
type Time = Option<f64>;

/// Days from 1970-01-01 to a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// `MakeDay(year, month, date)` and `MakeTime`, combined by `MakeDate`:
/// components overflow into the next unit. The result is a time value in
/// whatever frame the components are (local or UTC).
#[allow(clippy::many_single_char_names, clippy::cast_possible_truncation)]
fn make_date(
    year: f64,
    month: f64,
    day: f64,
    hour: f64,
    minute: f64,
    second: f64,
    ms: f64,
) -> Time {
    let parts = [year, month, day, hour, minute, second, ms];
    if parts.iter().any(|part| !part.is_finite()) {
        return None;
    }
    let [year, month, day, hour, minute, second, ms] = parts.map(f64::trunc);
    let whole_year = year + (month / 12.0).floor();
    if whole_year.abs() > 400_000.0 {
        return None;
    }
    let month_index = month.rem_euclid(12.0);
    let days = days_from_civil(whole_year as i64, month_index as i64 + 1, 1) as f64 + day - 1.0;
    let time = hour * 3_600_000.0 + minute * 60_000.0 + second * 1000.0 + ms;
    let value = days * MS_PER_DAY + time;
    value.is_finite().then_some(value)
}

/// `TimeClip`.
fn time_clip(time: Time) -> Time {
    time.filter(|time| time.abs() <= MAX_TIME)
        .map(|time| time.trunc() + 0.0)
}

/// `UTC(t)`: a local time value to the instant, through the time zone.
#[allow(clippy::cast_possible_truncation)]
fn from_local(local: Time, zone: &TimeZone) -> Time {
    let local = local?;
    let days = (local / MS_PER_DAY).floor();
    let in_day = (local - days * MS_PER_DAY) as i64;
    let (year, month, day) = civil_from_days(days as i64);
    let civil = DateTime::new(
        i16::try_from(year).ok()?,
        i8::try_from(month).ok()?,
        i8::try_from(day).ok()?,
        i8::try_from(in_day / 3_600_000).ok()?,
        i8::try_from(in_day / 60_000 % 60).ok()?,
        i8::try_from(in_day / 1000 % 60).ok()?,
        i32::try_from(in_day % 1000 * 1_000_000).ok()?,
    )
    .ok()?;
    let instant = zone.to_ambiguous_timestamp(civil).compatible().ok()?;
    time_clip(Some(instant.as_millisecond() as f64))
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// A date's local fields, as `getFullYear()` through `getMilliseconds()`
/// and `getTimezoneOffset()` read them.
#[derive(Clone, Copy, Debug)]
struct Local {
    year: i64,
    /// 0-based, as `getMonth()`.
    month: i64,
    day: i64,
    /// 0 is Sunday, as `getDay()`.
    weekday: i64,
    hour: i64,
    minute: i64,
    second: i64,
    millisecond: i64,
    /// Seconds east of UTC.
    offset_seconds: i64,
}

#[allow(clippy::cast_possible_truncation)]
fn local(time: f64, zone: &TimeZone) -> Option<Local> {
    let instant = Timestamp::from_millisecond(time as i64).ok()?;
    let zoned = instant.to_zoned(zone.clone());
    Some(Local {
        year: i64::from(zoned.year()),
        month: i64::from(zoned.month()) - 1,
        day: i64::from(zoned.day()),
        weekday: i64::from(zoned.weekday().to_sunday_zero_offset()),
        hour: i64::from(zoned.hour()),
        minute: i64::from(zoned.minute()),
        second: i64::from(zoned.second()),
        millisecond: i64::from(zoned.millisecond()),
        offset_seconds: i64::from(zoned.offset().seconds()),
    })
}

impl Local {
    /// The local time value of these fields.
    #[allow(clippy::cast_precision_loss)]
    fn with(self, year: i64, month: i64, day: i64) -> [f64; 7] {
        [
            year as f64,
            month as f64,
            day as f64,
            self.hour as f64,
            self.minute as f64,
            self.second as f64,
            self.millisecond as f64,
        ]
    }
}

fn from_local_parts(parts: [f64; 7], zone: &TimeZone) -> Time {
    let [year, month, day, hour, minute, second, ms] = parts;
    from_local(make_date(year, month, day, hour, minute, second, ms), zone)
}

/// The `Date` constructor's treatment of a year from 0 to 99 as 1900–1999.
fn constructor_year(year: f64) -> f64 {
    let whole = year.trunc();
    if (0.0..=99.0).contains(&whole) {
        1900.0 + whole
    } else {
        year
    }
}

// V8's date parser (`src/date/dateparser*.{h,cc}`), used for strings that
// dayjs hands to `new Date(string)`.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Keyword {
    Month(i64),
    AmPm(i64),
    /// A zone abbreviation with its offset in hours.
    Zone(i64),
    TimeSeparator,
    /// Any other word.
    Invalid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token {
    Number { value: i64, length: usize },
    Symbol(char),
    Keyword { keyword: Keyword, length: usize },
    WhiteSpace,
    Unknown,
    End,
}

impl Token {
    fn is_fixed_number(self, length: usize) -> bool {
        matches!(self, Token::Number { length: found, .. } if found == length)
    }

    fn is_sign(self) -> bool {
        matches!(self, Token::Symbol('+' | '-'))
    }

    fn is_keyword_z(self) -> bool {
        matches!(
            self,
            Token::Keyword {
                keyword: Keyword::Zone(0),
                length: 1
            }
        )
    }

    fn number(self) -> i64 {
        match self {
            Token::Number { value, .. } => value,
            _ => 0,
        }
    }
}

struct Scanner {
    chars: Vec<char>,
    position: usize,
    next: Token,
}

fn is_js_space(char: char) -> bool {
    crate::knap::value::is_js_whitespace(char)
}

impl Scanner {
    fn new(text: &str) -> Self {
        let mut scanner = Self {
            chars: text.chars().collect(),
            position: 0,
            next: Token::End,
        };
        scanner.next = scanner.scan();
        scanner
    }

    fn peek(&self) -> Token {
        self.next
    }

    fn next(&mut self) -> Token {
        let token = self.next;
        self.next = self.scan();
        token
    }

    fn skip_symbol(&mut self, symbol: char) -> bool {
        if self.next == Token::Symbol(symbol) {
            self.next();
            true
        } else {
            false
        }
    }

    fn current(&self) -> Option<char> {
        self.chars.get(self.position).copied()
    }

    fn scan(&mut self) -> Token {
        let Some(char) = self.current() else {
            return Token::End;
        };
        if char.is_ascii_digit() {
            let start = self.position;
            let mut value = 0i64;
            while let Some(digit) = self.current().and_then(|char| char.to_digit(10)) {
                if self.position - start < 9 {
                    value = value * 10 + i64::from(digit);
                }
                self.position += 1;
            }
            return Token::Number {
                value,
                length: self.position - start,
            };
        }
        if matches!(char, ':' | '-' | '+' | '.' | ')') {
            self.position += 1;
            return Token::Symbol(char);
        }
        if char >= 'A' && !is_js_space(char) {
            let mut prefix = String::new();
            let mut length = 0;
            while let Some(char) = self
                .current()
                .filter(|char| *char >= 'A' && !is_js_space(*char))
            {
                if length < 3 {
                    prefix.push(char.to_ascii_lowercase());
                }
                length += 1;
                self.position += 1;
            }
            return Token::Keyword {
                keyword: keyword(&prefix, length),
                length,
            };
        }
        if is_js_space(char) {
            while self.current().is_some_and(is_js_space) {
                self.position += 1;
            }
            return Token::WhiteSpace;
        }
        if char == '(' {
            let mut balance = 0;
            loop {
                match self.current() {
                    Some(')') => balance -= 1,
                    Some('(') => balance += 1,
                    None => break,
                    _ => {}
                }
                self.position += 1;
                if balance <= 0 || self.current().is_none() {
                    break;
                }
            }
            return Token::Unknown;
        }
        self.position += 1;
        Token::Unknown
    }
}

/// V8's `KeywordTable::Lookup`: words longer than three letters match only
/// month names, by their first three letters.
fn keyword(prefix: &str, length: usize) -> Keyword {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    if let Some(index) = MONTHS.iter().position(|month| *month == prefix) {
        if length >= 3 {
            return Keyword::Month(index as i64 + 1);
        }
    }
    if length > 3 {
        return Keyword::Invalid;
    }
    match prefix {
        "am" => Keyword::AmPm(0),
        "pm" => Keyword::AmPm(12),
        "ut" | "utc" | "z" | "gmt" => Keyword::Zone(0),
        "edt" => Keyword::Zone(-4),
        "cdt" | "est" => Keyword::Zone(-5),
        "cst" | "mdt" => Keyword::Zone(-6),
        "mst" | "pdt" => Keyword::Zone(-7),
        "pst" => Keyword::Zone(-8),
        "t" => Keyword::TimeSeparator,
        _ => Keyword::Invalid,
    }
}

#[derive(Default)]
struct Day {
    parts: Vec<i64>,
    named_month: Option<i64>,
    iso: bool,
}

impl Day {
    fn add(&mut self, value: i64) -> bool {
        if self.parts.len() < 3 {
            self.parts.push(value);
            true
        } else {
            false
        }
    }

    /// Year, 0-based month, and day.
    fn write(&self) -> Option<(i64, i64, i64)> {
        if self.parts.is_empty() {
            return None;
        }
        let mut parts = self.parts.clone();
        parts.resize(3, 1);
        let is_day = |value: i64| (1..=31).contains(&value);
        let (mut year, month, day) = match self.named_month {
            None if self.iso || !is_day(parts[0]) => (parts[0], parts[1], parts[2]),
            None => (parts[2], parts[0], parts[1]),
            Some(month) if !is_day(parts[0]) => (parts[0], month, parts[1]),
            Some(month) => (parts[1], month, parts[0]),
        };
        if !self.iso {
            if (0..=49).contains(&year) {
                year += 2000;
            } else if (50..=99).contains(&year) {
                year += 1900;
            }
        }
        ((1..=12).contains(&month) && is_day(day)).then_some((year, month - 1, day))
    }
}

#[derive(Default)]
struct Clock4 {
    parts: Vec<i64>,
    hour_offset: Option<i64>,
}

impl Clock4 {
    fn add(&mut self, value: i64) -> bool {
        if self.parts.len() < 4 {
            self.parts.push(value);
            true
        } else {
            false
        }
    }

    fn add_final(&mut self, value: i64) -> bool {
        if !self.add(value) {
            return false;
        }
        self.parts.resize(4, 0);
        true
    }

    fn is_expecting(&self, value: i64) -> bool {
        match self.parts.len() {
            1 | 2 => (0..=59).contains(&value),
            3 => (0..=999).contains(&value),
            _ => false,
        }
    }

    fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    fn write(&self) -> Option<[i64; 4]> {
        let mut parts = self.parts.clone();
        parts.resize(4, 0);
        let [mut hour, minute, second, ms] = [parts[0], parts[1], parts[2], parts[3]];
        if let Some(offset) = self.hour_offset {
            if !(0..=12).contains(&hour) {
                return None;
            }
            hour = hour % 12 + offset;
        }
        let valid = (0..=23).contains(&hour)
            && (0..=59).contains(&minute)
            && (0..=59).contains(&second)
            && (0..=999).contains(&ms);
        if !valid && (hour != 24 || minute != 0 || second != 0 || ms != 0) {
            return None;
        }
        Some([hour, minute, second, ms])
    }
}

enum Offset {
    Local,
    Seconds(i64),
}

#[derive(Default)]
struct Zone {
    sign: Option<i64>,
    hour: Option<i64>,
    minute: Option<i64>,
}

impl Zone {
    fn set(&mut self, hours: i64) {
        self.sign = Some(if hours < 0 { -1 } else { 1 });
        self.hour = Some(hours.abs());
        self.minute = Some(0);
    }

    fn is_expecting(&self, value: i64) -> bool {
        self.hour.is_some() && self.minute.is_none() && (0..=59).contains(&value)
    }

    fn is_utc(&self) -> bool {
        self.hour == Some(0) && self.minute == Some(0)
    }

    fn is_empty(&self) -> bool {
        self.hour.is_none()
    }

    /// The offset in seconds, or local time; `Err` for an invalid zone.
    fn write(&self) -> std::result::Result<Offset, ()> {
        let Some(sign) = self.sign else {
            return Ok(Offset::Local);
        };
        let seconds = self.hour.unwrap_or(0) * 3600 + self.minute.unwrap_or(0) * 60;
        if seconds > i64::from(i32::MAX) {
            return Err(());
        }
        Ok(Offset::Seconds(sign * seconds))
    }
}

/// `ReadMilliseconds`: the three most significant digits.
fn read_milliseconds(token: Token) -> i64 {
    let Token::Number { value, length } = token else {
        return 0;
    };
    match length {
        1 => value * 100,
        2 => value * 10,
        3 => value,
        _ => {
            let length = length.min(9);
            value / 10i64.pow(u32::try_from(length - 3).unwrap_or(0))
        }
    }
}

/// `ParseES5DateTime`: the ISO form, or the first token it cannot use.
#[allow(clippy::too_many_lines)]
fn parse_es5(
    scanner: &mut Scanner,
    day: &mut Day,
    time: &mut Clock4,
    zone: &mut Zone,
) -> Option<Token> {
    if scanner.peek().is_sign() {
        let sign = scanner.next();
        if !scanner.peek().is_fixed_number(6) {
            return Some(sign);
        }
        let year = scanner.next().number();
        if sign == Token::Symbol('-') && year == 0 {
            return Some(sign);
        }
        day.add(if sign == Token::Symbol('-') {
            -year
        } else {
            year
        });
    } else if scanner.peek().is_fixed_number(4) {
        day.add(scanner.next().number());
    } else {
        return Some(scanner.next());
    }
    if scanner.skip_symbol('-') {
        let month = scanner.peek();
        if !month.is_fixed_number(2) || !(1..=12).contains(&month.number()) {
            return Some(scanner.next());
        }
        day.add(month.number());
        scanner.next();
        if scanner.skip_symbol('-') {
            let date = scanner.peek();
            if !date.is_fixed_number(2) || !(1..=31).contains(&date.number()) {
                return Some(scanner.next());
            }
            day.add(date.number());
            scanner.next();
        }
    }
    let separator = matches!(
        scanner.peek(),
        Token::Keyword {
            keyword: Keyword::TimeSeparator,
            ..
        }
    );
    if separator {
        scanner.next();
        let hour = scanner.peek();
        if !hour.is_fixed_number(2) || !(0..=24).contains(&hour.number()) {
            return None;
        }
        let hour_is_24 = hour.number() == 24;
        time.add(scanner.next().number());
        if !scanner.skip_symbol(':') {
            return None;
        }
        let minute = scanner.peek();
        if !minute.is_fixed_number(2)
            || !(0..=59).contains(&minute.number())
            || (hour_is_24 && minute.number() > 0)
        {
            return None;
        }
        time.add(scanner.next().number());
        if scanner.skip_symbol(':') {
            let second = scanner.peek();
            if !second.is_fixed_number(2)
                || !(0..=59).contains(&second.number())
                || (hour_is_24 && second.number() > 0)
            {
                return None;
            }
            time.add(scanner.next().number());
            if scanner.skip_symbol('.') {
                let fraction = scanner.peek();
                if !matches!(fraction, Token::Number { .. })
                    || (hour_is_24 && fraction.number() > 0)
                {
                    return None;
                }
                time.add(read_milliseconds(scanner.next()));
            }
        }
        if scanner.peek().is_keyword_z() {
            scanner.next();
            zone.set(0);
        } else if scanner.peek().is_sign() {
            zone.sign = Some(if scanner.next() == Token::Symbol('+') {
                1
            } else {
                -1
            });
            if scanner.peek().is_fixed_number(4) {
                let both = scanner.next().number();
                let (hour, minute) = (both / 100, both % 100);
                if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) {
                    return None;
                }
                zone.hour = Some(hour);
                zone.minute = Some(minute);
            } else {
                let hour = scanner.peek();
                if !hour.is_fixed_number(2) || !(0..=23).contains(&hour.number()) {
                    return None;
                }
                zone.hour = Some(scanner.next().number());
                if !scanner.skip_symbol(':') {
                    return None;
                }
                let minute = scanner.peek();
                if !minute.is_fixed_number(2) || !(0..=59).contains(&minute.number()) {
                    return None;
                }
                zone.minute = Some(scanner.next().number());
            }
        }
        if scanner.peek() != Token::End {
            return None;
        }
    } else if scanner.peek() != Token::End {
        return Some(scanner.next());
    }
    if zone.is_empty() && time.is_empty() {
        zone.set(0);
    }
    day.iso = true;
    Some(Token::End)
}

/// `new Date(string)` in V8.
#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
fn v8_parse(text: &str, zone_of_render: &TimeZone) -> Time {
    let mut scanner = Scanner::new(text);
    let (mut day, mut time, mut zone) = (Day::default(), Clock4::default(), Zone::default());
    let mut token = parse_es5(&mut scanner, &mut day, &mut time, &mut zone)?;
    let mut has_read_number = !day.parts.is_empty();
    while token != Token::End {
        match token {
            Token::Number { value, .. } => {
                has_read_number = true;
                if scanner.skip_symbol(':') {
                    if scanner.skip_symbol(':') {
                        if !time.is_empty() {
                            return None;
                        }
                        time.add(value);
                        time.add(0);
                    } else {
                        if !time.add(value) {
                            return None;
                        }
                        if scanner.peek() == Token::Symbol('.') {
                            scanner.next();
                        }
                    }
                } else if scanner.skip_symbol('.') && time.is_expecting(value) {
                    time.add(value);
                    if !matches!(scanner.peek(), Token::Number { .. }) {
                        return None;
                    }
                    let ms = read_milliseconds(scanner.next());
                    if ms < 0 {
                        return None;
                    }
                    time.add_final(ms);
                } else if zone.is_expecting(value) {
                    zone.minute = Some(value);
                } else if time.is_expecting(value) {
                    time.add_final(value);
                    let peek = scanner.peek();
                    if !matches!(peek, Token::End | Token::WhiteSpace)
                        && !peek.is_keyword_z()
                        && !peek.is_sign()
                    {
                        return None;
                    }
                } else {
                    if !day.add(value) {
                        return None;
                    }
                    scanner.skip_symbol('-');
                }
            }
            Token::Keyword { keyword, .. } => match keyword {
                Keyword::AmPm(offset) if !time.is_empty() => time.hour_offset = Some(offset),
                Keyword::Month(month) => {
                    day.named_month = Some(month);
                    scanner.skip_symbol('-');
                }
                Keyword::Zone(hours) if has_read_number => zone.set(hours),
                _ => {
                    if has_read_number || matches!(scanner.peek(), Token::Number { .. }) {
                        return None;
                    }
                }
            },
            token if token.is_sign() && (zone.is_utc() || !time.is_empty()) => {
                zone.sign = Some(if token == Token::Symbol('+') { 1 } else { -1 });
                let (mut value, mut length) = (0, 0);
                if let Token::Number {
                    value: found,
                    length: digits,
                } = scanner.peek()
                {
                    scanner.next();
                    value = found;
                    length = digits;
                }
                has_read_number = true;
                if scanner.peek() == Token::Symbol(':') {
                    zone.hour = Some(value);
                    zone.minute = None;
                } else if length == 1 || length == 2 {
                    zone.hour = Some(value);
                    zone.minute = Some(0);
                } else if length == 3 || length == 4 {
                    zone.hour = Some(value / 100);
                    zone.minute = Some(value % 100);
                } else {
                    return None;
                }
            }
            token if (token.is_sign() || token == Token::Symbol(')')) && has_read_number => {
                return None
            }
            _ => {}
        }
        token = scanner.next();
    }
    let (year, month, date) = day.write()?;
    let [hour, minute, second, ms] = time.write()?;
    let offset = zone.write().ok()?;
    let value = make_date(
        year as f64,
        month as f64,
        date as f64,
        hour as f64,
        minute as f64,
        second as f64,
        ms as f64,
    );
    match offset {
        Offset::Seconds(seconds) => time_clip(value.map(|value| value - seconds as f64 * 1000.0)),
        Offset::Local => from_local(value, zone_of_render),
    }
}

// dayjs: parsing.

/// dayjs's `parseDate` for a string: its own pattern, read as local time,
/// unless the string ends with `Z`; otherwise `new Date(string)`.
fn parse_date(text: &str, zone: &TimeZone) -> Time {
    static PATTERN: LazyLock<JsRegex> = LazyLock::new(|| {
        compiled(
            "^(\\d{4})[-/]?(\\d{1,2})?[-/]?(\\d{0,2})[Tt\\s]*(\\d{1,2})?:?(\\d{1,2})?:?(\\d{1,2})?[.:]?(\\d+)?$",
            "",
        )
    });
    if !text.ends_with(['Z', 'z']) {
        if let Ok(Some(captures)) = PATTERN.captures_from(text, 0) {
            let group = |index: usize| captures.get(index).map(|found| found.as_str());
            let number = |text: &str| Value::from(text).to_number();
            // `d[2] - 1 || 0`, `d[3] || 1`, `d[4] || 0`: an absent or empty
            // group takes the default, a present `0` does not.
            let month = group(2).map_or(f64::NAN, |month| number(month) - 1.0);
            let month = if month.is_nan() || month == 0.0 {
                0.0
            } else {
                month
            };
            let or = |index: usize, default: f64| {
                group(index)
                    .filter(|text| !text.is_empty())
                    .map_or(default, number)
            };
            let ms = group(7).map_or(0.0, |digits| number(&digits[..digits.len().min(3)]));
            let year = constructor_year(or(1, 0.0));
            return from_local(
                make_date(
                    year,
                    month,
                    or(3, 1.0),
                    or(4, 0.0),
                    or(5, 0.0),
                    or(6, 0.0),
                    ms,
                ),
                zone,
            );
        }
    }
    v8_parse(text, zone)
}

/// One token of a `customParseFormat` format.
enum FormatPart {
    Literal(String),
    Field(&'static str),
}

/// What `customParseFormat`'s parser collects.
#[derive(Default)]
struct Parsed {
    year: Option<f64>,
    month: Option<f64>,
    day: Option<f64>,
    hours: Option<f64>,
    minutes: Option<f64>,
    seconds: Option<f64>,
    milliseconds: Option<f64>,
    zone_offset: Option<f64>,
    week: Option<f64>,
    afternoon: Option<bool>,
}

const MONTH_NAMES: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const WEEKDAY_NAMES: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

/// The English locale's ordinal, in brackets as dayjs returns it.
fn ordinal(number: i64) -> String {
    let suffixes = ["th", "st", "nd", "rd"];
    let rest = number % 100;
    let suffix = usize::try_from((rest - 20) % 10)
        .ok()
        .and_then(|index| suffixes.get(index))
        .or_else(|| {
            usize::try_from(rest)
                .ok()
                .and_then(|index| suffixes.get(index))
        })
        .unwrap_or(&suffixes[0]);
    format!("[{number}{suffix}]")
}

/// `makeParser`'s tokens, a step each. `None` where expanding a localized
/// token (`L`, `l`) throws, as it does for the English locale, which has no
/// formats.
fn format_parts(format: &str, context: &mut FilterContext<'_>) -> Result<Option<Vec<FormatPart>>> {
    const FIELDS: [&str; 28] = [
        "A", "a", "Q", "S", "SS", "SSS", "s", "ss", "m", "mm", "H", "h", "HH", "hh", "D", "DD",
        "Do", "w", "ww", "M", "MM", "MMM", "MMMM", "Y", "YY", "YYYY", "Z", "ZZ",
    ];
    static LOCALIZED: LazyLock<JsRegex> =
        LazyLock::new(|| compiled("(\\[[^\\]]+])|(LTS?|l{1,4}|L{1,4})", "g"));
    static TOKENS: LazyLock<JsRegex> = LazyLock::new(|| {
        compiled(
            "(\\[[^[]*\\])|([-_:/.,()\\s]+)|(A|a|Q|YYYY|YY?|ww?|MM?M?M?|Do|DD?|hh?|HH?|mm?|ss?|S{1,3}|z|ZZ?)",
            "g",
        )
    });
    let mut position = 0;
    while let Ok(Some(captures)) = LOCALIZED.captures_from(format, position) {
        context.step()?;
        let Some(whole) = captures.get(0) else {
            break;
        };
        if captures.get(2).is_some() {
            return Ok(None);
        }
        position = whole.end().max(whole.start() + 1);
        if position > format.len() {
            break;
        }
    }
    let mut parts = Vec::new();
    let mut position = 0;
    while let Ok(Some(captures)) = TOKENS.captures_from(format, position) {
        context.step()?;
        let Some(whole) = captures.get(0) else {
            break;
        };
        let token = whole.as_str();
        if let Some(field) = FIELDS.iter().find(|field| **field == token) {
            parts.push(FormatPart::Field(field));
        } else {
            let literal = token.strip_prefix('[').unwrap_or(token);
            let literal = literal.strip_suffix(']').unwrap_or(literal);
            parts.push(FormatPart::Literal(literal.to_owned()));
        }
        position = whole.end().max(whole.start() + 1);
        if position > format.len() {
            break;
        }
    }
    Ok(Some(parts))
}

fn field_regex(field: &str) -> &'static JsRegex {
    static ONE: LazyLock<JsRegex> = LazyLock::new(|| compiled("\\d", ""));
    static TWO: LazyLock<JsRegex> = LazyLock::new(|| compiled("\\d\\d", ""));
    static THREE: LazyLock<JsRegex> = LazyLock::new(|| compiled("\\d{3}", ""));
    static FOUR: LazyLock<JsRegex> = LazyLock::new(|| compiled("\\d{4}", ""));
    static ONE_TO_TWO: LazyLock<JsRegex> = LazyLock::new(|| compiled("\\d\\d?", ""));
    static SIGNED: LazyLock<JsRegex> = LazyLock::new(|| compiled("[+-]?\\d+", ""));
    static OFFSET: LazyLock<JsRegex> = LazyLock::new(|| compiled("[+-]\\d\\d:?(\\d\\d)?|Z", ""));
    static WORD: LazyLock<JsRegex> = LazyLock::new(|| compiled("\\d*[^-_:/,()\\s\\d]+", ""));
    match field {
        "Q" | "S" => &ONE,
        "SS" | "DD" | "ww" | "MM" | "YY" => &TWO,
        "SSS" => &THREE,
        "YYYY" => &FOUR,
        "Y" => &SIGNED,
        "Z" | "ZZ" => &OFFSET,
        "A" | "a" | "Do" | "MMM" | "MMMM" => &WORD,
        _ => &ONE_TO_TWO,
    }
}

/// The first `units` UTF-16 code units of `text` removed, at a character
/// boundary.
fn skip_utf16(text: &str, units: usize) -> &str {
    let mut count = 0;
    for (index, char) in text.char_indices() {
        if count >= units {
            return &text[index..];
        }
        count += char.len_utf16();
    }
    ""
}

/// `customParseFormat`'s parser: each field is searched for (not anchored)
/// after the literal text consumed so far, and its first occurrence is then
/// removed from the input.
fn parse_fields(
    input: &str,
    parts: &[FormatPart],
    context: &mut FilterContext<'_>,
) -> Result<Option<Parsed>> {
    let mut input = input.to_owned();
    let mut start = 0;
    let mut parsed = Parsed::default();
    for part in parts {
        match part {
            FormatPart::Literal(literal) => start += crate::knap::value::utf16_len(literal),
            FormatPart::Field(field) => {
                // Each field searches and rewrites the input.
                context.step()?;
                context.charge(input.len())?;
                let rest = skip_utf16(&input, start);
                let Some(captures) = field_regex(field).captures_from(rest, 0).ok().flatten()
                else {
                    return Ok(None);
                };
                let Some(value) = captures.get(0).map(|found| found.as_str().to_owned()) else {
                    return Ok(None);
                };
                if apply_field(&mut parsed, field, &value).is_none() {
                    return Ok(None);
                }
                input = input.replacen(&value, "", 1);
            }
        }
    }
    if let Some(afternoon) = parsed.afternoon {
        let hours = parsed.hours.unwrap_or(f64::NAN);
        if afternoon {
            if hours < 12.0 {
                parsed.hours = Some(hours + 12.0);
            }
        } else if (hours - 12.0).abs() < f64::EPSILON {
            parsed.hours = Some(0.0);
        }
    }
    Ok(Some(parsed))
}

fn apply_field(parsed: &mut Parsed, field: &str, value: &str) -> Option<()> {
    let number = Value::from(value).to_number();
    match field {
        "A" => parsed.afternoon = Some(value == "PM"),
        "a" => parsed.afternoon = Some(value == "pm"),
        "Q" => parsed.month = Some((number - 1.0) * 3.0 + 1.0),
        "S" => parsed.milliseconds = Some(number * 100.0),
        "SS" => parsed.milliseconds = Some(number * 10.0),
        "SSS" => parsed.milliseconds = Some(number),
        "s" | "ss" => parsed.seconds = Some(number),
        "m" | "mm" => parsed.minutes = Some(number),
        "H" | "h" | "HH" | "hh" => parsed.hours = Some(number),
        "D" | "DD" => parsed.day = Some(number),
        "Do" => {
            let digits: String = value
                .chars()
                .skip_while(|char| !char.is_ascii_digit())
                .take_while(char::is_ascii_digit)
                .collect();
            if digits.is_empty() {
                return None;
            }
            parsed.day = Some(Value::from(digits.as_str()).to_number());
            for day in 1..=31 {
                if ordinal(day).trim_matches(['[', ']']) == value {
                    parsed.day = Some(f64::from(u8::try_from(day).unwrap_or(0)));
                }
            }
        }
        "w" | "ww" => parsed.week = Some(number),
        "M" | "MM" => parsed.month = Some(number),
        "MMM" => {
            let index = MONTH_NAMES.iter().position(|month| &month[..3] == value)?;
            parsed.month = Some(f64::from(u8::try_from(index + 1).unwrap_or(0)));
        }
        "MMMM" => {
            let index = MONTH_NAMES.iter().position(|month| *month == value)?;
            parsed.month = Some(f64::from(u8::try_from(index + 1).unwrap_or(0)));
        }
        "Y" | "YYYY" => parsed.year = Some(number),
        "YY" => parsed.year = Some(number + if number > 68.0 { 1900.0 } else { 2000.0 }),
        "Z" | "ZZ" => {
            parsed.zone_offset = Some(if value == "Z" {
                0.0
            } else {
                let digits: Vec<f64> = value
                    .split(|char: char| !char.is_ascii_digit())
                    .filter(|part| !part.is_empty())
                    .flat_map(|part| {
                        part.as_bytes()
                            .chunks(2)
                            .map(|pair| {
                                Value::from(std::str::from_utf8(pair).unwrap_or("")).to_number()
                            })
                            .collect::<Vec<_>>()
                    })
                    .collect();
                let minutes = digits.first().copied().unwrap_or(0.0) * 60.0
                    + digits.get(1).copied().unwrap_or(0.0);
                if minutes == 0.0 {
                    0.0
                } else if value.starts_with('+') {
                    -minutes
                } else {
                    minutes
                }
            });
        }
        _ => {}
    }
    Some(())
}

/// `dayjs(input, format, true)`: parsed by the format, then valid only if
/// formatting it again gives the input back.
#[allow(clippy::cast_precision_loss)]
fn parse_strict(
    input: &str,
    format: &str,
    clock: &Clock,
    context: &mut FilterContext<'_>,
) -> Result<Time> {
    let parsed = if format == "x" || format == "X" {
        let number = Value::from(input).to_number() * if format == "X" { 1000.0 } else { 1.0 };
        time_clip(Some(number).filter(|number| number.is_finite()))
    } else {
        let parsed = match format_parts(format, context)? {
            Some(parts) => parse_fields(input, &parts, context)?,
            None => None,
        };
        parsed.and_then(|parsed| build_parsed(&parsed, clock))
    };
    let Some(time) = parsed else {
        return Ok(None);
    };
    Ok((format_date(time, format, &clock.time_zone, context)? == input).then_some(time))
}

#[allow(clippy::cast_precision_loss)]
fn build_parsed(parsed: &Parsed, clock: &Clock) -> Time {
    let now = local(clock.now.as_millisecond() as f64, &clock.time_zone)?;
    let truthy = |value: Option<f64>| value.filter(|value| *value != 0.0 && !value.is_nan());
    let year = truthy(parsed.year);
    let month = truthy(parsed.month);
    let day = truthy(parsed.day).unwrap_or(if year.is_none() && month.is_none() {
        now.day as f64
    } else {
        1.0
    });
    let full_year = year.unwrap_or(now.year as f64);
    let month_index = if year.is_some() && month.is_none() {
        0.0
    } else {
        match parsed.month {
            Some(month) if month > 0.0 => month - 1.0,
            _ => now.month as f64,
        }
    };
    let or_zero = |value: Option<f64>| truthy(value).unwrap_or(0.0);
    let hours = or_zero(parsed.hours);
    let minutes = or_zero(parsed.minutes);
    let seconds = or_zero(parsed.seconds);
    let ms = or_zero(parsed.milliseconds);
    let year = constructor_year(full_year);
    if let Some(offset) = parsed.zone_offset {
        return time_clip(make_date(
            year,
            month_index,
            day,
            hours,
            minutes,
            seconds,
            ms + offset * 60_000.0,
        ));
    }
    let time = from_local(
        make_date(year, month_index, day, hours, minutes, seconds, ms),
        &clock.time_zone,
    )?;
    match truthy(parsed.week) {
        Some(week) => {
            let current = week_of_year(time, &clock.time_zone)?;
            add_days(time, (week - current) * 7.0, &clock.time_zone)
        }
        None => Some(time),
    }
}

// dayjs: calendar arithmetic.

/// `date.date(date.date() + days)`: local `setDate`.
fn add_days(time: f64, days: f64, zone: &TimeZone) -> Time {
    let fields = local(time, zone)?;
    #[allow(clippy::cast_precision_loss)]
    let mut parts = fields.with(fields.year, fields.month, 0);
    parts[2] = fields.day as f64 + days;
    from_local_parts(parts, zone)
}

fn days_in_month(year: i64, month_index: i64) -> i64 {
    let year = year + month_index.div_euclid(12);
    let month = month_index.rem_euclid(12) + 1;
    let next = if month == 12 {
        days_from_civil(year + 1, 1, 1)
    } else {
        days_from_civil(year, month + 1, 1)
    };
    next - days_from_civil(year, month, 1)
}

/// dayjs's `$set` of the month or year: to the first of the month, then the
/// month or year, then the day, clamped to the new month's length. Each
/// step is a local `set*` call, so a step into a DST gap moves the clock as
/// V8 does.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn set_month_or_year(time: f64, months: f64, years: f64, zone: &TimeZone) -> Time {
    let original = local(time, zone)?;
    let first = from_local_parts(original.with(original.year, original.month, 1), zone)?;
    let at_first = local(first, zone)?;
    let mut parts = at_first.with(at_first.year, at_first.month, at_first.day);
    parts[0] += years;
    parts[1] += months;
    let moved = from_local_parts(parts, zone)?;
    let at_moved = local(moved, zone)?;
    let day = original
        .day
        .min(days_in_month(at_moved.year, at_moved.month));
    from_local_parts(at_moved.with(at_moved.year, at_moved.month, day), zone)
}

/// dayjs's `prettyUnit`.
fn pretty_unit(unit: &str) -> String {
    match unit {
        "M" => "month".to_owned(),
        "y" => "year".to_owned(),
        "w" => "week".to_owned(),
        "d" => "day".to_owned(),
        "D" => "date".to_owned(),
        "h" => "hour".to_owned(),
        "m" => "minute".to_owned(),
        "s" => "second".to_owned(),
        "ms" => "millisecond".to_owned(),
        "Q" => "quarter".to_owned(),
        other => {
            let lowered = other.to_lowercase();
            lowered.strip_suffix('s').unwrap_or(&lowered).to_owned()
        }
    }
}

/// dayjs's `add`: calendar units by local field, clock units in
/// milliseconds, and any other unit as milliseconds.
fn add(time: f64, amount: f64, unit: &str, zone: &TimeZone) -> Time {
    match pretty_unit(unit).as_str() {
        "month" => set_month_or_year(time, amount, 0.0, zone),
        "year" => set_month_or_year(time, 0.0, amount, zone),
        "day" => add_days(time, js_round(amount), zone),
        "week" => add_days(time, js_round(7.0 * amount), zone),
        "minute" => time_clip(Some(time + amount * 60_000.0)),
        "hour" => time_clip(Some(time + amount * 3_600_000.0)),
        "second" => time_clip(Some(time + amount * 1000.0)),
        _ => time_clip(Some(time + amount)),
    }
}

fn js_round(number: f64) -> f64 {
    let floor = number.floor();
    if number - floor >= 0.5 {
        floor + 1.0
    } else {
        floor
    }
}

/// The local civil time value (milliseconds of wall-clock time), which
/// dayjs's week arithmetic measures in once its zone correction applies.
#[allow(clippy::cast_precision_loss)]
fn wall_clock(time: f64, zone: &TimeZone) -> Option<f64> {
    let fields = local(time, zone)?;
    make_date(
        fields.year as f64,
        fields.month as f64,
        fields.day as f64,
        fields.hour as f64,
        fields.minute as f64,
        fields.second as f64,
        fields.millisecond as f64,
    )
}

/// `weekOfYear`'s `week()` for the English locale (weeks start on Sunday,
/// the year's week 1 contains January 1).
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn week_of_year(time: f64, zone: &TimeZone) -> Option<f64> {
    let fields = local(time, zone)?;
    let wall = wall_clock(time, zone)?;
    if fields.month == 11 && fields.day > 25 {
        let next_year = make_date((fields.year + 1) as f64, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0)?;
        let end_of_week = make_date(
            fields.year as f64,
            11.0,
            (fields.day + 6 - fields.weekday) as f64,
            23.0,
            59.0,
            59.0,
            999.0,
        )?;
        if next_year < end_of_week {
            return Some(1.0);
        }
    }
    let january_first = days_from_civil(fields.year, 1, 1);
    let weekday = (january_first + 4).rem_euclid(7);
    let week_start = (january_first - weekday) as f64 * MS_PER_DAY - 1.0;
    let weeks = (wall - week_start) / (7.0 * MS_PER_DAY);
    if weeks < 0.0 {
        let start = make_date(
            fields.year as f64,
            fields.month as f64,
            (fields.day - fields.weekday) as f64,
            0.0,
            0.0,
            0.0,
            0.0,
        )?;
        let start = from_local(Some(start), zone)?;
        return week_of_year(start, zone);
    }
    Some(weeks.ceil())
}

/// The ISO week and its year.
fn iso_week(time: f64, zone: &TimeZone) -> Option<(i64, i64)> {
    let fields = local(time, zone)?;
    let date = jiff::civil::Date::new(
        i16::try_from(fields.year).ok()?,
        i8::try_from(fields.month + 1).ok()?,
        i8::try_from(fields.day).ok()?,
    )
    .ok()?;
    let week = date.iso_week_date();
    Some((i64::from(week.week()), i64::from(week.year())))
}

// dayjs: formatting.

/// `padStart` as dayjs's `Utils.s` uses it.
fn pad(value: &str, length: usize) -> String {
    let units = crate::knap::value::utf16_len(value);
    if value.is_empty() || units >= length {
        value.to_owned()
    } else {
        format!("{}{value}", "0".repeat(length - units))
    }
}

/// `format(formatStr)`: `advancedFormat`'s tokens first, then the core
/// tokens, both leaving bracketed text as it is until the core pass drops
/// the brackets. An invalid date formats as `Invalid Date`.
#[allow(clippy::too_many_lines)]
fn format_date(
    time: f64,
    format: &str,
    zone: &TimeZone,
    context: &mut FilterContext<'_>,
) -> Result<String> {
    static ADVANCED: LazyLock<JsRegex> = LazyLock::new(|| {
        compiled(
            "\\[([^\\]]+)]|Q|wo|ww|w|WW|W|zzz|z|gggg|GGGG|Do|X|x|k{1,2}|S",
            "g",
        )
    });
    static CORE: LazyLock<JsRegex> = LazyLock::new(|| {
        compiled(
            "\\[([^\\]]+)]|YYYY|YY|M{1,4}|D{1,2}|d{1,4}|H{1,2}|h{1,2}|a|A|m{1,2}|s{1,2}|Z{1,2}|SSS",
            "g",
        )
    });
    let Some(fields) = local(time, zone) else {
        return Ok("Invalid Date".to_owned());
    };
    let format = if format.is_empty() {
        "YYYY-MM-DDTHH:mm:ssZ"
    } else {
        format
    };
    // Without the plugins that define them, these throw a TypeError.
    let mut missing = None;
    let advanced = replace_with(&ADVANCED, format, context, |captures| {
        let token = captures.get(0).map_or("", |found| found.as_str());
        match token {
            "Q" => ((fields.month + 1 + 2) / 3).to_string(),
            "Do" => ordinal(fields.day),
            "gggg" => {
                missing = Some("_this.weekYear is not a function");
                String::new()
            }
            "GGGG" => iso_week(time, zone).map_or_else(String::new, |(_, year)| year.to_string()),
            "wo" => ordinal(week_of_year(time, zone).unwrap_or(0.0) as i64),
            "w" | "ww" => pad(
                &format_number(week_of_year(time, zone).unwrap_or(0.0)),
                if token == "w" { 1 } else { 2 },
            ),
            "W" | "WW" => pad(
                &iso_week(time, zone).map_or(0, |(week, _)| week).to_string(),
                if token == "W" { 1 } else { 2 },
            ),
            "k" | "kk" => pad(
                &(if fields.hour == 0 { 24 } else { fields.hour }).to_string(),
                token.len(),
            ),
            "X" => format_number((time / 1000.0).floor()),
            "x" => format_number(time),
            "z" | "zzz" => {
                missing = Some("_this.offsetName is not a function");
                String::new()
            }
            other => other.to_owned(),
        }
    })?;
    if let Some(message) = missing {
        return Err(FilterFailure::failed(message));
    }
    // `utcOffset()`: the offset in minutes, rounded to a quarter hour.
    let offset_minutes = -js_round(-(fields.offset_seconds as f64) / 60.0 / 15.0) * 15.0;
    let zone_text = {
        let negative = -offset_minutes;
        let minutes = negative.abs() as i64;
        format!(
            "{}{}:{}",
            if negative <= 0.0 { '+' } else { '-' },
            pad(&(minutes / 60).to_string(), 2),
            pad(&(minutes % 60).to_string(), 2)
        )
    };
    let hour12 = if fields.hour % 12 == 0 {
        12
    } else {
        fields.hour % 12
    };
    replace_with(&CORE, &advanced, context, |captures| {
        if let Some(bracketed) = captures.get(1) {
            return bracketed.as_str().to_owned();
        }
        let token = captures.get(0).map_or("", |found| found.as_str());
        let year = fields.year.to_string();
        match token {
            "YY" => {
                let units: Vec<u16> = year.encode_utf16().collect();
                String::from_utf16_lossy(&units[units.len().saturating_sub(2)..])
            }
            "YYYY" => pad(&year, 4),
            "M" => (fields.month + 1).to_string(),
            "MM" => pad(&(fields.month + 1).to_string(), 2),
            "MMM" => MONTH_NAMES[fields.month as usize][..3].to_owned(),
            "MMMM" => MONTH_NAMES[fields.month as usize].to_owned(),
            "D" => fields.day.to_string(),
            "DD" => pad(&fields.day.to_string(), 2),
            "d" => fields.weekday.to_string(),
            "dd" => WEEKDAY_NAMES[fields.weekday as usize][..2].to_owned(),
            "ddd" => WEEKDAY_NAMES[fields.weekday as usize][..3].to_owned(),
            "dddd" => WEEKDAY_NAMES[fields.weekday as usize].to_owned(),
            "H" => fields.hour.to_string(),
            "HH" => pad(&fields.hour.to_string(), 2),
            "h" => hour12.to_string(),
            "hh" => pad(&hour12.to_string(), 2),
            "a" => (if fields.hour < 12 { "am" } else { "pm" }).to_owned(),
            "A" => (if fields.hour < 12 { "AM" } else { "PM" }).to_owned(),
            "m" => fields.minute.to_string(),
            "mm" => pad(&fields.minute.to_string(), 2),
            "s" => fields.second.to_string(),
            "ss" => pad(&fields.second.to_string(), 2),
            "SSS" => pad(&fields.millisecond.to_string(), 3),
            "Z" => zone_text.clone(),
            _ => zone_text.replacen(':', "", 1),
        }
    })
}

// The filters.

fn date(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let text: &str = input.text;
    if text.is_empty() {
        return Ok(input.text_value());
    }
    let clock = context.clock.clone();
    #[allow(clippy::cast_precision_loss)]
    let now = clock.now.as_millisecond() as f64;
    let Some(param) = param else {
        let time = if text == "now" {
            Some(now)
        } else {
            parse_date(text, &clock.time_zone)
        };
        return text_result(match time {
            Some(time) => format_date(time, "YYYY-MM-DD", &clock.time_zone, context)?,
            None => "Invalid Date".to_owned(),
        });
    };
    let params = unquoted_params(param);
    let output = params.first().cloned().unwrap_or_default();
    let time = match params.get(1).filter(|format| !format.is_empty()) {
        // A `Date` object has no `slice`, so `now` never parses by a format.
        Some(_) if text == "now" => None,
        Some(format) => parse_strict(text, format, &clock, context)?,
        None if text == "now" => Some(now),
        None => parse_date(text, &clock.time_zone),
    };
    let Some(time) = time else {
        context.warn(
            WarningCode::InvalidFilterInput,
            format!("Could not parse \"{text}\" as a date"),
        );
        return Ok(input.text_value());
    };
    text_result(format_date(time, &output, &clock.time_zone, context)?)
}

/// `/^([+-])\s*(\d+)\s*(\w+)s?$/`: sign, amount, and unit.
fn modifier(text: &str) -> Option<(bool, String, String)> {
    static MODIFIER: LazyLock<JsRegex> =
        LazyLock::new(|| compiled("^([+-])\\s*(\\d+)\\s*(\\w+)s?$", ""));
    let captures = MODIFIER.captures_from(text, 0).ok()??;
    Some((
        captures.get(1)?.as_str() == "+",
        captures.get(2)?.as_str().to_owned(),
        captures.get(3)?.as_str().to_owned(),
    ))
}

fn validate_date_modify(param: Option<&str>) -> std::result::Result<(), String> {
    let Some(param) = param.filter(|param| !param.is_empty()) else {
        return Err("requires a modifier (e.g., date_modify:\"+1 day\", \"-2 weeks\")".to_owned());
    };
    let clean = js_trim(&clean_scalar_param(Some(param)).unwrap_or_default()).to_owned();
    let Some((_, _, unit)) = modifier(&clean) else {
        return Err("invalid format. Use \"+1 day\", \"-2 weeks\", etc.".to_owned());
    };
    let lowered = unit.to_lowercase();
    let normalized = lowered.strip_suffix('s').unwrap_or(&lowered);
    let units = ["year", "month", "week", "day", "hour", "minute", "second"];
    if units.contains(&normalized) {
        Ok(())
    } else {
        Err(format!(
            "invalid unit \"{unit}\". Use year, month, week, day, hour, minute, or second"
        ))
    }
}

fn date_modify(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    let text: &str = input.text;
    let Some(param) = param else {
        return Ok(input.text_value());
    };
    if text.is_empty() {
        return Ok(input.text_value());
    }
    let clock = context.clock.clone();
    let Some(time) = parse_date(text, &clock.time_zone) else {
        context.warn(
            WarningCode::InvalidFilterInput,
            format!("Could not parse \"{text}\" as a date"),
        );
        return Ok(input.text_value());
    };
    let clean = js_trim(&clean_scalar_param(Some(param)).unwrap_or_default()).to_owned();
    let Some((plus, amount, unit)) = modifier(&clean) else {
        return Ok(input.text_value());
    };
    let amount = parse_int(&amount).map_or(f64::NAN, |amount| {
        #[allow(clippy::cast_precision_loss)]
        let amount = amount as f64;
        amount
    });
    let amount = if plus { amount } else { -amount };
    text_result(match add(time, amount, &unit, &clock.time_zone) {
        Some(time) => format_date(time, "YYYY-MM-DD", &clock.time_zone, context)?,
        None => "Invalid Date".to_owned(),
    })
}

fn duration(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value> {
    static QUOTED: LazyLock<JsRegex> = LazyLock::new(|| compiled("^[\"'](.*)[\"']$", "g"));
    static ISO: LazyLock<JsRegex> = LazyLock::new(|| {
        compiled(
            "^P(?:(\\d+)Y)?(?:(\\d+)M)?(?:(\\d+)D)?(?:T(?:(\\d+)H)?(?:(\\d+)M)?(?:(\\d+)S)?)?$",
            "",
        )
    });
    if input.text.is_empty() {
        return Ok(input.text_value());
    }
    let text = super::text::replace_pattern(&QUOTED, input.text, "$1", context)?;
    let seconds = match ISO.captures_from(&text, 0).map_err(FilterFailure::failed)? {
        Some(captures) => {
            let part = |index: usize, unit: f64| {
                captures
                    .get(index)
                    .map_or(0.0, |found| Value::from(found.as_str()).to_number() * unit)
            };
            part(1, 365.0 * 86_400.0)
                + part(2, 30.0 * 86_400.0)
                + part(3, 86_400.0)
                + part(4, 3600.0)
                + part(5, 60.0)
                + part(6, 1.0)
        }
        None => match parse_int(&text) {
            #[allow(clippy::cast_precision_loss)]
            Some(seconds) => seconds as f64,
            None => return text_result(text),
        },
    };
    text_result(format_duration(seconds * 1000.0, param, context)?)
}

/// dayjs's duration fields of a millisecond count, as `formatDuration`
/// reads them: whole hours, then the minutes and seconds within.
fn format_duration(
    ms: f64,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<String> {
    static WRAPPED: LazyLock<JsRegex> = LazyLock::new(|| compiled("^[\"'(](.*)[\"')]$", "g"));
    static TOKENS: LazyLock<JsRegex> = LazyLock::new(|| compiled("HH|H|mm|m|ss|s", "g"));
    let truncate = |number: f64| if number < 0.0 { number.ceil() } else { number.floor() } + 0.0;
    let hours = (ms / 3_600_000.0).floor() + 0.0;
    let minutes = truncate((ms % 3_600_000.0) / 60_000.0);
    let seconds = truncate((ms % 60_000.0) / 1000.0);
    let format = match param {
        Some(format) => format.to_owned(),
        None if ms / 3_600_000.0 >= 1.0 => "HH:mm:ss".to_owned(),
        None => "mm:ss".to_owned(),
    };
    let format = super::text::replace_pattern(&WRAPPED, &format, "$1", context)?;
    let two = |number: f64| pad(&format_number(number), 2);
    replace_with(&TOKENS, &format, context, |captures| {
        match captures.get(0).map_or("", |found| found.as_str()) {
            "HH" => two(hours),
            "H" => format_number(hours),
            "mm" => two(minutes),
            "m" => format_number(minutes),
            "ss" => two(seconds),
            _ => format_number(seconds),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone(name: &str) -> TimeZone {
        crate::timefmt::time_zone(name).expect("zone")
    }

    fn iso(time: Time) -> Option<String> {
        #[allow(clippy::cast_possible_truncation)]
        time.map(|time| {
            Timestamp::from_millisecond(time as i64)
                .expect("timestamp")
                .to_string()
        })
    }

    #[test]
    fn civil_days_round_trip() {
        for days in [-800_000, -1, 0, 1, 19_000, 2_000_000] {
            let (year, month, day) = civil_from_days(days);
            assert_eq!(days_from_civil(year, month, day), days);
        }
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_in_month(2024, 1), 29);
        assert_eq!(days_in_month(2023, 13), 29);
    }

    #[test]
    fn v8_parses_iso_and_legacy_forms() {
        let new_york = zone("America/New_York");
        let cases = [
            ("2024-12-01T10:00:00Z", Some("2024-12-01T10:00:00Z")),
            ("2024-12-01T10:00:00.5-0530", Some("2024-12-01T15:30:00.5Z")),
            ("2024-12-01Z", Some("2024-12-01T00:00:00Z")),
            ("+002024-12-01T00:00:00Z", Some("2024-12-01T00:00:00Z")),
            ("12/01/2024", Some("2024-12-01T05:00:00Z")),
            ("Dec 1, 2024 10:30 PM", Some("2024-12-02T03:30:00Z")),
            (
                "Sun, 01 Dec 2024 10:00:00 GMT",
                Some("2024-12-01T10:00:00Z"),
            ),
            (
                "Sun Dec 01 2024 10:00:00 GMT+0100 (Central European Standard Time)",
                Some("2024-12-01T09:00:00Z"),
            ),
            ("June 5", Some("2001-06-05T04:00:00Z")),
            ("01.12.2024", Some("2024-01-12T05:00:00Z")),
            ("2024-02-30T00:00:00Z", Some("2024-03-01T00:00:00Z")),
            ("2024-12-01T24:00:00Z", Some("2024-12-02T00:00:00Z")),
            ("2024-12-01T10:00:00 UTC", None),
            ("tomorrow", None),
            ("24:00", None),
            ("2024-13-01T00:00:00Z", None),
        ];
        for (text, expected) in cases {
            assert_eq!(
                iso(v8_parse(text, &new_york)).as_deref(),
                expected,
                "{text}"
            );
        }
    }

    #[test]
    fn local_times_resolve_gaps_forward_and_folds_earlier() {
        let new_york = zone("America/New_York");
        let gap = from_local(make_date(2024.0, 2.0, 10.0, 2.0, 30.0, 0.0, 0.0), &new_york);
        assert_eq!(iso(gap).as_deref(), Some("2024-03-10T07:30:00Z"));
        let fold = from_local(make_date(2024.0, 10.0, 3.0, 1.0, 30.0, 0.0, 0.0), &new_york);
        assert_eq!(iso(fold).as_deref(), Some("2024-11-03T05:30:00Z"));
    }

    #[test]
    fn ordinals_are_english() {
        let ordinals: Vec<String> = [1, 2, 3, 4, 11, 12, 13, 21, 22, 101, 111]
            .into_iter()
            .map(ordinal)
            .collect();
        assert_eq!(
            ordinals,
            [
                "[1st]", "[2nd]", "[3rd]", "[4th]", "[11th]", "[12th]", "[13th]", "[21st]",
                "[22nd]", "[101st]", "[111th]"
            ]
        );
    }
}
