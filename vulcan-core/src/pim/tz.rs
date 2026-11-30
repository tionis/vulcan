//! Time zone resolution for iCalendar `TZID` values.
//!
//! A `TZID` resolves, in order, to an IANA zone (also when written with a
//! vendor prefix such as `/mozilla.org/20050126_1/Europe/Berlin`), to the IANA
//! zone CLDR maps a Windows zone name to (`W. Europe Standard Time`), or to the
//! object's own `VTIMEZONE` definition, evaluated here. IANA data wins over an
//! embedded definition with the same name because it is more complete.
//!
//! Local times convert to instants with RFC 5545 §3.3.5 semantics: a time in
//! a DST gap uses the offset from before the gap (it moves forward), and a
//! repeated time means its first occurrence.

use std::collections::BTreeMap;

use jiff::civil::DateTime;
use jiff::tz::{Offset, TimeZone};
use jiff::Timestamp;
use serde::Serialize;

use super::contentline::{Diagnostic, Document};
use super::ical::{Component, DateValue};
use super::recurrence::{expand, Bounds, Rule};
use super::windows_zones::WINDOWS_ZONES;

/// Observance transitions are computed up to this year.
const TRANSITIONS_UNTIL_YEAR: i16 = 2100;
/// Transitions kept per observance.
const MAX_TRANSITIONS: usize = 2_000;

/// Where a resolved zone came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoneSource {
    Iana,
    Windows,
    Embedded,
}

/// A zone defined by a `VTIMEZONE`: transitions sorted by instant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddedZone {
    initial_offset: i32,
    transitions: Vec<(Timestamp, i32)>,
}

impl EmbeddedZone {
    fn offset_at(&self, instant: Timestamp) -> i32 {
        match self
            .transitions
            .partition_point(|(transition, _)| *transition <= instant)
        {
            0 => self.initial_offset,
            index => self.transitions[index - 1].1,
        }
    }

    fn offsets(&self) -> Vec<i32> {
        let mut offsets: Vec<i32> = std::iter::once(self.initial_offset)
            .chain(self.transitions.iter().map(|(_, offset)| *offset))
            .collect();
        offsets.sort_unstable();
        offsets.dedup();
        offsets
    }

    fn to_timestamp(&self, local: DateTime) -> Option<Timestamp> {
        let at = |offset: i32| fixed(offset).and_then(|offset| offset.to_timestamp(local).ok());
        let offsets = self.offsets();
        let mut valid: Vec<Timestamp> = offsets
            .iter()
            .filter_map(|&offset| at(offset).filter(|instant| self.offset_at(*instant) == offset))
            .collect();
        valid.sort();
        if let Some(first) = valid.first() {
            // A repeated local time means its first occurrence.
            return Some(*first);
        }
        // A gap: use the offset in effect before it.
        let largest = *offsets.last()?;
        let before = self.offset_at(at(largest)?);
        at(before)
    }

    fn to_civil(&self, instant: Timestamp) -> Option<DateTime> {
        Some(
            instant
                .to_zoned(TimeZone::fixed(fixed(self.offset_at(instant))?))
                .datetime(),
        )
    }
}

fn fixed(seconds: i32) -> Option<Offset> {
    Offset::from_seconds(seconds).ok()
}

#[derive(Debug, Clone, PartialEq)]
enum Zone {
    Tz(TimeZone),
    Embedded(EmbeddedZone),
}

/// A `TZID` resolved to something that converts local times.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedZone {
    pub tzid: String,
    pub source: ZoneSource,
    /// The IANA name, unless the zone came from an embedded definition.
    pub iana: Option<String>,
    zone: Zone,
}

impl ResolvedZone {
    /// The instant of a local time in this zone (RFC 5545 gap and fold rules).
    #[must_use]
    pub fn to_timestamp(&self, local: DateTime) -> Option<Timestamp> {
        match &self.zone {
            Zone::Tz(zone) => zone.to_ambiguous_timestamp(local).compatible().ok(),
            Zone::Embedded(zone) => zone.to_timestamp(local),
        }
    }

    /// The local time of an instant in this zone.
    #[must_use]
    pub fn to_civil(&self, instant: Timestamp) -> Option<DateTime> {
        match &self.zone {
            Zone::Tz(zone) => Some(instant.to_zoned(zone.clone()).datetime()),
            Zone::Embedded(zone) => zone.to_civil(instant),
        }
    }

    /// The zone as a jiff `TimeZone`, when it is an IANA zone.
    #[must_use]
    pub fn time_zone(&self) -> Option<&TimeZone> {
        match &self.zone {
            Zone::Tz(zone) => Some(zone),
            Zone::Embedded(_) => None,
        }
    }
}

/// The IANA zone for a name, also when it carries a vendor prefix.
#[must_use]
pub fn lookup_iana(tzid: &str) -> Option<(String, TimeZone)> {
    let trimmed = tzid.trim().trim_matches('"');
    if let Some(found) = get_zone(trimmed) {
        return Some(found);
    }
    // `/mozilla.org/20050126_1/Europe/Berlin`, `/softwarestudio.org/Olson_20011030_5/America/New_York`:
    // try ever shorter path suffixes.
    let segments: Vec<&str> = trimmed.split('/').filter(|part| !part.is_empty()).collect();
    for start in 1..segments.len() {
        let candidate = segments[start..].join("/");
        if candidate.contains('/') || start == segments.len() - 1 {
            if let Some(found) = get_zone(&candidate) {
                return Some(found);
            }
        }
    }
    None
}

/// Legacy IANA link names that older feeds still write, with their canonical
/// names. Some tzdb builds carry them as links and some do not.
const LEGACY_NAMES: &[(&str, &str)] = &[
    ("America/Buenos_Aires", "America/Argentina/Buenos_Aires"),
    ("America/Godthab", "America/Nuuk"),
    ("America/Indianapolis", "America/Indiana/Indianapolis"),
    ("Asia/Calcutta", "Asia/Kolkata"),
    ("Asia/Katmandu", "Asia/Kathmandu"),
    ("Asia/Rangoon", "Asia/Yangon"),
    ("Asia/Saigon", "Asia/Ho_Chi_Minh"),
    ("Europe/Kiev", "Europe/Kyiv"),
    ("US/Alaska", "America/Anchorage"),
    ("US/Central", "America/Chicago"),
    ("US/Eastern", "America/New_York"),
    ("US/Hawaii", "Pacific/Honolulu"),
    ("US/Mountain", "America/Denver"),
    ("US/Pacific", "America/Los_Angeles"),
];

fn get_zone(name: &str) -> Option<(String, TimeZone)> {
    // Legacy names first: some platforms' tzdb carries them as links and some
    // do not, and the reported name must be the same everywhere.
    if let Some(canonical) = LEGACY_NAMES
        .iter()
        .find(|(legacy, _)| legacy.eq_ignore_ascii_case(name))
        .map(|(_, canonical)| *canonical)
    {
        if let Ok(zone) = TimeZone::get(canonical) {
            return Some((canonical.to_string(), zone));
        }
    }
    TimeZone::get(name)
        .ok()
        .map(|zone| (name.to_string(), zone))
}

/// The IANA name CLDR maps a Windows zone name to.
#[must_use]
pub fn windows_to_iana(name: &str) -> Option<&'static str> {
    let name = name.trim();
    WINDOWS_ZONES
        .binary_search_by(|(windows, _)| windows.cmp(&name))
        .ok()
        .map(|index| WINDOWS_ZONES[index].1)
        .or_else(|| {
            WINDOWS_ZONES
                .iter()
                .find(|(windows, _)| windows.eq_ignore_ascii_case(name))
                .map(|(_, iana)| *iana)
        })
}

/// Resolves the `TZID`s of one iCalendar object.
#[derive(Debug, Clone, Default)]
pub struct ZoneResolver {
    embedded: BTreeMap<String, EmbeddedZone>,
}

impl ZoneResolver {
    /// Collect the object's `VTIMEZONE` definitions.
    #[must_use]
    pub fn from_calendar(document: &Document, roots: &[Component]) -> (Self, Vec<Diagnostic>) {
        let mut resolver = Self::default();
        let mut diagnostics = Vec::new();
        for calendar in roots.iter().filter(|root| root.name == "VCALENDAR") {
            for child in calendar
                .children
                .iter()
                .filter(|child| child.name == "VTIMEZONE")
            {
                let Some(tzid) = child.property(document, "TZID") else {
                    diagnostics.push(Diagnostic {
                        line: document.lines()[child.begin].line,
                        message: "VTIMEZONE has no TZID".to_string(),
                    });
                    continue;
                };
                match embedded_zone(document, child) {
                    Ok(zone) => {
                        resolver
                            .embedded
                            .insert(tzid.value.trim().to_string(), zone);
                    }
                    Err(message) => diagnostics.push(Diagnostic {
                        line: tzid.line,
                        message: format!("VTIMEZONE `{}`: {message}", tzid.value.trim()),
                    }),
                }
            }
        }
        (resolver, diagnostics)
    }

    /// Resolve a `TZID`, or `None` when nothing matches it.
    #[must_use]
    pub fn resolve(&self, tzid: &str) -> Option<ResolvedZone> {
        if let Some((iana, zone)) = lookup_iana(tzid) {
            return Some(ResolvedZone {
                tzid: tzid.to_string(),
                source: ZoneSource::Iana,
                iana: Some(iana),
                zone: Zone::Tz(zone),
            });
        }
        if let Some(iana) = windows_to_iana(tzid) {
            if let Ok(zone) = TimeZone::get(iana) {
                return Some(ResolvedZone {
                    tzid: tzid.to_string(),
                    source: ZoneSource::Windows,
                    iana: Some(iana.to_string()),
                    zone: Zone::Tz(zone),
                });
            }
        }
        self.embedded.get(tzid.trim()).map(|zone| ResolvedZone {
            tzid: tzid.to_string(),
            source: ZoneSource::Embedded,
            iana: None,
            zone: Zone::Embedded(zone.clone()),
        })
    }
}

/// Parse a UTC offset such as `+0100`, `-0500` or `+053000` into seconds.
fn parse_offset(value: &str) -> Result<i32, String> {
    let value = value.trim();
    let invalid = || format!("invalid UTC offset `{value}`");
    let (sign, digits) = match value.as_bytes().first() {
        Some(b'+') => (1, &value[1..]),
        Some(b'-') => (-1, &value[1..]),
        _ => return Err(invalid()),
    };
    if !(digits.len() == 4 || digits.len() == 6)
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(invalid());
    }
    let part = |range: std::ops::Range<usize>| digits[range].parse::<i32>().map_err(|_| invalid());
    let hours = part(0..2)?;
    let minutes = part(2..4)?;
    let seconds = if digits.len() == 6 { part(4..6)? } else { 0 };
    if minutes > 59 || seconds > 59 {
        return Err(invalid());
    }
    Ok(sign * (hours * 3600 + minutes * 60 + seconds))
}

fn embedded_zone(document: &Document, timezone: &Component) -> Result<EmbeddedZone, String> {
    let mut transitions = Vec::new();
    let mut earliest: Option<(Timestamp, i32)> = None;
    for observance in timezone
        .children
        .iter()
        .filter(|child| child.name == "STANDARD" || child.name == "DAYLIGHT")
    {
        let property = |name: &str| {
            observance
                .property(document, name)
                .ok_or_else(|| format!("{} has no {name}", observance.name))
        };
        let from = parse_offset(&property("TZOFFSETFROM")?.value)?;
        let to = parse_offset(&property("TZOFFSETTO")?.value)?;
        let start = DateValue::from_line(property("DTSTART")?)?.civil();
        let from_offset = fixed(from).ok_or_else(|| format!("offset {from} is out of range"))?;
        let instant_of = |local: DateTime| from_offset.to_timestamp(local).ok();
        let mut locals = vec![start];
        for line in observance.properties_named(document, "RRULE") {
            let rule = Rule::parse(&line.value)?;
            let until = rule.until.as_ref().map(|until| match until {
                DateValue::Utc(instant) => {
                    instant.to_zoned(TimeZone::fixed(from_offset)).datetime()
                }
                other => other.civil(),
            });
            let window_end = jiff::civil::date(TRANSITIONS_UNTIL_YEAR, 12, 31).at(23, 59, 59, 0);
            locals.extend(
                expand(
                    &rule,
                    start,
                    Bounds {
                        until,
                        window_end: Some(window_end),
                        limit: MAX_TRANSITIONS,
                    },
                )
                .occurrences,
            );
        }
        for line in observance.properties_named(document, "RDATE") {
            for part in line.value.split(',').filter(|part| !part.trim().is_empty()) {
                match DateValue::parse(part.trim(), line.param_value("VALUE"), None)? {
                    DateValue::Utc(instant) => transitions.push((instant, to)),
                    other => locals.push(other.civil()),
                }
            }
        }
        for local in locals {
            if let Some(instant) = instant_of(local) {
                transitions.push((instant, to));
                if earliest.is_none_or(|(first, _)| instant < first) {
                    earliest = Some((instant, from));
                }
            }
        }
    }
    let (_, initial_offset) =
        earliest.ok_or_else(|| "no STANDARD or DAYLIGHT observance".to_string())?;
    transitions.sort();
    transitions.dedup_by_key(|(instant, _)| *instant);
    Ok(EmbeddedZone {
        initial_offset,
        transitions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pim::ical::components;
    use jiff::civil::datetime;

    const OUTLOOK: &str = "BEGIN:VCALENDAR\r
BEGIN:VTIMEZONE\r
TZID:Custom Berlin\r
BEGIN:STANDARD\r
DTSTART:16010101T030000\r
TZOFFSETFROM:+0200\r
TZOFFSETTO:+0100\r
RRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=10\r
END:STANDARD\r
BEGIN:DAYLIGHT\r
DTSTART:16010101T020000\r
TZOFFSETFROM:+0100\r
TZOFFSETTO:+0200\r
RRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=3\r
END:DAYLIGHT\r
END:VTIMEZONE\r
BEGIN:VTIMEZONE\r
TZID:Broken\r
BEGIN:STANDARD\r
DTSTART:19700101T000000\r
TZOFFSETTO:+0100\r
END:STANDARD\r
END:VTIMEZONE\r
END:VCALENDAR\r
";

    fn resolver() -> (ZoneResolver, Vec<Diagnostic>) {
        let document = Document::parse(OUTLOOK);
        let (roots, _) = components(&document);
        ZoneResolver::from_calendar(&document, &roots)
    }

    fn iso(instant: Timestamp) -> String {
        instant.to_string()
    }

    #[test]
    fn resolves_iana_prefixed_and_windows_names() {
        let (resolver, _) = resolver();
        let berlin = resolver.resolve("Europe/Berlin").unwrap();
        assert_eq!(berlin.source, ZoneSource::Iana);
        let mozilla = resolver
            .resolve("/mozilla.org/20050126_1/Europe/Berlin")
            .unwrap();
        assert_eq!(mozilla.iana.as_deref(), Some("Europe/Berlin"));
        let windows = resolver.resolve("W. Europe Standard Time").unwrap();
        assert_eq!(windows.source, ZoneSource::Windows);
        assert_eq!(windows.iana.as_deref(), Some("Europe/Berlin"));
        assert_eq!(
            resolver
                .resolve("eastern standard time")
                .unwrap()
                .iana
                .as_deref(),
            Some("America/New_York")
        );
        assert_eq!(
            resolver.resolve("Asia/Calcutta").unwrap().iana.as_deref(),
            Some("Asia/Kolkata")
        );
        assert_eq!(
            resolver.resolve("US/Eastern").unwrap().iana.as_deref(),
            Some("America/New_York")
        );
        assert!(resolver.resolve("Nowhere/Special").is_none());
    }

    #[test]
    fn every_windows_mapping_names_a_known_zone() {
        for (windows, iana) in WINDOWS_ZONES {
            assert!(TimeZone::get(iana).is_ok(), "{windows} -> {iana}");
        }
        assert!(WINDOWS_ZONES.windows(2).all(|pair| pair[0].0 < pair[1].0));
        for (legacy, canonical) in LEGACY_NAMES {
            assert!(TimeZone::get(canonical).is_ok(), "{legacy} -> {canonical}");
        }
    }

    #[test]
    fn evaluates_embedded_vtimezones_like_the_iana_zone() {
        let (resolver, diagnostics) = resolver();
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert!(diagnostics[0].message.contains("TZOFFSETFROM"));
        let custom = resolver.resolve("Custom Berlin").unwrap();
        assert_eq!(custom.source, ZoneSource::Embedded);
        let berlin = resolver.resolve("Europe/Berlin").unwrap();
        for local in [
            datetime(2026, 1, 15, 12, 0, 0, 0),
            datetime(2026, 7, 15, 12, 0, 0, 0),
            // In the spring-forward gap: both move forward to 03:30 CEST.
            datetime(2026, 3, 29, 2, 30, 0, 0),
            // Repeated in the fall: both take the first (CEST) occurrence.
            datetime(2026, 10, 25, 2, 30, 0, 0),
            datetime(2030, 3, 31, 1, 59, 59, 0),
        ] {
            assert_eq!(
                custom.to_timestamp(local).map(iso),
                berlin.to_timestamp(local).map(iso),
                "{local}"
            );
        }
        assert_eq!(
            iso(custom
                .to_timestamp(datetime(2026, 3, 29, 2, 30, 0, 0))
                .unwrap()),
            "2026-03-29T01:30:00Z"
        );
        assert_eq!(
            iso(custom
                .to_timestamp(datetime(2026, 10, 25, 2, 30, 0, 0))
                .unwrap()),
            "2026-10-25T00:30:00Z"
        );
        let instant: Timestamp = "2026-07-01T10:00:00Z".parse().unwrap();
        assert_eq!(
            custom.to_civil(instant),
            Some(datetime(2026, 7, 1, 12, 0, 0, 0))
        );
    }

    #[test]
    fn parses_offsets() {
        assert_eq!(parse_offset("+0100"), Ok(3600));
        assert_eq!(parse_offset("-0530"), Ok(-19800));
        assert_eq!(parse_offset("+053045"), Ok(19845));
        for invalid in ["0100", "+1", "+0160", "+01:00", ""] {
            assert!(parse_offset(invalid).is_err(), "{invalid}");
        }
    }
}
