//! The `cycle` calendar model (algorithms A.2.5, C21–C23): custom months,
//! intercalary periods and leap rules over linearly counted years.

use super::{Calendar, CalendarError, Precision, TimeValue};
use regex::Regex;
use serde::{Deserialize, Serialize};

const MINUTES_PER_DAY: i64 = 1440;

/// A month of a cycle calendar.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
pub struct Month {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub days: u32,
}

/// An intercalary period: festival days outside the months.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
pub struct Intercalary {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The month (or intercalary period) it follows.
    pub after_month: String,
    pub days: u32,
    /// Exists only in leap years.
    #[serde(default)]
    pub leap: bool,
}

/// A leap rule (A.2.5).
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
pub struct LeapRule {
    pub every: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub except_every: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unless_every: Option<i64>,
    #[serde(default)]
    pub add_days: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_month: Option<String>,
}

impl LeapRule {
    fn applies(&self, k: i64) -> bool {
        let divides = |by: i64| by != 0 && k.rem_euclid(by) == 0;
        divides(self.every)
            && (!self.except_every.is_some_and(divides) || self.unless_every.is_some_and(divides))
    }
}

/// One period of a concrete year.
#[derive(Debug, Clone)]
struct Period<'c> {
    name: &'c str,
    intercalary: bool,
    start: i64,
    days: i64,
}

/// The periods of one year and its length `L`.
struct Year<'c> {
    periods: Vec<Period<'c>>,
    length: i64,
}

impl Calendar {
    fn cycle_year(&self, year: i64) -> Year<'_> {
        #[allow(clippy::cast_possible_truncation)] // Year numbers are whole.
        let k = year - self.epoch as i64;
        let applying: Vec<&LeapRule> = self.leap.iter().filter(|rule| rule.applies(k)).collect();
        let leap_year = !applying.is_empty();
        let mut periods = Vec::new();
        for month in &self.months {
            periods.push((
                month.code.as_str(),
                month.name.as_deref(),
                false,
                i64::from(month.days),
            ));
            for intercalary in &self.intercalary {
                if intercalary.after_month == month.code && (leap_year || !intercalary.leap) {
                    periods.push((
                        intercalary.code.as_str(),
                        intercalary.name.as_deref(),
                        true,
                        i64::from(intercalary.days),
                    ));
                }
            }
        }
        for rule in applying {
            let target = match &rule.after_month {
                Some(code) => periods.iter().position(|period| period.0 == code),
                None => periods.iter().rposition(|period| !period.2),
            };
            if let Some(index) = target {
                periods[index].3 += i64::from(rule.add_days);
            }
        }
        let mut start = 0;
        let periods = periods
            .into_iter()
            .map(|(code, name, intercalary, days)| {
                let period = Period {
                    name: name.unwrap_or(code),
                    intercalary,
                    start,
                    days,
                };
                start += days;
                period
            })
            .collect();
        Year {
            periods,
            length: start,
        }
    }

    /// `t = Y + (D × 1440) ÷ (L × 1440)`.
    #[allow(clippy::cast_precision_loss)] // Every operand is far below 2^53.
    fn cycle_value(year: i64, day: i64, length: i64) -> f64 {
        year as f64 + ((day * MINUTES_PER_DAY) as f64) / ((length * MINUTES_PER_DAY) as f64)
    }

    /// The linear calendar of the years.
    fn year_calendar(&self) -> Calendar {
        Calendar {
            model: "linear".to_string(),
            year_zero: self.year_zero,
            epoch: self.epoch,
            format_positive: self.format_positive.clone(),
            format_negative: self.format_negative.clone(),
            format_zero: self.format_zero.clone(),
            ..Calendar::default()
        }
    }

    /// The candidate axis years of a year display: one, or two under
    /// `year_zero: unknown`.
    #[allow(clippy::cast_possible_truncation)] // Year starts are whole.
    fn cycle_years(&self, display: &str) -> Result<Vec<i64>, CalendarError> {
        Ok(match self.year_calendar().parse_linear(false, display)? {
            TimeValue::Range {
                min: Some(min),
                max: Some(max),
                ..
            } => vec![min as i64, max as i64],
            TimeValue::Exact { t, .. } | TimeValue::Approx { t, .. } => vec![t as i64],
            _ => return Err(CalendarError::Syntax),
        })
    }

    pub(super) fn parse_cycle(&self, body: &str) -> Result<TimeValue, CalendarError> {
        let day_template = self.format_day.as_deref().unwrap_or("{d}. {month} {year}");
        let month_template = self.format_month.as_deref().unwrap_or("{month} {year}");
        let intercalary_template = self
            .format_intercalary
            .as_deref()
            .unwrap_or("{name} {year}");
        let intercalary_day_template = self
            .format_intercalary_day
            .as_deref()
            .unwrap_or("{d}. {name} {year}");
        let month_names: Vec<&str> = self
            .months
            .iter()
            .map(|month| month.name.as_deref().unwrap_or(&month.code))
            .collect();
        let intercalary_names: Vec<&str> = self
            .intercalary
            .iter()
            .map(|period| period.name.as_deref().unwrap_or(&period.code))
            .collect();
        // (template, names, intercalary, with a day)
        let attempts = [
            (day_template, &month_names, false, true),
            (intercalary_day_template, &intercalary_names, true, true),
            (month_template, &month_names, false, false),
            (intercalary_template, &intercalary_names, true, false),
        ];
        for (template, names, intercalary, with_day) in attempts {
            for name in names {
                let Some((day, year)) = match_template(template, name, body) else {
                    continue;
                };
                return self.cycle_date(
                    name,
                    intercalary,
                    with_day.then_some(day).flatten(),
                    &year,
                );
            }
        }
        let years = self.cycle_years(body)?;
        Self::cycle_result(&years, Precision::A, |year| {
            Ok(Self::cycle_value(year, 0, 1))
        })
    }

    fn cycle_date(
        &self,
        name: &str,
        intercalary: bool,
        day: Option<i64>,
        year_display: &str,
    ) -> Result<TimeValue, CalendarError> {
        let years = self.cycle_years(year_display)?;
        let mut precision = Precision::D;
        let result = Self::cycle_result(&years, Precision::D, |year| {
            let concrete = self.cycle_year(year);
            let period = concrete
                .periods
                .iter()
                .find(|period| period.intercalary == intercalary && period.name == name)
                .ok_or(CalendarError::Range)?;
            let index = match day {
                Some(day) if (1..=period.days).contains(&day) => period.start + day - 1,
                Some(_) => return Err(CalendarError::Range),
                None => {
                    if !(intercalary && period.days == 1) {
                        precision = Precision::Month;
                    }
                    period.start
                }
            };
            Ok(Self::cycle_value(year, index, concrete.length))
        })?;
        Ok(match result {
            TimeValue::Exact { t, calendar, .. } => TimeValue::Exact {
                t,
                precision: Some(precision),
                calendar,
            },
            TimeValue::Range {
                min,
                max,
                sort,
                approx,
                calendar,
                ..
            } => TimeValue::Range {
                min,
                max,
                sort,
                approx,
                precision: Some(precision),
                calendar,
            },
            other => other,
        })
    }

    /// One date per candidate year: exact for one year, a range for two.
    fn cycle_result(
        years: &[i64],
        precision: Precision,
        mut date: impl FnMut(i64) -> Result<f64, CalendarError>,
    ) -> Result<TimeValue, CalendarError> {
        let values = years
            .iter()
            .map(|year| date(*year))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(match values.as_slice() {
            [t] => TimeValue::Exact {
                t: *t,
                precision: Some(precision),
                calendar: None,
            },
            [min, max] => TimeValue::Range {
                min: Some(*min),
                max: Some(*max),
                sort: None,
                approx: false,
                precision: Some(precision),
                calendar: None,
            },
            _ => return Err(CalendarError::Syntax),
        })
    }

    /// The year, its periods and the day index containing `t` (A.2.3).
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    fn cycle_locate(&self, t: f64) -> Option<(i64, Year<'_>, i64)> {
        if !t.is_finite() || t.abs() > 1e15 {
            return None;
        }
        let mut year = t.floor() as i64;
        let mut concrete = self.cycle_year(year);
        let minutes = (concrete.length * MINUTES_PER_DAY) as f64;
        let mut n = ((t - year as f64) * minutes).round() as i64;
        // A year without days never rolls over (C56).
        if concrete.length > 0 && n >= concrete.length * MINUTES_PER_DAY {
            year += 1;
            concrete = self.cycle_year(year);
            n = 0;
        }
        Some((year, concrete, n.div_euclid(MINUTES_PER_DAY)))
    }

    pub(super) fn format_cycle(&self, t: f64, precision: Precision) -> Option<String> {
        if precision == Precision::A {
            return self.format_linear(t, Precision::A);
        }
        if !matches!(precision, Precision::Month | Precision::D) {
            return None;
        }
        let (year, concrete, day) = self.cycle_locate(t)?;
        #[allow(clippy::cast_precision_loss)]
        let year_display = self.format_linear(year as f64, Precision::A)?;
        let period = concrete
            .periods
            .iter()
            .find(|period| period.start <= day && day < period.start + period.days)?;
        let template = match (precision, period.intercalary) {
            (Precision::Month, false) => self.format_month.as_deref().unwrap_or("{month} {year}"),
            (Precision::Month, true) => self
                .format_intercalary
                .as_deref()
                .unwrap_or("{name} {year}"),
            (_, false) => self.format_day.as_deref().unwrap_or("{d}. {month} {year}"),
            (_, true) if period.days == 1 => self
                .format_intercalary
                .as_deref()
                .unwrap_or("{name} {year}"),
            (_, true) => self
                .format_intercalary_day
                .as_deref()
                .unwrap_or("{d}. {name} {year}"),
        };
        Some(
            template
                .replace("{d}", &(day - period.start + 1).to_string())
                .replace("{month}", period.name)
                .replace("{name}", period.name)
                .replace("{year}", &year_display),
        )
    }

    /// The start of the next unit (A.2.5); `None` when `t` cannot be
    /// located.
    pub(super) fn cycle_next_start(&self, t: f64, precision: Precision) -> Option<f64> {
        let (year, concrete, day) = self.cycle_locate(t)?;
        let next_year = || Self::cycle_value(year + 1, 0, 1);
        let next_day = match precision {
            Precision::A => return Some(next_year()),
            // A day in no period steps one day (C56).
            Precision::Month => concrete
                .periods
                .iter()
                .find(|period| period.start <= day && day < period.start + period.days)
                .map_or(day + 1, |period| period.start + period.days),
            Precision::D => day + 1,
            Precision::H | Precision::Min | Precision::S | Precision::Unknown => return None,
        };
        Some(if next_day >= concrete.length {
            next_year()
        } else {
            Self::cycle_value(year, next_day, concrete.length)
        })
    }

    /// `days_per_year` differs from the length of a common year (the rule
    /// layer's `calendar.daysPerYear`).
    #[must_use]
    pub fn cycle_days_per_year_mismatch(&self) -> Option<(u32, i64)> {
        let declared = self.days_per_year?;
        // A common year: the first non-leap year after the epoch.
        #[allow(clippy::cast_possible_truncation)]
        let epoch = self.epoch as i64;
        let common = (1..=400)
            .map(|k| epoch + k)
            .find(|year| !self.leap.iter().any(|rule| rule.applies(year - epoch)))?;
        let length = self.cycle_year(common).length;
        (i64::from(declared) != length).then_some((declared, length))
    }

    /// The `after_month` codes that name no period (`code.unknown`), with
    /// their item paths: an intercalary period follows a month, and a leap
    /// rule lengthens a month or an intercalary period (A.2.5).
    #[must_use]
    pub fn cycle_unknown_period_codes(&self) -> Vec<(String, String)> {
        let month = |code: &str| self.months.iter().any(|month| month.code == code);
        let mut unknown = Vec::new();
        for (index, intercalary) in self.intercalary.iter().enumerate() {
            if !month(&intercalary.after_month) {
                unknown.push((
                    format!("intercalary[{index}].after_month"),
                    intercalary.after_month.clone(),
                ));
            }
        }
        for (index, rule) in self.leap.iter().enumerate() {
            let Some(code) = &rule.after_month else {
                continue;
            };
            let intercalary = self.intercalary.iter().any(|period| &period.code == code);
            if !month(code) && !intercalary {
                unknown.push((format!("leap[{index}].after_month"), code.clone()));
            }
        }
        unknown
    }
}

/// Matches `body` against a template with one name substituted; the day
/// (if the template has `{d}`) and the year text.
pub(super) fn match_template(
    template: &str,
    name: &str,
    body: &str,
) -> Option<(Option<i64>, String)> {
    let mut pattern = String::from("^");
    let mut rest = template;
    let mut has_day = false;
    while let Some(open) = rest.find('{') {
        pattern.push_str(&regex::escape(&rest[..open]));
        let Some(close) = rest[open..].find('}') else {
            break;
        };
        match &rest[open + 1..open + close] {
            "d" => {
                pattern.push_str("(?P<d>[0-9]+)");
                has_day = true;
            }
            "month" | "name" => pattern.push_str(&regex::escape(name)),
            "year" => pattern.push_str("(?P<year>.+)"),
            other => pattern.push_str(&regex::escape(&format!("{{{other}}}"))),
        }
        rest = &rest[open + close + 1..];
    }
    pattern.push_str(&regex::escape(rest));
    pattern.push('$');
    let captures = Regex::new(&pattern).ok()?.captures(body)?;
    let year = captures.name("year")?.as_str().to_string();
    let day = if has_day {
        Some(captures.name("d")?.as_str().parse::<i64>().ok()?)
    } else {
        None
    };
    Some((day, year))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worldbuilding::time::YearZero;

    #[test]
    fn the_gregorian_leap_rule() {
        let rule = LeapRule {
            every: 4,
            except_every: Some(100),
            unless_every: Some(400),
            ..LeapRule::default()
        };
        assert!(rule.applies(280));
        assert!(!rule.applies(281));
        assert!(!rule.applies(300));
        assert!(rule.applies(400));
        assert!(!rule.applies(-3));
        assert!(rule.applies(-4));
    }

    #[test]
    fn templates_match_names_days_and_years() {
        assert_eq!(
            match_template("{d}. {month} {year}", "Saatmond", "15. Saatmond 280 n. A."),
            Some((Some(15), "280 n. A.".to_string()))
        );
        assert_eq!(
            match_template("{month} {year}", "Saat", "Saatmond 280"),
            None
        );
    }

    #[test]
    fn a_mismatching_days_per_year_is_found() {
        let calendar = Calendar {
            model: "cycle".to_string(),
            days_per_year: Some(366),
            months: vec![Month {
                code: "m".to_string(),
                name: None,
                days: 365,
            }],
            year_zero: Some(YearZero::Yes),
            ..Calendar::default()
        };
        assert_eq!(calendar.cycle_days_per_year_mismatch(), Some((366, 365)));
    }

    #[test]
    fn after_month_codes_must_name_a_period() {
        let month = |code: &str| Month {
            code: code.to_string(),
            name: None,
            days: 30,
        };
        let festival = |code: &str, after: &str| Intercalary {
            code: code.to_string(),
            name: None,
            after_month: after.to_string(),
            days: 1,
            leap: false,
        };
        let rule = |after: Option<&str>| LeapRule {
            every: 4,
            after_month: after.map(str::to_string),
            ..LeapRule::default()
        };
        let calendar = Calendar {
            model: "cycle".to_string(),
            months: vec![month("m1"), month("m2")],
            intercalary: vec![
                festival("f1", "m1"),
                // An intercalary period follows a month, not another festival.
                festival("f2", "f1"),
                festival("f3", "m9"),
            ],
            leap: vec![
                rule(None),
                rule(Some("m2")),
                rule(Some("f1")),
                rule(Some("x")),
            ],
            ..Calendar::default()
        };
        assert_eq!(
            calendar.cycle_unknown_period_codes(),
            vec![
                ("intercalary[1].after_month".to_string(), "f1".to_string()),
                ("intercalary[2].after_month".to_string(), "m9".to_string()),
                ("leap[3].after_month".to_string(), "x".to_string()),
            ]
        );
    }
}
