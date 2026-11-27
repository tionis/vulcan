use serde_json::Value;
use std::mem::MaybeUninit;

use crate::expression::functions::{parse_date_like_string, parse_duration_string, parse_wikilink};

#[cfg(unix)]
use libc::{localtime_r, time_t, tm};
#[cfg(windows)]
use libc::{localtime_s, time_t, tm};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataviewValueType {
    Null,
    Text,
    Number,
    Boolean,
    Date,
    Duration,
    Link,
    List,
    Object,
}

impl DataviewValueType {
    #[must_use]
    pub fn typeof_name(self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Text => "string",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Date => "date",
            Self::Duration => "duration",
            Self::Link => "link",
            Self::List => "array",
            Self::Object => "object",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DataviewTimeZone {
    #[default]
    System,
    FixedOffsetMinutes(i32),
    /// An IANA zone such as `Europe/Berlin`, interned so the zone stays
    /// `Copy` (see [`named_zone`]).
    Named(&'static jiff::tz::TimeZone),
}

/// The zone an IANA name names, loaded once per distinct name and kept for
/// the process: there are a few hundred names, and zones are compared and
/// copied freely while rendering.
fn named_zone(name: &str) -> Option<&'static jiff::tz::TimeZone> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static ZONES: OnceLock<Mutex<HashMap<String, &'static jiff::tz::TimeZone>>> = OnceLock::new();
    let zones = ZONES.get_or_init(Mutex::default);
    let mut zones = zones
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(zone) = zones.get(name) {
        return Some(zone);
    }
    let zone: &'static jiff::tz::TimeZone = Box::leak(Box::new(crate::timefmt::time_zone(name)?));
    zones.insert(name.to_string(), zone);
    Some(zone)
}

impl DataviewTimeZone {
    #[must_use]
    pub fn parse(raw: Option<&str>) -> Self {
        let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
            return Self::System;
        };

        match raw.to_ascii_lowercase().as_str() {
            "system" | "local" => Self::System,
            _ => Self::parse_zone(raw).unwrap_or(Self::System),
        }
    }

    /// A zone as Luxon names one: `UTC` (or `Z`), a fixed offset (`UTC+5`,
    /// `UTC-03:30`, `+05:00`), or an IANA name; `None` for anything else.
    #[must_use]
    pub fn parse_zone(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let lower = raw.to_ascii_lowercase();
        if matches!(lower.as_str(), "system" | "local") {
            return Some(Self::System);
        }
        if matches!(lower.as_str(), "utc" | "z" | "gmt" | "utc+0" | "utc-0") {
            return Some(Self::FixedOffsetMinutes(0));
        }
        let offset = lower
            .strip_prefix("utc")
            .or_else(|| lower.strip_prefix("gmt"))
            .unwrap_or(&lower);
        if let Some(minutes) = parse_luxon_offset_minutes(offset) {
            return Some(Self::FixedOffsetMinutes(minutes));
        }
        named_zone(raw).map(Self::Named)
    }

    /// The zone a script sees as local: the configured one, else the
    /// device's IANA zone when it can be named, else the system clock.
    #[must_use]
    pub fn resolve_local(configured: Option<&str>) -> Self {
        match Self::parse(configured) {
            Self::System => named_zone(&crate::mdbase::default_mdbase_timezone())
                .filter(|zone| zone.iana_name() != Some("UTC") || system_local_offset_ms(0) == 0)
                .map_or(Self::System, Self::Named),
            zone => zone,
        }
    }

    /// The name Luxon gives this zone: `UTC`, `UTC+5`, `UTC-3:30`, or the
    /// IANA name.
    #[must_use]
    pub fn name(self) -> String {
        match self {
            Self::System => crate::mdbase::default_mdbase_timezone(),
            Self::FixedOffsetMinutes(0) => "UTC".to_string(),
            Self::FixedOffsetMinutes(minutes) => {
                let sign = if minutes < 0 { '-' } else { '+' };
                let (hours, rest) = (minutes.abs() / 60, minutes.abs() % 60);
                if rest == 0 {
                    format!("UTC{sign}{hours}")
                } else {
                    format!("UTC{sign}{hours}:{rest:02}")
                }
            }
            Self::Named(zone) => zone.iana_name().unwrap_or("UTC").to_string(),
        }
    }

    #[must_use]
    pub fn offset_ms_at(self, timestamp_ms: i64) -> i64 {
        match self {
            Self::System => system_local_offset_ms(timestamp_ms),
            Self::FixedOffsetMinutes(minutes) => i64::from(minutes) * 60_000,
            Self::Named(zone) => jiff::Timestamp::from_millisecond(timestamp_ms)
                .map_or(0, |instant| {
                    i64::from(zone.to_offset(instant).seconds()) * 1_000
                }),
        }
    }

    /// The offset in force at a wall-clock time in this zone (milliseconds
    /// since the epoch read as UTC). An ambiguous time takes the earlier
    /// offset, and a time skipped by a transition the offset before it.
    #[must_use]
    pub fn offset_ms_for_wall(self, wall_ms: i64) -> i64 {
        const DAY_MS: i64 = 86_400_000;
        let before = self.offset_ms_at(wall_ms - DAY_MS);
        let after = self.offset_ms_at(wall_ms + DAY_MS);
        let fits = |offset: i64| self.offset_ms_at(wall_ms - offset) == offset;
        match (fits(before), fits(after)) {
            // Twice on the clock: the first time, which has the larger offset.
            (true, true) => before.max(after),
            (false, true) => after,
            // Otherwise the offset before any change, which also reads a
            // time skipped by the clock.
            _ => before,
        }
    }

    #[must_use]
    pub fn localize_utc_ms(self, timestamp_ms: i64) -> i64 {
        timestamp_ms.saturating_add(self.offset_ms_at(timestamp_ms))
    }
}

#[must_use]
pub fn dataview_value_type(value: &Value) -> DataviewValueType {
    match value {
        Value::Null => DataviewValueType::Null,
        Value::Bool(_) => DataviewValueType::Boolean,
        Value::Number(_) => DataviewValueType::Number,
        Value::String(text) => {
            let trimmed = text.trim();
            if parse_wikilink(trimmed).is_some() {
                DataviewValueType::Link
            } else if parse_date_like_string(trimmed).is_some() {
                DataviewValueType::Date
            } else if parse_duration_string(trimmed).is_some() {
                DataviewValueType::Duration
            } else {
                DataviewValueType::Text
            }
        }
        Value::Array(_) => DataviewValueType::List,
        Value::Object(_) => DataviewValueType::Object,
    }
}

/// `+5`, `-3:30`, `+05:00`, or `+0530`, as Luxon's fixed-offset names allow.
fn parse_luxon_offset_minutes(raw: &str) -> Option<i32> {
    let sign = match raw.as_bytes().first().copied() {
        Some(b'+') => 1_i32,
        Some(b'-') => -1_i32,
        _ => return None,
    };
    let rest = &raw[1..];
    let (hours, minutes) = match rest.split_once(':') {
        Some((hours, minutes)) => (hours, minutes),
        None if rest.len() == 4 => (&rest[..2], &rest[2..]),
        None if (1..=2).contains(&rest.len()) => (rest, "0"),
        None => return None,
    };
    let hours = hours.parse::<i32>().ok()?;
    let minutes = minutes.parse::<i32>().ok()?;
    ((0..=23).contains(&hours) && (0..=59).contains(&minutes))
        .then_some(sign * (hours * 60 + minutes))
}

#[cfg(unix)]
fn system_local_offset_ms(timestamp_ms: i64) -> i64 {
    let seconds = timestamp_ms.div_euclid(1000);
    let mut result = MaybeUninit::<tm>::uninit();
    let time = seconds as time_t;

    // SAFETY: `time` and `result` point to valid memory for the duration of the call.
    let local = unsafe {
        if localtime_r(&raw const time, result.as_mut_ptr()).is_null() {
            return 0;
        }
        result.assume_init()
    };

    let year = i64::from(local.tm_year) + 1900;
    let month = i64::from(local.tm_mon) + 1;
    let day = i64::from(local.tm_mday);
    let hour = i64::from(local.tm_hour);
    let minute = i64::from(local.tm_min);
    let second = i64::from(local.tm_sec);
    let local_ms = timestamp_from_civil(year, month, day)
        .saturating_add(hour * 3_600_000)
        .saturating_add(minute * 60_000)
        .saturating_add(second * 1_000);
    local_ms.saturating_sub(seconds * 1_000)
}

#[cfg(windows)]
fn system_local_offset_ms(timestamp_ms: i64) -> i64 {
    let seconds = timestamp_ms.div_euclid(1000);
    let mut result = MaybeUninit::<tm>::uninit();
    let time = seconds as time_t;

    // SAFETY: `time` and `result` point to valid memory for the duration of the call.
    let local = unsafe {
        if localtime_s(result.as_mut_ptr(), &raw const time) != 0 {
            return 0;
        }
        result.assume_init()
    };

    let year = i64::from(local.tm_year) + 1900;
    let month = i64::from(local.tm_mon) + 1;
    let day = i64::from(local.tm_mday);
    let hour = i64::from(local.tm_hour);
    let minute = i64::from(local.tm_min);
    let second = i64::from(local.tm_sec);
    let local_ms = timestamp_from_civil(year, month, day)
        .saturating_add(hour * 3_600_000)
        .saturating_add(minute * 60_000)
        .saturating_add(second * 1_000);
    local_ms.saturating_sub(seconds * 1_000)
}

#[cfg(not(any(unix, windows)))]
fn system_local_offset_ms(_timestamp_ms: i64) -> i64 {
    0
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let adjusted_year = if month <= 2 { year - 1 } else { year };
    let adjusted_month = if month <= 2 { month + 9 } else { month - 3 };
    let era = if adjusted_year >= 0 {
        adjusted_year
    } else {
        adjusted_year - 399
    } / 400;
    let year_of_era = adjusted_year - era * 400;
    let day_of_year = (153 * adjusted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn timestamp_from_civil(year: i64, month: i64, day: i64) -> i64 {
    days_from_civil(year, month, day) * 86_400_000
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn classifies_all_dataview_value_kinds() {
        assert_eq!(dataview_value_type(&Value::Null), DataviewValueType::Null);
        assert_eq!(
            dataview_value_type(&json!("hello")),
            DataviewValueType::Text
        );
        assert_eq!(dataview_value_type(&json!(42)), DataviewValueType::Number);
        assert_eq!(
            dataview_value_type(&json!(true)),
            DataviewValueType::Boolean
        );
        assert_eq!(
            dataview_value_type(&json!("2026-04-18")),
            DataviewValueType::Date
        );
        assert_eq!(
            dataview_value_type(&json!("1d 3h")),
            DataviewValueType::Duration
        );
        assert_eq!(
            dataview_value_type(&json!("[[Alpha]]")),
            DataviewValueType::Link
        );
        assert_eq!(
            dataview_value_type(&json!(["a", "b"])),
            DataviewValueType::List
        );
        assert_eq!(
            dataview_value_type(&json!({"a": 1})),
            DataviewValueType::Object
        );
    }

    #[test]
    fn parses_timezone_override_strings() {
        assert_eq!(
            DataviewTimeZone::parse(Some("+02:30")),
            DataviewTimeZone::FixedOffsetMinutes(150)
        );
        assert_eq!(
            DataviewTimeZone::parse(Some("-0530")),
            DataviewTimeZone::FixedOffsetMinutes(-330)
        );
        assert_eq!(
            DataviewTimeZone::parse(Some("utc")),
            DataviewTimeZone::FixedOffsetMinutes(0)
        );
        assert_eq!(
            DataviewTimeZone::parse(Some("local")),
            DataviewTimeZone::System
        );
        assert_eq!(
            DataviewTimeZone::parse(Some("bogus")),
            DataviewTimeZone::System
        );
    }

    #[test]
    fn localizes_using_fixed_offsets() {
        let zone = DataviewTimeZone::FixedOffsetMinutes(120);
        assert_eq!(zone.offset_ms_at(0), 7_200_000);
        assert_eq!(zone.localize_utc_ms(1_000), 7_201_000);
    }

    #[test]
    fn zones_parse_and_name_as_luxon_does() {
        let berlin = DataviewTimeZone::parse_zone("Europe/Berlin").expect("IANA zone");
        assert_eq!(berlin.name(), "Europe/Berlin");
        assert_eq!(DataviewTimeZone::parse(Some("Europe/Berlin")), berlin);
        for (raw, minutes, name) in [
            ("UTC", 0, "UTC"),
            ("z", 0, "UTC"),
            ("UTC+5", 300, "UTC+5"),
            ("+05:30", 330, "UTC+5:30"),
            ("UTC-0330", -210, "UTC-3:30"),
        ] {
            let zone = DataviewTimeZone::parse_zone(raw).expect(raw);
            assert_eq!(zone, DataviewTimeZone::FixedOffsetMinutes(minutes), "{raw}");
            assert_eq!(zone.name(), name, "{raw}");
        }
        assert_eq!(DataviewTimeZone::parse_zone("Nowhere/Else"), None);
        assert_eq!(
            DataviewTimeZone::parse(Some("Nowhere/Else")),
            DataviewTimeZone::System
        );
    }

    #[test]
    fn wall_clock_offsets_follow_transitions() {
        let berlin = DataviewTimeZone::parse_zone("Europe/Berlin").expect("IANA zone");
        let wall = |text: &str| parse_date_like_string(text).expect(text);
        let hour = 3_600_000;
        assert_eq!(berlin.offset_ms_for_wall(wall("2026-01-15T12:00:00")), hour);
        assert_eq!(
            berlin.offset_ms_for_wall(wall("2026-07-15T12:00:00")),
            2 * hour
        );
        // Just before and after the spring change at 02:00.
        assert_eq!(berlin.offset_ms_for_wall(wall("2026-03-29T01:30:00")), hour);
        assert_eq!(
            berlin.offset_ms_for_wall(wall("2026-03-29T03:30:00")),
            2 * hour
        );
        // 02:30 never happens; 02:30 in October happens twice, first in summer time.
        assert_eq!(berlin.offset_ms_for_wall(wall("2026-03-29T02:30:00")), hour);
        assert_eq!(
            berlin.offset_ms_for_wall(wall("2026-10-25T02:30:00")),
            2 * hour
        );
    }
}
