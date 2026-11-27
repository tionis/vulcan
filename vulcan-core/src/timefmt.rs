//! Time-zone lookup and strict RFC 3339 parsing over `jiff`.
//!
//! `jiff::Timestamp`'s own parser accepts the wider Temporal/ISO 8601
//! grammar (minutes-only times, a space before the offset, and so on).
//! Collections compare and validate RFC 3339 strings, so they use this.

use jiff::civil::DateTime;
use jiff::Timestamp;

/// The IANA zone `name` names, from the system database or, failing that,
/// the database compiled into Vulcan. Distributions are dropping the
/// legacy links (`US/Eastern`, `Asia/Calcutta`) from the system copy (Debian
/// moved them to `tzdata-legacy`), and jiff does not fall back on its own,
/// so a name chrono-tz accepted would stop resolving.
#[must_use]
pub fn time_zone(name: &str) -> Option<jiff::tz::TimeZone> {
    use std::sync::OnceLock;
    static BUNDLED: OnceLock<jiff::tz::TimeZoneDatabase> = OnceLock::new();
    jiff::tz::TimeZone::get(name).ok().or_else(|| {
        BUNDLED
            .get_or_init(jiff::tz::TimeZoneDatabase::bundled)
            .get(name)
            .ok()
    })
}

/// Parses `YYYY-MM-DDTHH:MM:SS[.fraction]` followed by `Z` or `±HH:MM`, as
/// RFC 3339 section 5.6 defines it and chrono's `parse_from_rfc3339` read
/// it: `T` may be `t` or a space, and `Z` may be `z`.
#[must_use]
pub fn parse_rfc3339(text: &str) -> Option<Timestamp> {
    let head = text.get(..19)?;
    let shape_ok = head.bytes().enumerate().all(|(index, byte)| match index {
        4 | 7 => byte == b'-',
        10 => matches!(byte, b'T' | b't' | b' '),
        13 | 16 => byte == b':',
        _ => byte.is_ascii_digit(),
    });
    if !shape_ok {
        return None;
    }
    let mut normalized = text.to_string();
    normalized.replace_range(10..11, "T");
    if let Some(local) = normalized
        .strip_suffix('Z')
        .or_else(|| normalized.strip_suffix('z'))
    {
        let civil = DateTime::strptime("%Y-%m-%dT%H:%M:%S%.f", local).ok()?;
        return civil
            .to_zoned(jiff::tz::TimeZone::UTC)
            .ok()
            .map(|zoned| zoned.timestamp());
    }
    let offset = normalized
        .get(normalized.len().checked_sub(6)?..)?
        .as_bytes();
    if !matches!(offset[0], b'+' | b'-') || offset[3] != b':' {
        return None;
    }
    Timestamp::strptime("%Y-%m-%dT%H:%M:%S%.f%:z", &normalized).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_zone_links_resolve_without_the_system_copy() {
        for name in [
            "US/Eastern",
            "Asia/Calcutta",
            "Europe/Berlin",
            "UTC",
            "Etc/UTC",
        ] {
            let zone = time_zone(name).unwrap_or_else(|| panic!("{name}"));
            assert_eq!(zone.iana_name(), Some(name));
        }
        assert!(time_zone("Mars/Olympus").is_none());
    }

    #[test]
    fn accepts_rfc3339_and_nothing_looser() {
        let instant = |text: &str| parse_rfc3339(text).map(|instant| instant.to_string());
        assert_eq!(
            instant("2026-06-14T08:15:00Z").as_deref(),
            Some("2026-06-14T08:15:00Z")
        );
        assert_eq!(
            instant("2026-06-14t08:15:00z").as_deref(),
            Some("2026-06-14T08:15:00Z")
        );
        assert_eq!(
            instant("2026-06-14 08:15:00Z").as_deref(),
            Some("2026-06-14T08:15:00Z")
        );
        assert_eq!(
            instant("2026-06-14T10:15:00.250+02:00").as_deref(),
            Some("2026-06-14T08:15:00.25Z")
        );
        for loose in [
            "2026-06-14T08:15Z",
            "2026-06-14T08:15:00",
            "2026-06-14T08:15:00+0200",
            "2026-6-14T08:15:00Z",
            "2026-06-14",
            "",
        ] {
            assert_eq!(parse_rfc3339(loose), None, "{loose}");
        }
    }
}
