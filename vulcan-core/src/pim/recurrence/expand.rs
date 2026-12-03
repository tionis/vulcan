//! Expansion of one RRULE into civil date-times (RFC 5545 §3.3.10).
//!
//! Each frequency period (a year, month, week, day, hour, minute or second)
//! produces a candidate set: the days of the period filtered by the `BYxxx`
//! parts on dates, combined with the times allowed by the `BYxxx` parts on
//! times, then narrowed by `BYSETPOS`. Filtering every day of a period by
//! the rule's sets gives exactly the expand/limit table of §3.3.10. When no
//! day-level part is given, the day comes from `DTSTART`, as the RFC requires.

use jiff::civil::{Date, DateTime, Time, Weekday};
use jiff::Span;

use super::rule::{Frequency, Rule, WeekdayNum};

/// Periods examined before an expansion gives up on a rule that never matches.
const MAX_PERIODS: u64 = 2_000_000;

/// Why an expansion stopped before the rule was exhausted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Truncation {
    /// The occurrence limit was reached.
    Limit,
    /// Too many periods passed; the rule rarely or never matches.
    Iterations,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expansion {
    /// Occurrences in ascending order, starting with `DTSTART` itself.
    pub occurrences: Vec<DateTime>,
    pub truncated: Option<Truncation>,
}

/// Bounds for one expansion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bounds {
    /// The rule's `UNTIL`, already converted to `DTSTART`'s civil time line (inclusive).
    pub until: Option<DateTime>,
    /// Stop after this civil date-time (inclusive); `None` means no end beyond `UNTIL`/`COUNT`.
    pub window_end: Option<DateTime>,
    /// Maximum number of occurrences to produce.
    pub limit: usize,
}

/// Expand `rule` from `start`. `DTSTART` always counts as the first
/// occurrence, as RFC 5545 requires, even when it does not match the rule.
#[must_use]
pub fn expand(rule: &Rule, start: DateTime, bounds: Bounds) -> Expansion {
    Expander::new(rule, start).run(bounds, true)
}

/// Expand `rule` from `start` as rrule.js does: `DTSTART` anchors the
/// series but is an occurrence only when the rule matches it, and `COUNT`
/// counts matching occurrences. `TaskNotes` expands its recurrences so.
#[must_use]
pub fn expand_matching(rule: &Rule, start: DateTime, bounds: Bounds) -> Expansion {
    Expander::new(rule, start).run(bounds, false)
}

/// The rule with `DTSTART`-derived defaults filled in.
struct Expander<'a> {
    rule: &'a Rule,
    start: DateTime,
    by_month: Vec<i8>,
    by_month_day: Vec<i8>,
    by_day: Vec<WeekdayNum>,
}

impl<'a> Expander<'a> {
    fn new(rule: &'a Rule, start: DateTime) -> Self {
        let mut by_month = rule.by_month.clone();
        let mut by_month_day = rule.by_month_day.clone();
        let mut by_day = rule.by_day.clone();
        let no_day_parts = rule.by_week_no.is_empty()
            && rule.by_year_day.is_empty()
            && rule.by_month_day.is_empty()
            && rule.by_day.is_empty();
        if no_day_parts {
            match rule.frequency {
                Frequency::Yearly => {
                    if by_month.is_empty() {
                        by_month.push(start.month());
                    }
                    by_month_day.push(start.day());
                }
                Frequency::Monthly => by_month_day.push(start.day()),
                Frequency::Weekly => by_day.push(WeekdayNum {
                    ordinal: None,
                    weekday: start.weekday(),
                }),
                _ => {}
            }
        }
        Self {
            rule,
            start,
            by_month,
            by_month_day,
            by_day,
        }
    }

    fn run(&self, bounds: Bounds, start_counts: bool) -> Expansion {
        let mut occurrences = if start_counts {
            vec![self.start]
        } else {
            Vec::new()
        };
        let stop = |candidate: DateTime| {
            bounds.until.is_some_and(|until| candidate > until)
                || bounds.window_end.is_some_and(|end| candidate > end)
        };
        if stop(self.start) {
            return Expansion {
                occurrences: Vec::new(),
                truncated: None,
            };
        }
        let count = self.rule.count.map(|count| count as usize);
        if start_counts && (count == Some(1) || bounds.limit <= 1) {
            let truncated = (bounds.limit <= 1 && count != Some(1)).then_some(Truncation::Limit);
            return Expansion {
                occurrences,
                truncated,
            };
        }
        let mut period: i64 = 0;
        let mut examined: u64 = 0;
        loop {
            examined += 1;
            if examined > MAX_PERIODS {
                return Expansion {
                    occurrences,
                    truncated: Some(Truncation::Iterations),
                };
            }
            let Some(earliest) = self.period_earliest(period) else {
                break;
            };
            if bounds.until.is_some_and(|until| earliest > until)
                || bounds
                    .window_end
                    .is_some_and(|end| earliest > end.saturating_add(Span::new().days(7)))
            {
                break;
            }
            let (candidates, skip) = self.period_candidates(period);
            for candidate in candidates {
                let seen = match occurrences.last() {
                    Some(last) => candidate <= *last,
                    None => candidate < self.start,
                };
                if seen {
                    continue;
                }
                if stop(candidate) {
                    return Expansion {
                        occurrences,
                        truncated: None,
                    };
                }
                occurrences.push(candidate);
                if count.is_some_and(|count| occurrences.len() >= count) {
                    return Expansion {
                        occurrences,
                        truncated: None,
                    };
                }
                if occurrences.len() >= bounds.limit {
                    return Expansion {
                        occurrences,
                        truncated: Some(Truncation::Limit),
                    };
                }
            }
            period += skip.max(1);
        }
        Expansion {
            occurrences,
            truncated: None,
        }
    }

    fn interval(&self) -> i64 {
        i64::from(self.rule.interval)
    }

    /// The earliest civil date-time a period can contain, or `None` past the
    /// supported calendar range.
    fn period_earliest(&self, period: i64) -> Option<DateTime> {
        let steps = period.checked_mul(self.interval())?;
        let earliest = match self.rule.frequency {
            Frequency::Yearly => {
                let year = i64::from(self.start.year()) + steps;
                // Week-numbered years may start in the last days of the previous year.
                let first = Date::new(i16::try_from(year).ok()?, 1, 1).ok()?;
                first.checked_sub(Span::new().days(7)).unwrap_or(first)
            }
            Frequency::Monthly => {
                let (year, month) = self.month_of(steps)?;
                Date::new(year, month, 1).ok()?
            }
            Frequency::Weekly => self.week_start(steps)?,
            Frequency::Daily => self
                .start
                .date()
                .checked_add(Span::new().days(steps))
                .ok()?,
            Frequency::Hourly | Frequency::Minutely | Frequency::Secondly => {
                return self.sub_daily_period(steps);
            }
        };
        Some(earliest.to_datetime(Time::midnight()))
    }

    fn month_of(&self, steps: i64) -> Option<(i16, i8)> {
        let index = i64::from(self.start.year()) * 12 + i64::from(self.start.month()) - 1 + steps;
        let year = i16::try_from(index.div_euclid(12)).ok()?;
        let month = i8::try_from(index.rem_euclid(12) + 1).ok()?;
        Some((year, month))
    }

    fn week_start(&self, steps: i64) -> Option<Date> {
        let date = self.start.date();
        let back = days_from(self.rule.week_start, date.weekday());
        date.checked_sub(Span::new().days(back))
            .ok()?
            .checked_add(Span::new().days(steps.checked_mul(7)?))
            .ok()
    }

    /// The period's date-time for HOURLY, MINUTELY and SECONDLY rules, in civil arithmetic.
    fn sub_daily_period(&self, steps: i64) -> Option<DateTime> {
        let truncated = match self.rule.frequency {
            Frequency::Hourly => self
                .start
                .date()
                .to_datetime(Time::new(self.start.hour(), 0, 0, 0).ok()?),
            Frequency::Minutely => self
                .start
                .date()
                .to_datetime(Time::new(self.start.hour(), self.start.minute(), 0, 0).ok()?),
            _ => self.start.date().to_datetime(
                Time::new(
                    self.start.hour(),
                    self.start.minute(),
                    self.start.second(),
                    0,
                )
                .ok()?,
            ),
        };
        let span = match self.rule.frequency {
            Frequency::Hourly => Span::new().try_hours(steps).ok()?,
            Frequency::Minutely => Span::new().try_minutes(steps).ok()?,
            _ => Span::new().try_seconds(steps).ok()?,
        };
        truncated.checked_add(span).ok()
    }

    /// The candidates of one period, sorted, and how many periods to advance.
    fn period_candidates(&self, period: i64) -> (Vec<DateTime>, i64) {
        let Some(steps) = period.checked_mul(self.interval()) else {
            return (Vec::new(), 1);
        };
        match self.rule.frequency {
            Frequency::Hourly | Frequency::Minutely | Frequency::Secondly => {
                self.sub_daily_candidates(steps)
            }
            _ => {
                let dates = self.period_dates(steps);
                let times = self.day_times();
                let mut candidates = Vec::with_capacity(dates.len() * times.len());
                for date in dates {
                    for time in &times {
                        candidates.push(date.to_datetime(*time));
                    }
                }
                (self.apply_set_pos(candidates), 1)
            }
        }
    }

    fn sub_daily_candidates(&self, steps: i64) -> (Vec<DateTime>, i64) {
        let Some(moment) = self.sub_daily_period(steps) else {
            return (Vec::new(), 1);
        };
        let unit_seconds: i64 = match self.rule.frequency {
            Frequency::Hourly => 3600,
            Frequency::Minutely => 60,
            _ => 1,
        };
        let skip_to = |boundary: DateTime| -> i64 {
            let remaining = boundary
                .since((jiff::Unit::Second, moment))
                .map_or(0, |span| span.get_seconds())
                .max(0);
            let per_period = unit_seconds * self.interval();
            (remaining + per_period - 1) / per_period
        };
        if !self.date_matches(moment.date(), None) {
            let next_day = moment
                .date()
                .tomorrow()
                .map_or(moment, |date| date.to_datetime(Time::midnight()));
            return (Vec::new(), skip_to(next_day));
        }
        if !contains_or_empty(&self.rule.by_hour, moment.hour()) {
            let next_hour = moment
                .date()
                .to_datetime(Time::new(moment.hour(), 0, 0, 0).unwrap_or(Time::midnight()))
                .checked_add(Span::new().hours(1))
                .unwrap_or(moment);
            return (Vec::new(), skip_to(next_hour));
        }
        let mut times = Vec::new();
        match self.rule.frequency {
            Frequency::Hourly => {
                for minute in values_or(&self.rule.by_minute, self.start.minute()) {
                    for second in values_or(&self.rule.by_second, self.start.second()) {
                        times.push((moment.hour(), minute, second));
                    }
                }
            }
            Frequency::Minutely => {
                if contains_or_empty(&self.rule.by_minute, moment.minute()) {
                    for second in values_or(&self.rule.by_second, self.start.second()) {
                        times.push((moment.hour(), moment.minute(), second));
                    }
                }
            }
            _ => {
                if contains_or_empty(&self.rule.by_minute, moment.minute())
                    && contains_or_empty(&self.rule.by_second, moment.second())
                {
                    times.push((moment.hour(), moment.minute(), moment.second()));
                }
            }
        }
        let mut candidates: Vec<DateTime> = times
            .into_iter()
            .filter_map(|(hour, minute, second)| Time::new(hour, minute, second, 0).ok())
            .map(|time| moment.date().to_datetime(time))
            .collect();
        candidates.sort();
        (self.apply_set_pos(candidates), 1)
    }

    /// Times for YEARLY to DAILY rules: BYHOUR × BYMINUTE × BYSECOND, each
    /// defaulting to `DTSTART`'s value.
    fn day_times(&self) -> Vec<Time> {
        let mut times = Vec::new();
        for hour in values_or(&self.rule.by_hour, self.start.hour()) {
            for minute in values_or(&self.rule.by_minute, self.start.minute()) {
                for second in values_or(&self.rule.by_second, self.start.second()) {
                    if let Ok(time) = Time::new(hour, minute, second, 0) {
                        times.push(time);
                    }
                }
            }
        }
        times.sort();
        times.dedup();
        times
    }

    /// The days of one YEARLY, MONTHLY, WEEKLY or DAILY period that match the rule.
    fn period_dates(&self, steps: i64) -> Vec<Date> {
        let days: Vec<Date> = match self.rule.frequency {
            Frequency::Yearly => {
                let Some(year) = i16::try_from(i64::from(self.start.year()) + steps).ok() else {
                    return Vec::new();
                };
                if self.rule.by_week_no.is_empty() {
                    days_between(Date::new(year, 1, 1).ok(), Date::new(year, 12, 31).ok())
                } else {
                    self.week_numbered_days(year)
                }
            }
            Frequency::Monthly => {
                let Some((year, month)) = self.month_of(steps) else {
                    return Vec::new();
                };
                let first = Date::new(year, month, 1).ok();
                days_between(first, first.map(Date::last_of_month))
            }
            Frequency::Weekly => {
                let first = self.week_start(steps);
                days_between(
                    first,
                    first.and_then(|first| first.checked_add(Span::new().days(6)).ok()),
                )
            }
            _ => self
                .start
                .date()
                .checked_add(Span::new().days(steps))
                .ok()
                .into_iter()
                .collect(),
        };
        let year_context = match self.rule.frequency {
            Frequency::Yearly => i16::try_from(i64::from(self.start.year()) + steps).ok(),
            _ => None,
        };
        days.into_iter()
            .filter(|date| self.date_matches(*date, year_context))
            .collect()
    }

    /// The days of the requested weeks of `year`, where week 1 is the first
    /// week (starting on WKST) with at least four days in the year.
    fn week_numbered_days(&self, year: i16) -> Vec<Date> {
        let (Some(first_week), Some(next_first_week)) = (
            week_one_start(year, self.rule.week_start),
            year.checked_add(1)
                .and_then(|next| week_one_start(next, self.rule.week_start)),
        ) else {
            return Vec::new();
        };
        let Ok(span) = first_week.until((jiff::Unit::Day, next_first_week)) else {
            return Vec::new();
        };
        let weeks = i64::from(span.get_days()) / 7;
        let mut days = Vec::new();
        for &number in &self.rule.by_week_no {
            let number = i64::from(number);
            let index = if number > 0 {
                number
            } else {
                weeks + 1 + number
            };
            if index < 1 || index > weeks {
                continue;
            }
            let Ok(week) = first_week.checked_add(Span::new().days((index - 1) * 7)) else {
                continue;
            };
            for offset in 0..7 {
                if let Ok(day) = week.checked_add(Span::new().days(offset)) {
                    days.push(day);
                }
            }
        }
        days.sort();
        days.dedup();
        days
    }

    /// Whether a day passes the date-level parts. `year_context` is the period
    /// year of a YEARLY rule, for `BYDAY` ordinals counted within the year.
    fn date_matches(&self, date: Date, year_context: Option<i16>) -> bool {
        if !contains_or_empty(&self.by_month, date.month()) {
            return false;
        }
        if !self.rule.by_year_day.is_empty() {
            let day = date.day_of_year();
            let length = date.days_in_year();
            if !self
                .rule
                .by_year_day
                .iter()
                .any(|&wanted| ordinal_matches(wanted, day, length))
            {
                return false;
            }
        }
        if !self.by_month_day.is_empty() {
            let day = i16::from(date.day());
            let length = i16::from(date.days_in_month());
            if !self
                .by_month_day
                .iter()
                .any(|&wanted| ordinal_matches(i16::from(wanted), day, length))
            {
                return false;
            }
        }
        self.by_day.is_empty()
            || self
                .by_day
                .iter()
                .any(|day| self.weekday_matches(*day, date, year_context))
    }

    fn weekday_matches(&self, wanted: WeekdayNum, date: Date, year_context: Option<i16>) -> bool {
        if date.weekday() != wanted.weekday {
            return false;
        }
        let Some(ordinal) = wanted.ordinal else {
            return true;
        };
        let within_month = self.rule.frequency == Frequency::Monthly || !self.by_month.is_empty();
        let (position, length) = if within_month {
            (i16::from(date.day()), i16::from(date.days_in_month()))
        } else {
            if year_context.is_some_and(|year| year != date.year()) {
                return false;
            }
            (date.day_of_year(), date.days_in_year())
        };
        let nth = if ordinal > 0 {
            (position - 1) / 7 + 1
        } else {
            -((length - position) / 7 + 1)
        };
        nth == ordinal
    }

    fn apply_set_pos(&self, candidates: Vec<DateTime>) -> Vec<DateTime> {
        if self.rule.by_set_pos.is_empty() || candidates.is_empty() {
            return candidates;
        }
        let length = candidates.len();
        let mut selected: Vec<DateTime> = self
            .rule
            .by_set_pos
            .iter()
            .filter_map(|&position| {
                let index = if position > 0 {
                    usize::try_from(position - 1).ok()?
                } else {
                    length.checked_sub(usize::try_from(-position).ok()?)?
                };
                candidates.get(index).copied()
            })
            .collect();
        selected.sort();
        selected.dedup();
        selected
    }
}

/// Days from `week_start` forward to `weekday` (0 to 6).
fn days_from(week_start: Weekday, weekday: Weekday) -> i64 {
    i64::from((weekday.to_monday_zero_offset() - week_start.to_monday_zero_offset()).rem_euclid(7))
}

/// The first day of week 1 of `year`: the WKST day on or before January 4th.
fn week_one_start(year: i16, week_start: Weekday) -> Option<Date> {
    let january_fourth = Date::new(year, 1, 4).ok()?;
    january_fourth
        .checked_sub(Span::new().days(days_from(week_start, january_fourth.weekday())))
        .ok()
}

fn days_between(first: Option<Date>, last: Option<Date>) -> Vec<Date> {
    let (Some(first), Some(last)) = (first, last) else {
        return Vec::new();
    };
    first
        .series(Span::new().days(1))
        .take_while(|day| *day <= last)
        .collect()
}

/// Whether 1-based `position` in a range of `length` matches a positive or
/// negative ordinal.
fn ordinal_matches(wanted: i16, position: i16, length: i16) -> bool {
    if wanted > 0 {
        wanted == position
    } else {
        length + 1 + wanted == position
    }
}

fn contains_or_empty(values: &[i8], value: i8) -> bool {
    values.is_empty() || values.contains(&value)
}

fn values_or(values: &[i8], default: i8) -> Vec<i8> {
    let mut values: Vec<i8> = if values.is_empty() {
        vec![default]
    } else {
        values.iter().copied().filter(|value| *value < 60).collect()
    };
    values.sort_unstable();
    values
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::datetime;

    fn run(rule: &str, start: DateTime, limit: usize) -> Vec<String> {
        let rule = Rule::parse(rule).unwrap();
        expand(
            &rule,
            start,
            Bounds {
                until: None,
                window_end: None,
                limit,
            },
        )
        .occurrences
        .iter()
        .map(|occurrence| occurrence.strftime("%Y-%m-%d %H:%M:%S").to_string())
        .collect()
    }

    #[test]
    fn daily_with_count() {
        assert_eq!(
            run(
                "FREQ=DAILY;COUNT=3",
                datetime(2026, 12, 30, 9, 0, 0, 0),
                100
            ),
            [
                "2026-12-30 09:00:00",
                "2026-12-31 09:00:00",
                "2027-01-01 09:00:00"
            ]
        );
    }

    /// rrule.js: an unmatched `DTSTART` is no occurrence and does not use
    /// up `COUNT`; a matched one is the first.
    #[test]
    fn matching_mode_counts_only_matching_occurrences() {
        let matching = |rule: &str, start: DateTime| -> Vec<String> {
            expand_matching(
                &Rule::parse(rule).unwrap(),
                start,
                Bounds {
                    until: None,
                    window_end: None,
                    limit: 100,
                },
            )
            .occurrences
            .iter()
            .map(|occurrence| occurrence.strftime("%Y-%m-%d").to_string())
            .collect()
        };
        // 2026-03-07 is a Saturday.
        assert_eq!(
            matching(
                "FREQ=WEEKLY;BYDAY=MO;COUNT=2",
                datetime(2026, 3, 7, 0, 0, 0, 0)
            ),
            ["2026-03-09", "2026-03-16"]
        );
        assert_eq!(
            matching(
                "FREQ=WEEKLY;BYDAY=SA;COUNT=2",
                datetime(2026, 3, 7, 0, 0, 0, 0)
            ),
            ["2026-03-07", "2026-03-14"]
        );
        assert_eq!(
            matching("FREQ=DAILY;COUNT=1", datetime(2026, 3, 7, 9, 0, 0, 0)),
            ["2026-03-07"]
        );
    }

    #[test]
    fn dtstart_counts_even_when_it_does_not_match() {
        // 2026-12-01 is a Tuesday; the rule wants Mondays.
        assert_eq!(
            run(
                "FREQ=WEEKLY;BYDAY=MO;COUNT=3",
                datetime(2026, 12, 1, 8, 0, 0, 0),
                100
            ),
            [
                "2026-12-01 08:00:00",
                "2026-12-07 08:00:00",
                "2026-12-14 08:00:00"
            ]
        );
    }

    #[test]
    fn monthly_skips_invalid_days() {
        assert_eq!(
            run(
                "FREQ=MONTHLY;COUNT=4",
                datetime(2026, 1, 31, 0, 0, 0, 0),
                100
            ),
            [
                "2026-01-31 00:00:00",
                "2026-03-31 00:00:00",
                "2026-05-31 00:00:00",
                "2026-07-31 00:00:00"
            ]
        );
    }

    #[test]
    fn yearly_leap_day() {
        assert_eq!(
            run(
                "FREQ=YEARLY;COUNT=3",
                datetime(2024, 2, 29, 0, 0, 0, 0),
                100
            ),
            [
                "2024-02-29 00:00:00",
                "2028-02-29 00:00:00",
                "2032-02-29 00:00:00"
            ]
        );
    }

    #[test]
    fn last_weekday_of_month_with_set_pos() {
        assert_eq!(
            run(
                "FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1;COUNT=3",
                datetime(2026, 11, 30, 17, 0, 0, 0),
                100
            ),
            [
                "2026-11-30 17:00:00",
                "2026-12-31 17:00:00",
                "2027-01-29 17:00:00"
            ]
        );
    }

    #[test]
    fn hourly_with_limits() {
        assert_eq!(
            run(
                "FREQ=HOURLY;INTERVAL=5;BYHOUR=9,14;COUNT=4",
                datetime(2026, 12, 1, 9, 30, 0, 0),
                100
            ),
            [
                "2026-12-01 09:30:00",
                "2026-12-01 14:30:00",
                "2026-12-06 09:30:00",
                "2026-12-06 14:30:00"
            ]
        );
    }

    #[test]
    fn minutely_skips_unmatched_days_quickly() {
        let occurrences = run(
            "FREQ=MINUTELY;BYMONTH=12;BYMONTHDAY=24;BYHOUR=18;BYMINUTE=0,30;COUNT=3",
            datetime(2026, 1, 1, 0, 0, 0, 0),
            100,
        );
        assert_eq!(
            occurrences,
            [
                "2026-01-01 00:00:00",
                "2026-12-24 18:00:00",
                "2026-12-24 18:30:00"
            ]
        );
    }

    #[test]
    fn never_matching_rule_is_truncated() {
        let rule = Rule::parse("FREQ=YEARLY;BYMONTH=2;BYMONTHDAY=30").unwrap();
        let expansion = expand(
            &rule,
            datetime(2026, 1, 1, 0, 0, 0, 0),
            Bounds {
                until: None,
                window_end: None,
                limit: 10,
            },
        );
        assert_eq!(expansion.occurrences.len(), 1);
        // Years run out before the period budget does.
        assert_eq!(expansion.truncated, None);
    }

    #[test]
    fn until_and_window_bound_the_expansion() {
        let rule = Rule::parse("FREQ=DAILY").unwrap();
        let start = datetime(2026, 12, 1, 9, 0, 0, 0);
        let expansion = expand(
            &rule,
            start,
            Bounds {
                until: Some(datetime(2026, 12, 3, 9, 0, 0, 0)),
                window_end: None,
                limit: 100,
            },
        );
        assert_eq!(expansion.occurrences.len(), 3);
        let expansion = expand(
            &rule,
            start,
            Bounds {
                until: None,
                window_end: Some(datetime(2026, 12, 2, 0, 0, 0, 0)),
                limit: 100,
            },
        );
        assert_eq!(expansion.occurrences.len(), 1);
        let limited = expand(
            &rule,
            start,
            Bounds {
                until: None,
                window_end: None,
                limit: 5,
            },
        );
        assert_eq!(limited.occurrences.len(), 5);
        assert_eq!(limited.truncated, Some(Truncation::Limit));
    }

    #[test]
    fn week_numbers_follow_wkst() {
        // Week 1 of 2026 began on 2025-12-29, so the next is 2027-01-04; 2026 has 53 weeks.
        assert_eq!(
            run(
                "FREQ=YEARLY;BYWEEKNO=1;BYDAY=MO;COUNT=3",
                datetime(2026, 1, 1, 0, 0, 0, 0),
                100
            ),
            [
                "2026-01-01 00:00:00",
                "2027-01-04 00:00:00",
                "2028-01-03 00:00:00"
            ]
        );
        assert_eq!(
            run(
                "FREQ=YEARLY;BYWEEKNO=53;BYDAY=TH;COUNT=2",
                datetime(2026, 1, 1, 0, 0, 0, 0),
                100
            ),
            ["2026-01-01 00:00:00", "2026-12-31 00:00:00"]
        );
    }
}
