//! Open slots of a given length in the merged agenda of the calendar sources
//! (`calendar free`).
//!
//! An occurrence takes up time unless it is cancelled, transparent
//! (`TRANSP:TRANSPARENT`), or all-day: birthdays, holidays and reminders are
//! usually all-day, so they block only when asked to.

use jiff::civil::Time;
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp};
use serde::Serialize;
use vulcan_core::config::VaultConfig;
use vulcan_core::{PermissionGuard, VaultPaths};

use super::query::{source_agenda, SourceAgenda, SourceDiagnostic, SourceFreshness};
use crate::AppError;

/// What counts as a usable slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FreeOptions {
    /// Shortest slot to report, in minutes (at least 1).
    pub minutes: i64,
    /// Only look between these local times each day (`day_end` before
    /// `day_start` runs past midnight); both or neither.
    pub day_hours: Option<(Time, Time)>,
    /// Whether all-day events take up their days.
    pub all_day_busy: bool,
}

/// One open slot, as local times with offsets in the asked-for zone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FreeSlot {
    pub start: String,
    pub end: String,
    pub minutes: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SourceFree {
    pub from: String,
    pub to: String,
    pub zone: String,
    pub minutes: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub day_start: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub day_end: Option<String>,
    /// Always `false`: the agenda it is computed from is device-local.
    pub reproducible: bool,
    pub sources: Vec<SourceFreshness>,
    pub slots: Vec<FreeSlot>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<SourceDiagnostic>,
}

/// The open slots of at least `options.minutes` in `[from, to)` over the
/// agenda of every enabled calendar source `guard` may read, or of the named
/// ones (see [`source_agenda`]).
#[allow(clippy::too_many_arguments)]
pub fn source_free(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &impl PermissionGuard,
    names: &[String],
    from: Timestamp,
    to: Timestamp,
    zone: &TimeZone,
    series_limit: usize,
    options: FreeOptions,
) -> Result<SourceFree, AppError> {
    let agenda = source_agenda(paths, config, guard, names, from, to, zone, series_limit)?;
    free_slots(agenda, from, to, zone, options)
}

/// The open slots of `agenda` in `[from, to)`.
pub fn free_slots(
    agenda: SourceAgenda,
    from: Timestamp,
    to: Timestamp,
    zone: &TimeZone,
    options: FreeOptions,
) -> Result<SourceFree, AppError> {
    let minutes = options.minutes.max(1);
    let mut busy: Vec<(Timestamp, Timestamp)> = agenda
        .occurrences
        .iter()
        .map(|row| &row.occurrence)
        .filter(|occurrence| {
            !occurrence.transparent
                && (options.all_day_busy || !occurrence.all_day)
                && !occurrence
                    .status
                    .as_deref()
                    .is_some_and(|status| status.eq_ignore_ascii_case("CANCELLED"))
        })
        .map(|occurrence| occurrence.span)
        .filter(|(start, end)| start < end)
        .collect();
    busy.sort();
    let mut slots = Vec::new();
    for (window_start, window_end) in open_windows(from, to, zone, options.day_hours)? {
        let mut cursor = window_start;
        for &(start, end) in &busy {
            if end <= cursor {
                continue;
            }
            if start >= window_end {
                break;
            }
            push_slot(&mut slots, cursor, start.min(window_end), zone, minutes);
            cursor = cursor.max(end);
            if cursor >= window_end {
                break;
            }
        }
        push_slot(&mut slots, cursor, window_end, zone, minutes);
    }
    Ok(SourceFree {
        from: agenda.from,
        to: agenda.to,
        zone: agenda.zone,
        minutes,
        day_start: options.day_hours.map(|(start, _)| hh_mm(start)),
        day_end: options.day_hours.map(|(_, end)| hh_mm(end)),
        reproducible: false,
        sources: agenda.sources,
        slots,
        diagnostics: agenda.diagnostics,
    })
}

fn hh_mm(time: Time) -> String {
    time.strftime("%H:%M").to_string()
}

fn push_slot(
    slots: &mut Vec<FreeSlot>,
    start: Timestamp,
    end: Timestamp,
    zone: &TimeZone,
    minutes: i64,
) {
    if end <= start {
        return;
    }
    let length = end.duration_since(start).as_secs() / 60;
    if length < minutes {
        return;
    }
    let local = |instant: Timestamp| {
        instant
            .to_zoned(zone.clone())
            .strftime("%Y-%m-%dT%H:%M:%S%:z")
            .to_string()
    };
    slots.push(FreeSlot {
        start: local(start),
        end: local(end),
        minutes: length,
    });
}

/// The parts of `[from, to)` to search: all of it, or each day's hours.
fn open_windows(
    from: Timestamp,
    to: Timestamp,
    zone: &TimeZone,
    day_hours: Option<(Time, Time)>,
) -> Result<Vec<(Timestamp, Timestamp)>, AppError> {
    let Some((day_start, day_end)) = day_hours else {
        return Ok(vec![(from, to)]);
    };
    let instant = |date: jiff::civil::Date, time: Time| {
        zone.to_ambiguous_timestamp(date.to_datetime(time))
            .compatible()
            .map_err(AppError::operation)
    };
    let mut windows = Vec::new();
    // Start a day early so hours running past midnight are covered.
    let mut day = from
        .to_zoned(zone.clone())
        .date()
        .yesterday()
        .map_err(AppError::operation)?;
    let last = to.to_zoned(zone.clone()).date();
    while day <= last {
        let start = instant(day, day_start)?;
        let end_day = if day_end <= day_start {
            day.tomorrow().map_err(AppError::operation)?
        } else {
            day
        };
        let end = instant(end_day, day_end)?;
        let (start, end) = (start.max(from), end.min(to));
        if start < end {
            windows.push((start, end));
        }
        day = day
            .checked_add(Span::new().days(1))
            .map_err(AppError::operation)?;
    }
    Ok(windows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pim::SourceOccurrence;
    use vulcan_core::pim::occurrences::{Occurrence, OccurrenceTime};

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn occurrence(start: &str, end: &str) -> SourceOccurrence {
        let (start, end) = (at(start), at(end));
        let time = |instant: Timestamp| OccurrenceTime::Instant {
            at: instant,
            local: instant.to_zoned(TimeZone::UTC).datetime(),
            tzid: None,
        };
        SourceOccurrence {
            source: "team".into(),
            occurrence: Occurrence {
                uid: Some("x".into()),
                summary: None,
                location: None,
                start: time(start),
                end: time(end),
                all_day: false,
                recurrence_id: None,
                overridden: false,
                status: None,
                transparent: false,
                event: 0,
                span: (start, end),
            },
        }
    }

    fn agenda(occurrences: Vec<SourceOccurrence>) -> SourceAgenda {
        SourceAgenda {
            from: String::new(),
            to: String::new(),
            zone: "UTC".into(),
            reproducible: false,
            sources: Vec::new(),
            occurrences,
            tasks: Vec::new(),
            diagnostics: Vec::new(),
        }
    }

    fn slots(occurrences: Vec<SourceOccurrence>, options: FreeOptions) -> Vec<(String, i64)> {
        free_slots(
            agenda(occurrences),
            at("2026-12-01T00:00:00Z"),
            at("2026-12-03T00:00:00Z"),
            &TimeZone::UTC,
            options,
        )
        .unwrap()
        .slots
        .into_iter()
        .map(|slot| (format!("{} {}", slot.start, slot.end), slot.minutes))
        .collect()
    }

    const WORK: FreeOptions = FreeOptions {
        minutes: 30,
        day_hours: Some((Time::constant(9, 0, 0, 0), Time::constant(17, 0, 0, 0))),
        all_day_busy: false,
    };

    #[test]
    fn slots_fill_the_gaps_between_busy_occurrences() {
        let found = slots(
            vec![
                occurrence("2026-12-01T10:00:00Z", "2026-12-01T11:00:00Z"),
                // Overlapping and adjacent occurrences merge.
                occurrence("2026-12-01T10:30:00Z", "2026-12-01T12:00:00Z"),
                occurrence("2026-12-01T12:00:00Z", "2026-12-01T12:15:00Z"),
                // A 20-minute gap is too short.
                occurrence("2026-12-01T12:35:00Z", "2026-12-01T16:50:00Z"),
            ],
            WORK,
        );
        assert_eq!(
            found,
            vec![
                (
                    "2026-12-01T09:00:00+00:00 2026-12-01T10:00:00+00:00".into(),
                    60
                ),
                (
                    "2026-12-02T09:00:00+00:00 2026-12-02T17:00:00+00:00".into(),
                    480
                ),
            ]
        );
    }

    #[test]
    fn cancelled_transparent_and_all_day_occurrences_do_not_block() {
        let mut cancelled = occurrence("2026-12-01T09:00:00Z", "2026-12-01T17:00:00Z");
        cancelled.occurrence.status = Some("CANCELLED".into());
        let mut transparent = occurrence("2026-12-01T09:00:00Z", "2026-12-01T17:00:00Z");
        transparent.occurrence.transparent = true;
        let mut all_day = occurrence("2026-12-02T00:00:00Z", "2026-12-03T00:00:00Z");
        all_day.occurrence.all_day = true;
        let found = slots(vec![cancelled, transparent, all_day.clone()], WORK);
        assert_eq!(found.len(), 2);
        assert_eq!(found[1].1, 480);

        let blocked = slots(
            vec![all_day],
            FreeOptions {
                all_day_busy: true,
                ..WORK
            },
        );
        assert_eq!(blocked.len(), 1);
        assert!(blocked[0].0.starts_with("2026-12-01T09:00"));
    }

    #[test]
    fn without_day_hours_the_whole_window_is_searched() {
        let found = slots(
            vec![occurrence("2026-12-01T09:00:00Z", "2026-12-02T17:00:00Z")],
            FreeOptions {
                minutes: 60,
                day_hours: None,
                all_day_busy: false,
            },
        );
        assert_eq!(found[0].1, 9 * 60);
        assert_eq!(found[1].1, 7 * 60);
    }

    #[test]
    fn day_hours_may_run_past_midnight() {
        let found = slots(
            Vec::new(),
            FreeOptions {
                minutes: 60,
                day_hours: Some((Time::constant(22, 0, 0, 0), Time::constant(2, 0, 0, 0))),
                all_day_busy: false,
            },
        );
        assert_eq!(
            found.first().unwrap().0,
            "2026-12-01T00:00:00+00:00 2026-12-01T02:00:00+00:00"
        );
        assert_eq!(found[1].1, 240);
        assert_eq!(found.last().unwrap().1, 120);
    }

    #[test]
    fn slots_are_reported_in_the_asked_for_zone() {
        let zone = TimeZone::get("Europe/Berlin").unwrap();
        let free = free_slots(
            agenda(Vec::new()),
            at("2026-12-01T08:00:00Z"),
            at("2026-12-01T09:00:00Z"),
            &zone,
            FreeOptions {
                minutes: 30,
                day_hours: None,
                all_day_busy: false,
            },
        )
        .unwrap();
        assert_eq!(free.slots[0].start, "2026-12-01T09:00:00+01:00");
    }
}
