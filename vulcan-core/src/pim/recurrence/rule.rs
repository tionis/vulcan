//! RRULE values (RFC 5545 §3.3.10): parsing, validation and canonical display.

use std::fmt;

use jiff::civil::Weekday;
use serde::{Serialize, Serializer};

use crate::pim::ical::DateValue;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Frequency {
    Secondly,
    Minutely,
    Hourly,
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

impl Frequency {
    fn parse(value: &str) -> Option<Self> {
        Some(match value.to_ascii_uppercase().as_str() {
            "SECONDLY" => Self::Secondly,
            "MINUTELY" => Self::Minutely,
            "HOURLY" => Self::Hourly,
            "DAILY" => Self::Daily,
            "WEEKLY" => Self::Weekly,
            "MONTHLY" => Self::Monthly,
            "YEARLY" => Self::Yearly,
            _ => return None,
        })
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Secondly => "SECONDLY",
            Self::Minutely => "MINUTELY",
            Self::Hourly => "HOURLY",
            Self::Daily => "DAILY",
            Self::Weekly => "WEEKLY",
            Self::Monthly => "MONTHLY",
            Self::Yearly => "YEARLY",
        }
    }
}

/// A `BYDAY` entry such as `MO`, `2TU` or `-1FR`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WeekdayNum {
    /// The ordinal (`2` in `2TU`, `-1` in `-1FR`); `None` means every such weekday.
    pub ordinal: Option<i16>,
    pub weekday: Weekday,
}

pub(crate) fn weekday_code(weekday: Weekday) -> &'static str {
    match weekday {
        Weekday::Monday => "MO",
        Weekday::Tuesday => "TU",
        Weekday::Wednesday => "WE",
        Weekday::Thursday => "TH",
        Weekday::Friday => "FR",
        Weekday::Saturday => "SA",
        Weekday::Sunday => "SU",
    }
}

fn parse_weekday(code: &str) -> Option<Weekday> {
    Some(match code.to_ascii_uppercase().as_str() {
        "MO" => Weekday::Monday,
        "TU" => Weekday::Tuesday,
        "WE" => Weekday::Wednesday,
        "TH" => Weekday::Thursday,
        "FR" => Weekday::Friday,
        "SA" => Weekday::Saturday,
        "SU" => Weekday::Sunday,
        _ => return None,
    })
}

/// A parsed recurrence rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub frequency: Frequency,
    pub interval: u32,
    pub until: Option<DateValue>,
    pub count: Option<u32>,
    pub by_second: Vec<i8>,
    pub by_minute: Vec<i8>,
    pub by_hour: Vec<i8>,
    pub by_day: Vec<WeekdayNum>,
    pub by_month_day: Vec<i8>,
    pub by_year_day: Vec<i16>,
    pub by_week_no: Vec<i8>,
    pub by_month: Vec<i8>,
    pub by_set_pos: Vec<i16>,
    pub week_start: Weekday,
    /// Parts the parser did not understand (`X-` names, `RSCALE`, ...), kept for display.
    pub unknown: Vec<(String, String)>,
}

impl Rule {
    /// Parse and validate an RRULE value such as `FREQ=WEEKLY;BYDAY=MO,WE`.
    pub fn parse(value: &str) -> Result<Self, String> {
        let mut frequency = None;
        let mut rule = Self {
            frequency: Frequency::Daily,
            interval: 1,
            until: None,
            count: None,
            by_second: Vec::new(),
            by_minute: Vec::new(),
            by_hour: Vec::new(),
            by_day: Vec::new(),
            by_month_day: Vec::new(),
            by_year_day: Vec::new(),
            by_week_no: Vec::new(),
            by_month: Vec::new(),
            by_set_pos: Vec::new(),
            week_start: Weekday::Monday,
            unknown: Vec::new(),
        };
        let mut seen = Vec::new();
        for part in value
            .trim()
            .split(';')
            .filter(|part| !part.trim().is_empty())
        {
            let (name, raw) = part
                .split_once('=')
                .ok_or_else(|| format!("RRULE part `{part}` has no `=`"))?;
            let name = name.trim().to_ascii_uppercase();
            let raw = raw.trim();
            if seen.contains(&name) {
                return Err(format!("RRULE repeats `{name}`"));
            }
            seen.push(name.clone());
            match name.as_str() {
                "FREQ" => {
                    frequency =
                        Some(Frequency::parse(raw).ok_or_else(|| format!("unknown FREQ `{raw}`"))?);
                }
                "INTERVAL" => {
                    rule.interval = raw
                        .parse()
                        .ok()
                        .filter(|interval| *interval >= 1)
                        .ok_or_else(|| format!("invalid INTERVAL `{raw}`"))?;
                }
                "COUNT" => {
                    rule.count = Some(
                        raw.parse()
                            .ok()
                            .filter(|count| *count >= 1)
                            .ok_or_else(|| format!("invalid COUNT `{raw}`"))?,
                    );
                }
                "UNTIL" => rule.until = Some(DateValue::parse(raw, None, None)?),
                "BYSECOND" => rule.by_second = numbers(raw, &name, 0, 60, false)?,
                "BYMINUTE" => rule.by_minute = numbers(raw, &name, 0, 59, false)?,
                "BYHOUR" => rule.by_hour = numbers(raw, &name, 0, 23, false)?,
                "BYMONTHDAY" => rule.by_month_day = numbers(raw, &name, 1, 31, true)?,
                "BYYEARDAY" => rule.by_year_day = numbers(raw, &name, 1, 366, true)?,
                "BYWEEKNO" => rule.by_week_no = numbers(raw, &name, 1, 53, true)?,
                "BYMONTH" => rule.by_month = numbers(raw, &name, 1, 12, false)?,
                "BYSETPOS" => rule.by_set_pos = numbers(raw, &name, 1, 366, true)?,
                "BYDAY" => rule.by_day = by_day(raw)?,
                "WKST" => {
                    rule.week_start =
                        parse_weekday(raw).ok_or_else(|| format!("invalid WKST `{raw}`"))?;
                }
                _ => rule.unknown.push((name, raw.to_string())),
            }
        }
        rule.frequency = frequency.ok_or_else(|| "RRULE has no FREQ".to_string())?;
        rule.validate()?;
        Ok(rule)
    }

    fn validate(&self) -> Result<(), String> {
        if self.count.is_some() && self.until.is_some() {
            return Err("RRULE has both COUNT and UNTIL".to_string());
        }
        if !self.by_week_no.is_empty() && self.frequency != Frequency::Yearly {
            return Err("BYWEEKNO is only valid with FREQ=YEARLY".to_string());
        }
        if !self.by_year_day.is_empty()
            && matches!(
                self.frequency,
                Frequency::Daily | Frequency::Weekly | Frequency::Monthly
            )
        {
            return Err(format!(
                "BYYEARDAY is not valid with FREQ={}",
                self.frequency.as_str()
            ));
        }
        if !self.by_month_day.is_empty() && self.frequency == Frequency::Weekly {
            return Err("BYMONTHDAY is not valid with FREQ=WEEKLY".to_string());
        }
        let ordinals_allowed = match self.frequency {
            Frequency::Monthly => true,
            Frequency::Yearly => self.by_week_no.is_empty(),
            _ => false,
        };
        if !ordinals_allowed && self.by_day.iter().any(|day| day.ordinal.is_some()) {
            return Err(format!(
                "BYDAY ordinals are not valid with FREQ={}{}",
                self.frequency.as_str(),
                if self.by_week_no.is_empty() {
                    ""
                } else {
                    " and BYWEEKNO"
                }
            ));
        }
        let ordinal_limit = if self.frequency == Frequency::Monthly {
            5
        } else {
            53
        };
        if let Some(day) = self.by_day.iter().find(|day| {
            day.ordinal
                .is_some_and(|ordinal| ordinal.abs() > ordinal_limit)
        }) {
            return Err(format!(
                "BYDAY ordinal {} is out of range",
                day.ordinal.unwrap_or_default()
            ));
        }
        if !self.by_set_pos.is_empty() && !self.has_by_rule_besides_set_pos() {
            return Err("BYSETPOS needs another BYxxx rule part".to_string());
        }
        Ok(())
    }

    fn has_by_rule_besides_set_pos(&self) -> bool {
        !(self.by_second.is_empty()
            && self.by_minute.is_empty()
            && self.by_hour.is_empty()
            && self.by_day.is_empty()
            && self.by_month_day.is_empty()
            && self.by_year_day.is_empty()
            && self.by_week_no.is_empty()
            && self.by_month.is_empty())
    }
}

fn numbers<T>(raw: &str, name: &str, min: i16, max: i16, negative: bool) -> Result<Vec<T>, String>
where
    T: TryFrom<i16> + PartialEq,
{
    let mut values = Vec::new();
    for part in raw.split(',') {
        let number: i16 = part
            .trim()
            .trim_start_matches('+')
            .parse()
            .map_err(|_| format!("invalid {name} value `{part}`"))?;
        let magnitude = number.abs();
        let valid = if number < 0 {
            negative && (min..=max).contains(&magnitude)
        } else {
            (min..=max).contains(&number)
        };
        if !valid {
            return Err(format!("{name} value `{part}` is out of range"));
        }
        let value =
            T::try_from(number).map_err(|_| format!("{name} value `{part}` is out of range"))?;
        if !values.contains(&value) {
            values.push(value);
        }
    }
    Ok(values)
}

fn by_day(raw: &str) -> Result<Vec<WeekdayNum>, String> {
    let mut days = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.len() < 2 {
            return Err(format!("invalid BYDAY value `{part}`"));
        }
        let (ordinal, code) = part.split_at(part.len() - 2);
        let weekday = parse_weekday(code).ok_or_else(|| format!("invalid BYDAY value `{part}`"))?;
        let ordinal = if ordinal.is_empty() {
            None
        } else {
            let number: i16 = ordinal
                .trim_start_matches('+')
                .parse()
                .map_err(|_| format!("invalid BYDAY value `{part}`"))?;
            if number == 0 {
                return Err(format!("invalid BYDAY value `{part}`"));
            }
            Some(number)
        };
        let day = WeekdayNum { ordinal, weekday };
        if !days.contains(&day) {
            days.push(day);
        }
    }
    Ok(days)
}

fn until_text(until: &DateValue) -> String {
    match until {
        DateValue::Date(date) => date.strftime("%Y%m%d").to_string(),
        DateValue::Utc(timestamp) => timestamp.strftime("%Y%m%dT%H%M%SZ").to_string(),
        DateValue::Floating(datetime) | DateValue::Zoned { datetime, .. } => {
            datetime.strftime("%Y%m%dT%H%M%S").to_string()
        }
    }
}

impl fmt::Display for Rule {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn join<T: fmt::Display>(values: &[T]) -> String {
            values
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",")
        }
        write!(formatter, "FREQ={}", self.frequency.as_str())?;
        if self.interval != 1 {
            write!(formatter, ";INTERVAL={}", self.interval)?;
        }
        if let Some(count) = self.count {
            write!(formatter, ";COUNT={count}")?;
        }
        if let Some(until) = &self.until {
            write!(formatter, ";UNTIL={}", until_text(until))?;
        }
        for (name, values) in [
            ("BYSECOND", join(&self.by_second)),
            ("BYMINUTE", join(&self.by_minute)),
            ("BYHOUR", join(&self.by_hour)),
        ] {
            if !values.is_empty() {
                write!(formatter, ";{name}={values}")?;
            }
        }
        if !self.by_day.is_empty() {
            let days: Vec<String> = self
                .by_day
                .iter()
                .map(|day| match day.ordinal {
                    Some(ordinal) => format!("{ordinal}{}", weekday_code(day.weekday)),
                    None => weekday_code(day.weekday).to_string(),
                })
                .collect();
            write!(formatter, ";BYDAY={}", days.join(","))?;
        }
        for (name, values) in [
            ("BYMONTHDAY", join(&self.by_month_day)),
            ("BYYEARDAY", join(&self.by_year_day)),
            ("BYWEEKNO", join(&self.by_week_no)),
            ("BYMONTH", join(&self.by_month)),
            ("BYSETPOS", join(&self.by_set_pos)),
        ] {
            if !values.is_empty() {
                write!(formatter, ";{name}={values}")?;
            }
        }
        if self.week_start != Weekday::Monday {
            write!(formatter, ";WKST={}", weekday_code(self.week_start))?;
        }
        for (name, value) in &self.unknown {
            write!(formatter, ";{name}={value}")?;
        }
        Ok(())
    }
}

impl Serialize for Rule {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_displays_canonically() {
        let rule =
            Rule::parse("freq=monthly;byday=-1FR,+2mo;interval=2;until=20271231T235959Z;wkst=SU")
                .unwrap();
        assert_eq!(rule.frequency, Frequency::Monthly);
        assert_eq!(rule.interval, 2);
        assert_eq!(
            rule.by_day,
            [
                WeekdayNum {
                    ordinal: Some(-1),
                    weekday: Weekday::Friday
                },
                WeekdayNum {
                    ordinal: Some(2),
                    weekday: Weekday::Monday
                }
            ]
        );
        assert_eq!(
            rule.to_string(),
            "FREQ=MONTHLY;INTERVAL=2;UNTIL=20271231T235959Z;BYDAY=-1FR,2MO;WKST=SU"
        );
        let round_trip = Rule::parse(&rule.to_string()).unwrap();
        assert_eq!(round_trip, rule);
    }

    #[test]
    fn keeps_unknown_parts() {
        let rule = Rule::parse("FREQ=YEARLY;RSCALE=GREGORIAN;SKIP=OMIT").unwrap();
        assert_eq!(rule.to_string(), "FREQ=YEARLY;RSCALE=GREGORIAN;SKIP=OMIT");
    }

    #[test]
    fn rejects_invalid_rules() {
        for invalid in [
            "",
            "INTERVAL=2",
            "FREQ=FORTNIGHTLY",
            "FREQ=DAILY;COUNT=0",
            "FREQ=DAILY;INTERVAL=0",
            "FREQ=DAILY;COUNT=2;UNTIL=20260101",
            "FREQ=DAILY;BYMONTH=13",
            "FREQ=DAILY;BYMONTHDAY=0",
            "FREQ=DAILY;BYHOUR=-1",
            "FREQ=MONTHLY;BYWEEKNO=1",
            "FREQ=MONTHLY;BYYEARDAY=1",
            "FREQ=WEEKLY;BYMONTHDAY=1",
            "FREQ=WEEKLY;BYDAY=1MO",
            "FREQ=MONTHLY;BYDAY=6MO",
            "FREQ=YEARLY;BYWEEKNO=1;BYDAY=1MO",
            "FREQ=MONTHLY;BYDAY=0MO",
            "FREQ=MONTHLY;BYDAY=XX",
            "FREQ=DAILY;BYSETPOS=1",
            "FREQ=DAILY;FREQ=WEEKLY",
            "FREQ=DAILY;COUNT",
        ] {
            assert!(Rule::parse(invalid).is_err(), "accepted `{invalid}`");
        }
    }

    #[test]
    fn negative_values_where_allowed() {
        let rule = Rule::parse("FREQ=YEARLY;BYYEARDAY=-1,100;BYSETPOS=-2").unwrap();
        assert_eq!(rule.by_year_day, [-1, 100]);
        assert_eq!(rule.by_set_pos, [-2]);
    }
}
