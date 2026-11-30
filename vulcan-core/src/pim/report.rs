//! Stateless reports over one iCalendar text, for `vulcan calendar inspect`
//! and `vulcan calendar expand`. They take no source, cache or configuration.

use std::collections::BTreeSet;

use jiff::tz::TimeZone;
use jiff::Timestamp;
use serde::Serialize;

use super::contentline::{Diagnostic, Document};
use super::ical::{project, Calendar, DateValue};
use super::occurrences::{occurrences, Occurrence, Window};
use super::tz::{ZoneResolver, ZoneSource};

/// How one `TZID` used in the object resolved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ZoneReport {
    pub tzid: String,
    /// `iana`, `windows`, `embedded`, or absent when unresolved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<ZoneSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iana: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CalendarInspection {
    #[serde(flatten)]
    pub calendar: Calendar,
    /// Every `TZID` the object's events use, and how it resolved.
    pub zones: Vec<ZoneReport>,
    /// Whether the object has any diagnostics.
    pub valid: bool,
}

/// Project and check one iCalendar object.
#[must_use]
pub fn inspect_calendar(text: &str) -> CalendarInspection {
    let document = Document::parse(text);
    let (mut calendar, roots) = project(&document);
    let (zones, zone_diagnostics) = ZoneResolver::from_calendar(&document, &roots);
    merge(&mut calendar.diagnostics, zone_diagnostics);
    let used: BTreeSet<&str> = calendar
        .events
        .iter()
        .flat_map(|event| {
            event
                .start
                .iter()
                .chain(event.end.iter())
                .chain(event.recurrence_id.iter())
                .chain(event.exdate.iter())
        })
        .filter_map(DateValue::tzid)
        .collect();
    let reports = used
        .into_iter()
        .map(|tzid| {
            let resolved = zones.resolve(tzid);
            ZoneReport {
                tzid: tzid.to_string(),
                source: resolved.as_ref().map(|zone| zone.source),
                iana: resolved.and_then(|zone| zone.iana),
            }
        })
        .collect::<Vec<_>>();
    for report in reports.iter().filter(|report| report.source.is_none()) {
        calendar.diagnostics.push(Diagnostic {
            line: 0,
            message: format!(
                "TZID `{}` matches no IANA, Windows or embedded zone",
                report.tzid
            ),
        });
    }
    let valid = calendar.diagnostics.is_empty();
    CalendarInspection {
        calendar,
        zones: reports,
        valid,
    }
}

/// The window an expansion covered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WindowReport {
    pub from: String,
    pub to: String,
    pub zone: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CalendarExpansion {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub window: WindowReport,
    pub occurrences: Vec<Occurrence>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<Diagnostic>,
}

/// Expand one iCalendar object into the occurrences overlapping `[from, to)`.
#[must_use]
pub fn expand_calendar(
    text: &str,
    from: Timestamp,
    to: Timestamp,
    zone: &TimeZone,
    series_limit: usize,
) -> CalendarExpansion {
    let document = Document::parse(text);
    let (calendar, roots) = project(&document);
    let (zones, zone_diagnostics) = ZoneResolver::from_calendar(&document, &roots);
    let window = Window {
        from,
        to,
        zone: zone.clone(),
        series_limit,
    };
    let expanded = occurrences(&calendar, &zones, &window);
    let mut diagnostics = calendar.diagnostics.clone();
    merge(&mut diagnostics, zone_diagnostics);
    merge(&mut diagnostics, expanded.diagnostics);
    CalendarExpansion {
        name: calendar.name.clone(),
        window: WindowReport {
            from: from.to_string(),
            to: to.to_string(),
            zone: zone.iana_name().unwrap_or("local").to_string(),
        },
        occurrences: expanded.occurrences,
        diagnostics,
    }
}

fn merge(into: &mut Vec<Diagnostic>, more: Vec<Diagnostic>) {
    for diagnostic in more {
        if !into.contains(&diagnostic) {
            into.push(diagnostic);
        }
    }
    into.sort_by_key(|diagnostic| diagnostic.line);
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nX-WR-CALNAME:Work\r\nBEGIN:VEVENT\r\nUID:a\r\nDTSTART;TZID=W. Europe Standard Time:20261201T090000\r\nDTEND;TZID=W. Europe Standard Time:20261201T093000\r\nRRULE:FREQ=WEEKLY;COUNT=3\r\nSUMMARY:Review\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:b\r\nDTSTART;TZID=Atlantis/Lost:20261202T090000\r\nSUMMARY:Odd\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn inspection_reports_zones_and_validity() {
        let inspection = inspect_calendar(TEXT);
        assert!(!inspection.valid);
        assert_eq!(inspection.zones.len(), 2);
        let windows = inspection
            .zones
            .iter()
            .find(|zone| zone.tzid.starts_with("W. Europe"))
            .unwrap();
        assert_eq!(windows.source, Some(ZoneSource::Windows));
        assert_eq!(windows.iana.as_deref(), Some("Europe/Berlin"));
        let json = serde_json::to_value(&inspection).unwrap();
        assert_eq!(json["name"], "Work");
        assert_eq!(json["events"][0]["summary"], "Review");
        assert!(json["diagnostics"][0]["message"]
            .as_str()
            .unwrap()
            .contains("Atlantis/Lost"));
    }

    #[test]
    fn expansion_covers_the_window() {
        let expansion = expand_calendar(
            TEXT,
            "2026-12-01T00:00:00Z".parse().unwrap(),
            "2026-12-10T00:00:00Z".parse().unwrap(),
            &TimeZone::get("Europe/Berlin").unwrap(),
            1000,
        );
        assert_eq!(expansion.window.zone, "Europe/Berlin");
        let summaries: Vec<_> = expansion
            .occurrences
            .iter()
            .map(|occurrence| occurrence.summary.as_deref().unwrap_or_default())
            .collect();
        assert_eq!(summaries, ["Review", "Odd", "Review"]);
        assert_eq!(expansion.diagnostics.len(), 1);
    }
}
