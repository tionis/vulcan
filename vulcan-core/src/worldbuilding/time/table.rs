//! The `table` and `era_prefixed` calendar models (algorithms A.2.6 and
//! A.2.7, C53–C55): years of irregular length, and a count that restarts
//! in each era.

use super::cycle::match_template;
use super::{whole_number, Calendar, CalendarError, Precision, TimeValue, YearZero};
use serde::{Deserialize, Serialize};

const MINUTES_PER_DAY: f64 = 1440.0;

/// The length of one year of a `table` calendar, keyed by `Y − epoch`.
#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
pub struct YearLength {
    pub year: f64,
    pub days: f64,
}

/// An era of an `era_prefixed` calendar: its prefix and the timeline value
/// of its first year.
#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
pub struct Epoch {
    pub prefix: String,
    pub start: f64,
}

/// A year's length `L` and its uncertainty `pm`.
#[derive(Debug, Clone, Copy)]
struct TableYear {
    length: f64,
    pm: f64,
}

/// A day: its year, its index `D` from 0 and the year's length.
#[derive(Debug, Clone, Copy)]
struct TableDay {
    year: f64,
    day: f64,
    length: f64,
}

/// `T(Y, D, L) = Y + (D × 1440) ÷ (L × 1440)`, in the reference's order.
fn day_value(year: f64, day: f64, length: f64) -> f64 {
    year + (day * MINUTES_PER_DAY) / (length * MINUTES_PER_DAY)
}

/// An epoch with its place in the list, for stable ties.
struct Ordered<'c> {
    epoch: &'c Epoch,
    index: usize,
}

impl Calendar {
    fn table_day_template(&self) -> &str {
        self.format_day.as_deref().unwrap_or("{d}. Tag {year}")
    }

    /// The length of axis year `year`: listed, predicted, or unknown.
    fn table_year(&self, year: f64) -> Option<TableYear> {
        let k = year - self.epoch;
        #[allow(clippy::float_cmp)] // Year keys are whole numbers.
        if let Some(listed) = self.year_lengths.iter().find(|entry| entry.year == k) {
            return Some(TableYear {
                length: listed.days,
                pm: 0.0,
            });
        }
        self.predicted_length.map(|length| TableYear {
            length,
            pm: self.predicted_pm.unwrap_or(0.0),
        })
    }

    /// One point of a `table` calendar (A.2.6).
    pub(super) fn parse_table(&self, body: &str) -> Result<TimeValue, CalendarError> {
        let Some((Some(d), year_display)) = match_template(self.table_day_template(), "", body)
        else {
            return self.parse_linear(false, body);
        };
        let years = match self.parse_linear(false, &year_display)? {
            TimeValue::Range {
                min: Some(min),
                max: Some(max),
                ..
            } => (min, max),
            TimeValue::Exact { t, .. } | TimeValue::Approx { t, .. } => (t, t),
            _ => return Err(CalendarError::Syntax),
        };
        #[allow(clippy::cast_precision_loss)] // Day numbers are small.
        let d = d as f64;
        let at = |year: f64| -> Result<(f64, f64), CalendarError> {
            let Some(TableYear { length, pm }) = self.table_year(year) else {
                return Err(CalendarError::NotConvertible);
            };
            if d < 1.0 || d > (length + pm).ceil() {
                return Err(CalendarError::Range);
            }
            let day = d - 1.0;
            if pm == 0.0 {
                return if day >= length {
                    Err(CalendarError::Range)
                } else {
                    let t = day_value(year, day, length);
                    Ok((t, t))
                };
            }
            // A predicted year of uncertain length: the day lies between
            // its places in the longest and the shortest year.
            let lo = day_value(year, day, length + pm);
            let hi = if length - pm > day {
                day_value(year, day, length - pm)
            } else {
                year + 1.0
            };
            Ok((lo, hi))
        };
        let (first, _) = at(years.0)?;
        let (_, last) = at(years.1)?;
        #[allow(clippy::float_cmp)] // The reference compares exactly.
        Ok(if first == last {
            TimeValue::Exact {
                t: first,
                precision: Some(Precision::D),
                calendar: None,
            }
        } else {
            TimeValue::Range {
                min: Some(first),
                max: Some(last),
                sort: None,
                approx: false,
                precision: Some(Precision::D),
                calendar: None,
            }
        })
    }

    /// The day `t` falls on, when it can be known.
    fn table_parts(&self, t: f64) -> Option<TableDay> {
        let mut year = t.floor();
        let mut found = self.table_year(year)?;
        // In a year of uncertain length only its first day is known.
        if found.pm != 0.0 {
            #[allow(clippy::float_cmp)] // Day 1 is exactly the year.
            return (t == year).then_some(TableDay {
                year,
                day: 0.0,
                length: found.length - found.pm,
            });
        }
        let mut n = ((t - year) * (found.length * MINUTES_PER_DAY)).round();
        if n >= found.length * MINUTES_PER_DAY {
            year += 1.0;
            n = 0.0;
            found = self.table_year(year)?;
            if found.pm != 0.0 {
                return None;
            }
        }
        Some(TableDay {
            year,
            day: (n / MINUTES_PER_DAY).floor(),
            length: found.length,
        })
    }

    pub(super) fn format_table(&self, t: f64, precision: Precision) -> Option<String> {
        match precision {
            Precision::A => self.format_linear(t, Precision::A),
            Precision::D => {
                let parts = self.table_parts(t)?;
                Some(
                    self.table_day_template()
                        .replacen("{d}", &whole_number(parts.day + 1.0), 1)
                        .replacen("{year}", &self.format_linear(parts.year, Precision::A)?, 1),
                )
            }
            _ => None,
        }
    }

    /// The end of the year or day `t` starts; `None` falls back to the
    /// plain length.
    pub(super) fn table_next_start(&self, t: f64, precision: Precision) -> Option<f64> {
        match precision {
            Precision::A => Some(t.floor() + 1.0),
            Precision::D => {
                let parts = self.table_parts(t)?;
                Some(if parts.day + 1.0 >= parts.length {
                    parts.year + 1.0
                } else {
                    day_value(parts.year, parts.day + 1.0, parts.length)
                })
            }
            _ => None,
        }
    }

    /// The epochs by `start`, ties in list order.
    fn epochs_ordered(&self) -> Vec<Ordered<'_>> {
        let mut epochs: Vec<Ordered<'_>> = self
            .epochs
            .iter()
            .enumerate()
            .map(|(index, epoch)| Ordered { epoch, index })
            .collect();
        epochs.sort_by(|left, right| {
            left.epoch
                .start
                .total_cmp(&right.epoch.start)
                .then(left.index.cmp(&right.index))
        });
        epochs
    }

    /// The number of an era's first year (C54).
    fn first_year(&self) -> f64 {
        if self.year_zero == Some(YearZero::Yes) {
            0.0
        } else {
            1.0
        }
    }

    /// One point of an `era_prefixed` calendar (A.2.7).
    pub(super) fn parse_era_prefixed(&self, body: &str) -> Result<TimeValue, CalendarError> {
        let ordered = self.epochs_ordered();
        let mut candidates: Vec<&Ordered<'_>> = ordered.iter().collect();
        // The longest prefix first, measured as the reference does.
        let width = |epoch: &Epoch| epoch.prefix.encode_utf16().count();
        candidates.sort_by(|left, right| {
            width(right.epoch)
                .cmp(&width(left.epoch))
                .then(left.index.cmp(&right.index))
        });
        let first = self.first_year();
        for candidate in candidates {
            let epoch = candidate.epoch;
            let Some(rest) = body
                .strip_prefix(epoch.prefix.as_str())
                .and_then(|rest| rest.strip_prefix(' '))
            else {
                continue;
            };
            if rest.is_empty() || !rest.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(CalendarError::Syntax);
            }
            let n: f64 = rest.parse().map_err(|_| CalendarError::Syntax)?;
            if n < first {
                return Err(CalendarError::Range);
            }
            let t = epoch.start + n - first;
            let next = ordered.iter().find(|other| other.epoch.start > epoch.start);
            if next.is_some_and(|next| t >= next.epoch.start) {
                return Err(CalendarError::Range);
            }
            return Ok(TimeValue::Exact {
                t,
                precision: Some(Precision::A),
                calendar: None,
            });
        }
        Err(CalendarError::Syntax)
    }

    /// The epoch `t` falls in and the one after it.
    fn era_of(&self, t: f64) -> Option<(Epoch, Option<Epoch>)> {
        let ordered = self.epochs_ordered();
        let mut hit: Option<&Epoch> = None;
        for candidate in &ordered {
            if candidate.epoch.start <= t && hit.is_none_or(|hit| candidate.epoch.start > hit.start)
            {
                hit = Some(candidate.epoch);
            }
        }
        let hit = hit?;
        let next = ordered
            .iter()
            .find(|other| other.epoch.start > hit.start)
            .map(|other| other.epoch.clone());
        Some((hit.clone(), next))
    }

    pub(super) fn format_era_prefixed(&self, t: f64, precision: Precision) -> Option<String> {
        if precision != Precision::A || !t.is_finite() {
            return None;
        }
        let (epoch, _) = self.era_of(t)?;
        Some(format!(
            "{} {}",
            epoch.prefix,
            whole_number((t - epoch.start).floor() + self.first_year())
        ))
    }

    /// The end of the year `t` falls in: the next epoch's start when that
    /// comes first.
    pub(super) fn era_prefixed_next_start(&self, t: f64) -> f64 {
        let Some((epoch, next)) = self.era_of(t) else {
            return t.floor() + 1.0;
        };
        let end = epoch.start + (t - epoch.start).floor() + 1.0;
        match next {
            Some(next) if next.start < end => next.start,
            _ => end,
        }
    }

    /// `calendar.epochs`: two epochs share a prefix or a start.
    #[must_use]
    pub fn epochs_collide(&self) -> bool {
        !self.colliding_epochs().is_empty()
    }

    /// The indexes of the epochs that share a `prefix` or a `start` with an
    /// earlier one (the later of each pair).
    #[must_use]
    pub fn colliding_epochs(&self) -> Vec<usize> {
        (1..self.epochs.len())
            .filter(|&index| {
                let epoch = &self.epochs[index];
                self.epochs[..index].iter().any(|other| {
                    other.prefix == epoch.prefix || other.start.to_bits() == epoch.start.to_bits()
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn era_calendar() -> Calendar {
        Calendar {
            model: "era_prefixed".to_string(),
            epochs: vec![
                Epoch {
                    prefix: "ZA2".to_string(),
                    start: 1000.0,
                },
                Epoch {
                    prefix: "ZA1".to_string(),
                    start: 0.0,
                },
            ],
            ..Calendar::default()
        }
    }

    #[test]
    fn colliding_epochs_are_found() {
        let mut calendar = era_calendar();
        assert!(!calendar.epochs_collide());
        calendar.epochs.push(Epoch {
            prefix: "ZA1".to_string(),
            start: 2000.0,
        });
        assert!(calendar.epochs_collide());
        calendar.epochs.pop();
        calendar.epochs.push(Epoch {
            prefix: "ZA3".to_string(),
            start: 1000.0,
        });
        assert!(calendar.epochs_collide());
    }
}
