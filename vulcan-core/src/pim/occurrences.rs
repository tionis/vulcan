//! The recurrence set of each event (RFC 5545 §3.8.5) inside a time window.
//!
//! Events are grouped into series by UID: one master plus the overrides that
//! name an occurrence with `RECURRENCE-ID`. A master's set is `DTSTART`, its
//! RRULE occurrences and its RDATEs, minus its EXDATEs; overrides then replace
//! the occurrence they name (or, with `RANGE=THISANDFUTURE`, that occurrence
//! and every later one). RRULEs expand in the series' own time zone, so a
//! weekly 09:00 meeting stays at 09:00 across DST changes. Floating times and
//! all-day dates are placed in the viewer's zone.

use std::collections::BTreeMap;

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp};
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};

use super::contentline::Diagnostic;
use super::ical::{Calendar, DateValue, Event, IcalDuration, PeriodEnd, RecurrenceDate};
use super::recurrence::{expand, Bounds, Rule, Truncation};
use super::tz::{ResolvedZone, ZoneResolver};

/// Occurrences generated per series before the expansion is cut short.
pub const DEFAULT_SERIES_LIMIT: usize = 100_000;

/// The window and zone to expand into.
#[derive(Debug, Clone)]
pub struct Window {
    /// Inclusive start; occurrences ending after it are included.
    pub from: Timestamp,
    /// Exclusive end; occurrences starting before it are included.
    pub to: Timestamp,
    /// The viewer's zone, for floating times and all-day dates.
    pub zone: TimeZone,
    /// Occurrences generated per series before giving up.
    pub series_limit: usize,
}

/// When an occurrence starts or ends, in the form its event used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OccurrenceTime {
    /// An all-day date.
    Date(Date),
    /// Floating local time, placed in the viewer's zone.
    Floating(DateTime),
    /// An instant, with the local time in the event's zone when it had one.
    Instant {
        at: Timestamp,
        local: DateTime,
        tzid: Option<String>,
    },
}

impl Serialize for OccurrenceTime {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        match self {
            Self::Date(date) => {
                map.serialize_entry("kind", "date")?;
                map.serialize_entry("value", &date.to_string())?;
            }
            Self::Floating(datetime) => {
                map.serialize_entry("kind", "floating")?;
                map.serialize_entry("value", &datetime.to_string())?;
            }
            Self::Instant { at, local, tzid } => {
                map.serialize_entry("kind", "instant")?;
                map.serialize_entry("value", &at.to_string())?;
                map.serialize_entry("local", &local.to_string())?;
                if let Some(tzid) = tzid {
                    map.serialize_entry("tzid", tzid)?;
                }
            }
        }
        map.end()
    }
}

/// One occurrence of an event inside the window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Occurrence {
    pub uid: Option<String>,
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    pub start: OccurrenceTime,
    pub end: OccurrenceTime,
    pub all_day: bool,
    /// The occurrence's original start (its `RECURRENCE-ID`) in a recurring series.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recurrence_id: Option<String>,
    /// Whether an override changed this occurrence.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub overridden: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// `TRANSP:TRANSPARENT`: the event does not take up time (free-slot
    /// searches ignore it).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub transparent: bool,
    /// Index of the `VEVENT` this occurrence's data came from, in [`Calendar::events`].
    #[serde(skip)]
    pub event: usize,
    /// Start and end as instants in the viewer's zone, for sorting and overlap.
    #[serde(skip)]
    pub span: (Timestamp, Timestamp),
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Occurrences {
    pub occurrences: Vec<Occurrence>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<Diagnostic>,
}

/// Expand every event of `calendar` into the occurrences that overlap `window`.
#[must_use]
pub fn occurrences(calendar: &Calendar, zones: &ZoneResolver, window: &Window) -> Occurrences {
    let mut result = Occurrences::default();
    let mut series: BTreeMap<String, (Option<usize>, Vec<usize>)> = BTreeMap::new();
    let mut loose = Vec::new();
    for (index, event) in calendar.events.iter().enumerate() {
        let Some(uid) = event.uid.clone() else {
            loose.push(index);
            continue;
        };
        let entry = series.entry(uid).or_default();
        if event.recurrence_id.is_some() {
            entry.1.push(index);
        } else if entry.0.is_none() {
            entry.0 = Some(index);
        } else {
            // A feed reusing one UID for unrelated events: expand them separately.
            result.diagnostics.push(Diagnostic {
                line: event.line,
                message: format!(
                    "UID `{}` is used by more than one event without RECURRENCE-ID",
                    event.uid.as_deref().unwrap_or_default()
                ),
            });
            loose.push(index);
        }
    }
    let context = Context {
        calendar,
        zones,
        window,
        default_zone: calendar
            .default_timezone
            .as_deref()
            .and_then(|tzid| zones.resolve(tzid)),
    };
    for (master, overrides) in series.values() {
        match master {
            Some(master) => context.expand_series(*master, overrides, &mut result),
            // Overrides without their master: show each as a single event.
            None => {
                for &index in overrides {
                    context.push_single(index, &mut result);
                }
            }
        }
    }
    for index in loose {
        context.push_single(index, &mut result);
    }
    result.occurrences.sort_by(|left, right| {
        left.span
            .cmp(&right.span)
            .then_with(|| left.summary.cmp(&right.summary))
    });
    result
}

/// The time line a series expands on.
enum Timeline {
    Dates,
    Floating,
    Zoned(ResolvedZone),
    Utc,
}

/// A recurrence-set member before overrides: its start on the series time line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Member {
    start: DateTime,
    /// An explicit end from an RDATE period.
    end: Option<DateTime>,
}

struct Context<'a> {
    calendar: &'a Calendar,
    zones: &'a ZoneResolver,
    window: &'a Window,
    default_zone: Option<ResolvedZone>,
}

impl Context<'_> {
    fn timeline(
        &self,
        value: &DateValue,
        line: usize,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Timeline {
        match value {
            DateValue::Date(_) => Timeline::Dates,
            DateValue::Utc(_) => Timeline::Utc,
            DateValue::Floating(_) => match &self.default_zone {
                Some(zone) => Timeline::Zoned(zone.clone()),
                None => Timeline::Floating,
            },
            DateValue::Zoned { tzid, .. } => {
                if let Some(zone) = self.zones.resolve(tzid) {
                    Timeline::Zoned(zone)
                } else {
                    diagnostics.push(Diagnostic {
                        line,
                        message: format!("unknown TZID `{tzid}`; treating the time as floating"),
                    });
                    Timeline::Floating
                }
            }
        }
    }

    /// A value's civil date-time on a series time line.
    fn on_timeline(timeline: &Timeline, value: &DateValue) -> DateTime {
        match (timeline, value) {
            (Timeline::Zoned(zone), DateValue::Utc(instant)) => {
                zone.to_civil(*instant).unwrap_or_else(|| value.civil())
            }
            _ => value.civil(),
        }
    }

    /// An instant for a civil time on a time line.
    fn instant(&self, timeline: &Timeline, local: DateTime) -> Option<Timestamp> {
        match timeline {
            Timeline::Zoned(zone) => zone.to_timestamp(local),
            Timeline::Utc => local
                .to_zoned(TimeZone::UTC)
                .ok()
                .map(|zoned| zoned.timestamp()),
            Timeline::Dates | Timeline::Floating => self
                .window
                .zone
                .to_ambiguous_timestamp(local)
                .compatible()
                .ok(),
        }
    }

    fn occurrence_time(
        &self,
        timeline: &Timeline,
        local: DateTime,
        all_day: bool,
    ) -> Option<OccurrenceTime> {
        Some(match timeline {
            Timeline::Dates if all_day => OccurrenceTime::Date(local.date()),
            Timeline::Dates | Timeline::Floating => OccurrenceTime::Floating(local),
            Timeline::Zoned(zone) => OccurrenceTime::Instant {
                at: zone.to_timestamp(local)?,
                local,
                tzid: Some(zone.tzid.clone()),
            },
            Timeline::Utc => OccurrenceTime::Instant {
                at: self.instant(timeline, local)?,
                local,
                tzid: None,
            },
        })
    }

    fn push_single(&self, index: usize, result: &mut Occurrences) {
        let event = &self.calendar.events[index];
        let Some(start) = &event.start else {
            return;
        };
        let timeline = self.timeline(start, event.line, &mut result.diagnostics);
        let local = Self::on_timeline(&timeline, start);
        let length = self.length(event, &timeline);
        if let Some(occurrence) =
            self.build(event, index, &timeline, local, None, &length, None, false)
        {
            if self.overlaps(&occurrence) {
                result.occurrences.push(occurrence);
            }
        }
    }

    fn expand_series(&self, master_index: usize, overrides: &[usize], result: &mut Occurrences) {
        let master = &self.calendar.events[master_index];
        let Some(start) = &master.start else {
            return;
        };
        let timeline = self.timeline(start, master.line, &mut result.diagnostics);
        let start_local = Self::on_timeline(&timeline, start);
        let mut members = self.members(master, &timeline, start_local, &mut result.diagnostics);
        let excluded: Vec<DateTime> = master
            .exdate
            .iter()
            .map(|date| self.key(&timeline, date))
            .collect();
        members.retain(|member| !excluded.contains(&Self::key_of(&timeline, member.start)));
        let length = self.length(master, &timeline);

        let mut by_key: BTreeMap<DateTime, usize> = BTreeMap::new();
        let mut future: Vec<(DateTime, usize)> = Vec::new();
        for &index in overrides {
            let event = &self.calendar.events[index];
            let Some(recurrence_id) = &event.recurrence_id else {
                continue;
            };
            let key = self.key(&timeline, recurrence_id);
            by_key.insert(key, index);
            if event.this_and_future {
                future.push((key, index));
            }
        }
        future.sort();

        for member in &members {
            let key = Self::key_of(&timeline, member.start);
            if by_key.contains_key(&key) {
                continue;
            }
            let recurrence_id = master.is_recurring().then(|| key.to_string());
            let range = future.iter().rev().find(|(from, _)| *from <= key);
            let occurrence = match range {
                Some(&(from, index)) => self.shifted(index, &timeline, member, from, recurrence_id),
                None => self.build(
                    master,
                    master_index,
                    &timeline,
                    member.start,
                    member.end,
                    &length,
                    recurrence_id,
                    false,
                ),
            };
            if let Some(occurrence) = occurrence {
                if self.overlaps(&occurrence) {
                    result.occurrences.push(occurrence);
                }
            }
        }

        for (&key, &index) in &by_key {
            let event = &self.calendar.events[index];
            if event
                .status
                .as_deref()
                .is_some_and(|status| status == "CANCELLED")
            {
                continue;
            }
            let Some(start) = &event.start else {
                continue;
            };
            let own = self.timeline(start, event.line, &mut result.diagnostics);
            let local = Self::on_timeline(&own, start);
            let own_length = self.length(event, &own);
            if let Some(occurrence) = self.build(
                event,
                index,
                &own,
                local,
                None,
                &own_length,
                Some(key.to_string()),
                true,
            ) {
                if self.overlaps(&occurrence) {
                    result.occurrences.push(occurrence);
                }
            }
        }
    }

    /// The occurrence a `THISANDFUTURE` override produces for a later member:
    /// shifted by the override's change of start, with its data and length.
    fn shifted(
        &self,
        index: usize,
        timeline: &Timeline,
        member: &Member,
        from: DateTime,
        recurrence_id: Option<String>,
    ) -> Option<Occurrence> {
        let event = &self.calendar.events[index];
        let new_start = event
            .start
            .as_ref()
            .map(|start| Self::on_timeline(timeline, start))?;
        let shift = new_start.since((jiff::Unit::Second, from)).ok()?;
        let start = member.start.checked_add(shift).ok()?;
        let length = self.length(event, timeline);
        self.build(
            event,
            index,
            timeline,
            start,
            None,
            &length,
            recurrence_id,
            true,
        )
    }

    /// Recurrence-set members before EXDATEs and overrides.
    fn members(
        &self,
        master: &Event,
        timeline: &Timeline,
        start: DateTime,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Vec<Member> {
        let mut starts = vec![start];
        let window_end = self.civil_bound(timeline, self.window.to);
        for text in &master.rrule {
            let rule = match Rule::parse(text) {
                Ok(rule) => rule,
                Err(message) => {
                    diagnostics.push(Diagnostic {
                        line: master.line,
                        message: format!("invalid RRULE `{text}`: {message}"),
                    });
                    continue;
                }
            };
            let until = rule.until.as_ref().map(|until| match until {
                DateValue::Date(date) if !matches!(timeline, Timeline::Dates) => {
                    date.to_datetime(Time::constant(23, 59, 59, 0))
                }
                other => Self::on_timeline(timeline, other),
            });
            let expansion = expand(
                &rule,
                start,
                Bounds {
                    until,
                    window_end,
                    limit: self.window.series_limit,
                },
            );
            if expansion.truncated.is_some() {
                diagnostics.push(Diagnostic {
                    line: master.line,
                    message: match expansion.truncated {
                        Some(Truncation::Limit) => format!(
                            "RRULE `{text}` produced more than {} occurrences; later ones are missing",
                            self.window.series_limit
                        ),
                        _ => format!("RRULE `{text}` rarely or never matches; expansion stopped"),
                    },
                });
            }
            starts.extend(expansion.occurrences);
        }
        let mut members: Vec<Member> = starts
            .into_iter()
            .map(|start| Member { start, end: None })
            .collect();
        for date in &master.rdate {
            let start = Self::on_timeline(timeline, date.start());
            let end = match date {
                RecurrenceDate::Single { .. } => None,
                RecurrenceDate::Period { end, .. } => match end {
                    PeriodEnd::End(end) => Some(Self::on_timeline(timeline, end)),
                    PeriodEnd::Duration(duration) => add_duration(start, duration),
                },
            };
            members.push(Member { start, end });
        }
        members.sort_by_key(|member| member.start);
        members.dedup_by_key(|member| member.start);
        members
    }

    /// The window end on a series time line, padded so that nothing near the
    /// edge is lost to offset differences.
    fn civil_bound(&self, timeline: &Timeline, instant: Timestamp) -> Option<DateTime> {
        let local = match timeline {
            Timeline::Zoned(zone) => zone.to_civil(instant)?,
            Timeline::Utc => instant.to_zoned(TimeZone::UTC).datetime(),
            Timeline::Dates | Timeline::Floating => {
                instant.to_zoned(self.window.zone.clone()).datetime()
            }
        };
        local.checked_add(Span::new().days(1)).ok()
    }

    /// The key that matches EXDATEs and RECURRENCE-IDs to members: the start on
    /// the series time line (dates compare by day).
    fn key(&self, timeline: &Timeline, value: &DateValue) -> DateTime {
        let local = match (timeline, value) {
            (Timeline::Zoned(zone), DateValue::Zoned { datetime, tzid }) => {
                match self.zones.resolve(tzid) {
                    Some(own) if own.tzid != zone.tzid => own
                        .to_timestamp(*datetime)
                        .and_then(|instant| zone.to_civil(instant))
                        .unwrap_or(*datetime),
                    _ => *datetime,
                }
            }
            _ => Self::on_timeline(timeline, value),
        };
        Self::key_of(timeline, local)
    }

    fn key_of(timeline: &Timeline, local: DateTime) -> DateTime {
        match timeline {
            Timeline::Dates => local.date().to_datetime(Time::midnight()),
            _ => local,
        }
    }

    fn length(&self, event: &Event, timeline: &Timeline) -> Length {
        if let (Some(start), Some(end)) = (&event.start, &event.end) {
            if start.is_date() && end.is_date() {
                let days = start
                    .civil()
                    .date()
                    .until((jiff::Unit::Day, end.civil().date()))
                    .map_or(1, |span| i64::from(span.get_days()))
                    .max(1);
                return Length::Days(days);
            }
            let start_instant = self.instant(timeline, Self::on_timeline(timeline, start));
            let end_timeline = self.timeline(end, event.line, &mut Vec::new());
            let end_instant = self.instant(&end_timeline, Self::on_timeline(&end_timeline, end));
            if let (Some(start), Some(end)) = (start_instant, end_instant) {
                let seconds = end.as_second() - start.as_second();
                return Length::Exact(seconds.max(0));
            }
        }
        if let Some(duration) = event.duration {
            return Length::Nominal(duration);
        }
        if event.start.as_ref().is_some_and(DateValue::is_date) {
            Length::Days(1)
        } else {
            Length::Exact(0)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        &self,
        event: &Event,
        index: usize,
        timeline: &Timeline,
        start: DateTime,
        explicit_end: Option<DateTime>,
        length: &Length,
        recurrence_id: Option<String>,
        overridden: bool,
    ) -> Option<Occurrence> {
        let all_day = matches!(timeline, Timeline::Dates);
        let start_instant = self.instant(timeline, start)?;
        let (end_local, end_instant) = match explicit_end {
            Some(end) => (end, self.instant(timeline, end)?),
            None => match length {
                Length::Days(days) => {
                    let end = start.checked_add(Span::new().days(*days)).ok()?;
                    (end, self.instant(timeline, end)?)
                }
                Length::Nominal(duration) => {
                    let end = add_duration(start, duration)?;
                    (end, self.instant(timeline, end)?)
                }
                Length::Exact(seconds) => {
                    let instant = start_instant
                        .checked_add(Span::new().seconds(*seconds))
                        .ok()?;
                    let local = match timeline {
                        Timeline::Zoned(zone) => zone.to_civil(instant)?,
                        Timeline::Utc => instant.to_zoned(TimeZone::UTC).datetime(),
                        _ => start.checked_add(Span::new().seconds(*seconds)).ok()?,
                    };
                    (local, instant)
                }
            },
        };
        Some(Occurrence {
            uid: event.uid.clone(),
            summary: event.summary.clone(),
            location: event.location.clone(),
            start: self.occurrence_time(timeline, start, all_day)?,
            end: self.occurrence_time(timeline, end_local, all_day)?,
            all_day,
            recurrence_id,
            overridden,
            status: event.status.clone(),
            transparent: event
                .transparency
                .as_deref()
                .is_some_and(|value| value.eq_ignore_ascii_case("TRANSPARENT")),
            event: index,
            span: (start_instant, end_instant.max(start_instant)),
        })
    }

    fn overlaps(&self, occurrence: &Occurrence) -> bool {
        let (start, end) = occurrence.span;
        if start == end {
            return start >= self.window.from && start < self.window.to;
        }
        start < self.window.to && end > self.window.from
    }
}

/// How long each occurrence lasts.
enum Length {
    /// Whole days (all-day events).
    Days(i64),
    /// Exact seconds (from DTEND, which fixes the same exact duration for all).
    Exact(i64),
    /// A DURATION: nominal days plus exact time.
    Nominal(IcalDuration),
}

fn add_duration(start: DateTime, duration: &IcalDuration) -> Option<DateTime> {
    start
        .checked_add(Span::new().days(duration.signed_days()))
        .ok()?
        .checked_add(Span::new().seconds(duration.signed_seconds()))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pim::contentline::Document;
    use crate::pim::ical::project;

    fn expand_text(text: &str, from: &str, to: &str, zone: &str) -> Occurrences {
        let document = Document::parse(text);
        let (calendar, roots) = project(&document);
        let (zones, _) = ZoneResolver::from_calendar(&document, &roots);
        occurrences(
            &calendar,
            &zones,
            &Window {
                from: from.parse().unwrap(),
                to: to.parse().unwrap(),
                zone: TimeZone::get(zone).unwrap(),
                series_limit: DEFAULT_SERIES_LIMIT,
            },
        )
    }

    fn starts(result: &Occurrences) -> Vec<String> {
        result
            .occurrences
            .iter()
            .map(|occurrence| match &occurrence.start {
                OccurrenceTime::Date(date) => date.to_string(),
                OccurrenceTime::Floating(local) | OccurrenceTime::Instant { local, .. } => {
                    local.to_string()
                }
            })
            .collect()
    }

    fn calendar(events: &str) -> String {
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{events}END:VCALENDAR\r\n")
    }

    #[test]
    fn weekly_meeting_keeps_wall_time_across_dst() {
        let text = calendar(
            "BEGIN:VEVENT\r\nUID:a\r\nDTSTART;TZID=Europe/Berlin:20261020T090000\r\nDTEND;TZID=Europe/Berlin:20261020T100000\r\nRRULE:FREQ=WEEKLY;COUNT=3\r\nSUMMARY:Weekly\r\nEND:VEVENT\r\n",
        );
        let result = expand_text(
            &text,
            "2026-10-01T00:00:00Z",
            "2026-12-01T00:00:00Z",
            "Europe/Berlin",
        );
        assert_eq!(
            starts(&result),
            [
                "2026-10-20T09:00:00",
                "2026-10-27T09:00:00",
                "2026-11-03T09:00:00"
            ]
        );
        let instants: Vec<String> = result
            .occurrences
            .iter()
            .map(|occurrence| occurrence.span.0.to_string())
            .collect();
        // CEST before 25 October, CET after.
        assert_eq!(
            instants,
            [
                "2026-10-20T07:00:00Z",
                "2026-10-27T08:00:00Z",
                "2026-11-03T08:00:00Z"
            ]
        );
        assert!(result
            .occurrences
            .iter()
            .all(|o| o.span.1.as_second() - o.span.0.as_second() == 3600));
    }

    #[test]
    fn exdates_overrides_and_cancellations() {
        let text = calendar(
            "BEGIN:VEVENT\r
UID:s\r
DTSTART;TZID=Europe/Berlin:20261201T090000\r
DURATION:PT30M\r
RRULE:FREQ=DAILY;COUNT=6\r
EXDATE;TZID=Europe/Berlin:20261202T090000\r
EXDATE:20261203T080000Z\r
SUMMARY:Standup\r
END:VEVENT\r
BEGIN:VEVENT\r
UID:s\r
RECURRENCE-ID;TZID=Europe/Berlin:20261204T090000\r
DTSTART;TZID=Europe/Berlin:20261204T140000\r
DTEND;TZID=Europe/Berlin:20261204T150000\r
SUMMARY:Standup (afternoon)\r
END:VEVENT\r
BEGIN:VEVENT\r
UID:s\r
RECURRENCE-ID;TZID=Europe/Berlin:20261205T090000\r
DTSTART;TZID=Europe/Berlin:20261205T090000\r
STATUS:CANCELLED\r
END:VEVENT\r
",
        );
        let result = expand_text(
            &text,
            "2026-12-01T00:00:00Z",
            "2026-12-31T00:00:00Z",
            "Europe/Berlin",
        );
        assert_eq!(
            starts(&result),
            [
                "2026-12-01T09:00:00",
                "2026-12-04T14:00:00",
                "2026-12-06T09:00:00"
            ]
        );
        let moved = &result.occurrences[1];
        assert!(moved.overridden);
        assert_eq!(moved.summary.as_deref(), Some("Standup (afternoon)"));
        assert_eq!(moved.recurrence_id.as_deref(), Some("2026-12-04T09:00:00"));
        assert_eq!(moved.span.1.as_second() - moved.span.0.as_second(), 3600);
    }

    #[test]
    fn override_moved_into_and_out_of_the_window() {
        let text = calendar(
            "BEGIN:VEVENT\r\nUID:m\r\nDTSTART:20261201T100000Z\r\nRRULE:FREQ=WEEKLY;COUNT=4\r\nSUMMARY:Sync\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:m\r\nRECURRENCE-ID:20261222T100000Z\r\nDTSTART:20261210T100000Z\r\nSUMMARY:Sync early\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:m\r\nRECURRENCE-ID:20261208T100000Z\r\nDTSTART:20270108T100000Z\r\nSUMMARY:Sync late\r\nEND:VEVENT\r\n",
        );
        let result = expand_text(&text, "2026-12-07T00:00:00Z", "2026-12-14T00:00:00Z", "UTC");
        assert_eq!(starts(&result), ["2026-12-10T10:00:00"]);
        assert_eq!(result.occurrences[0].summary.as_deref(), Some("Sync early"));
    }

    #[test]
    fn this_and_future_shifts_later_occurrences() {
        let text = calendar(
            "BEGIN:VEVENT\r\nUID:f\r\nDTSTART:20261201T090000\r\nRRULE:FREQ=DAILY;COUNT=4\r\nSUMMARY:Old\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:f\r\nRECURRENCE-ID;RANGE=THISANDFUTURE:20261203T090000\r\nDTSTART:20261203T110000\r\nSUMMARY:New\r\nEND:VEVENT\r\n",
        );
        let result = expand_text(&text, "2026-12-01T00:00:00Z", "2026-12-10T00:00:00Z", "UTC");
        assert_eq!(
            starts(&result),
            [
                "2026-12-01T09:00:00",
                "2026-12-02T09:00:00",
                "2026-12-03T11:00:00",
                "2026-12-04T11:00:00"
            ]
        );
        assert_eq!(result.occurrences[3].summary.as_deref(), Some("New"));
    }

    #[test]
    fn all_day_events_rdates_and_periods() {
        let text = calendar(
            "BEGIN:VEVENT\r\nUID:h\r\nDTSTART;VALUE=DATE:20261224\r\nDTEND;VALUE=DATE:20261227\r\nSUMMARY:Holidays\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:r\r\nDTSTART:20261201T120000Z\r\nDTEND:20261201T130000Z\r\nRDATE;VALUE=PERIOD:20261215T120000Z/PT3H\r\nRDATE:20261220T120000Z\r\nSUMMARY:Lunch\r\nEND:VEVENT\r\n",
        );
        let result = expand_text(
            &text,
            "2026-12-01T00:00:00Z",
            "2027-01-01T00:00:00Z",
            "Europe/Berlin",
        );
        assert_eq!(
            starts(&result),
            [
                "2026-12-01T12:00:00",
                "2026-12-15T12:00:00",
                "2026-12-20T12:00:00",
                "2026-12-24"
            ]
        );
        let period = &result.occurrences[1];
        assert_eq!(
            period.span.1.as_second() - period.span.0.as_second(),
            3 * 3600
        );
        let holidays = &result.occurrences[3];
        assert!(holidays.all_day);
        assert_eq!(
            holidays.end,
            OccurrenceTime::Date(jiff::civil::date(2026, 12, 27))
        );
        // A three-day all-day event overlaps a window that starts on its second day.
        let later = expand_text(
            &text,
            "2026-12-25T12:00:00Z",
            "2026-12-26T00:00:00Z",
            "Europe/Berlin",
        );
        assert_eq!(starts(&later), ["2026-12-24"]);
    }

    #[test]
    fn floating_times_use_the_viewer_zone_and_unknown_zones_are_reported() {
        let text = calendar(
            "BEGIN:VEVENT\r\nUID:x\r\nDTSTART:20261201T090000\r\nSUMMARY:Floating\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:y\r\nDTSTART;TZID=Mars/Olympus:20261201T090000\r\nSUMMARY:Unknown\r\nEND:VEVENT\r\n",
        );
        let result = expand_text(
            &text,
            "2026-12-01T00:00:00Z",
            "2026-12-02T00:00:00Z",
            "America/New_York",
        );
        assert_eq!(result.occurrences.len(), 2);
        assert_eq!(
            result.occurrences[0].span.0.to_string(),
            "2026-12-01T14:00:00Z"
        );
        assert!(result.diagnostics[0].message.contains("Mars/Olympus"));
    }

    #[test]
    fn duplicate_uids_expand_separately() {
        let text = calendar(
            "BEGIN:VEVENT\r\nUID:dup\r\nDTSTART:20261201T090000Z\r\nSUMMARY:One\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:dup\r\nDTSTART:20261202T090000Z\r\nSUMMARY:Two\r\nEND:VEVENT\r\n",
        );
        let result = expand_text(&text, "2026-12-01T00:00:00Z", "2026-12-03T00:00:00Z", "UTC");
        assert_eq!(result.occurrences.len(), 2);
        assert_eq!(result.diagnostics.len(), 1);
    }
}
