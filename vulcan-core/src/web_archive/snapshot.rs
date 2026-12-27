//! Archive snapshot URLs: recognizing them, the page they captured, and
//! when.

use super::ArchiveProviderId;
use chrono::{NaiveDateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};

/// The public Wayback Machine origin snapshot URLs are written with, even
/// when a device sends its API requests to another endpoint.
pub const WAYBACK_PUBLIC_BASE: &str = "https://web.archive.org";

const ARCHIVE_TODAY_HOSTS: [&str; 7] = [
    "archive.today",
    "archive.is",
    "archive.md",
    "archive.ph",
    "archive.vn",
    "archive.li",
    "archive.fo",
];

/// One snapshot an archive serves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveSnapshot {
    /// The provider that serves it; `None` for Web Gyotaku, which Vulcan
    /// recognizes but has no adapter for.
    pub provider: Option<ArchiveProviderId>,
    /// The snapshot URL as written.
    pub url: String,
    /// `YYYYMMDDhhmmss`, when the URL carries one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    /// The captured URL, when the snapshot URL carries it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

fn split_origin(url: &str) -> Option<(&str, &str)> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .or_else(|| {
            let lower = url.get(..8)?.to_ascii_lowercase();
            if lower.starts_with("https://") {
                url.get(8..)
            } else if lower.starts_with("http://") {
                url.get(7..)
            } else {
                None
            }
        })?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    Some((&rest[..end], &rest[end..]))
}

fn host_of(authority: &str) -> String {
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let host = host.split(':').next().unwrap_or(host);
    host.trim_end_matches('.')
        .trim_start_matches("www.")
        .to_ascii_lowercase()
}

/// Whether `url` points into a web archive (the Wayback Machine,
/// archive.today under any of its domains, or Web Gyotaku), so it is never
/// itself archived.
#[must_use]
pub fn is_archive_url(url: &str) -> bool {
    let Some((authority, _)) = split_origin(url) else {
        return false;
    };
    let host = host_of(authority);
    host == "web.archive.org"
        || host == "megalodon.jp"
        || host == "gyo.tc"
        || ARCHIVE_TODAY_HOSTS.contains(&host.as_str())
}

/// The snapshot `url` names, if it is an archive snapshot URL: Wayback
/// (`/web/<timestamp>[<modifier>_]/<target>`), archive.today
/// (`/<timestamp>/<target>` or a short id), or Web Gyotaku
/// (`/YYYY-MMDD-hhmm-ss/<target>`).
#[must_use]
pub fn parse_snapshot_url(url: &str) -> Option<ArchiveSnapshot> {
    let (authority, path) = split_origin(url)?;
    let host = host_of(authority);
    let path = path.strip_prefix('/')?;
    if host == "web.archive.org" {
        let rest = path.strip_prefix("web/")?;
        let (stamp, target) = rest.split_once('/')?;
        let digits: String = stamp.chars().take_while(char::is_ascii_digit).collect();
        let modifier = &stamp[digits.len()..];
        let valid_modifier = modifier.is_empty()
            || (modifier.ends_with('_')
                && modifier[..modifier.len() - 1]
                    .chars()
                    .all(|c| c.is_ascii_lowercase()));
        if !(stamp == "*" || (!digits.is_empty() && digits.len() <= 14 && valid_modifier)) {
            return None;
        }
        return Some(ArchiveSnapshot {
            provider: Some(ArchiveProviderId::Wayback),
            url: url.to_string(),
            timestamp: (digits.len() == 14).then_some(digits),
            target: web_target(target),
        });
    }
    if ARCHIVE_TODAY_HOSTS.contains(&host.as_str()) {
        let (first, rest) = path.split_once('/').unwrap_or((path, ""));
        if first.len() == 14 && first.chars().all(|c| c.is_ascii_digit()) {
            return Some(ArchiveSnapshot {
                provider: Some(ArchiveProviderId::ArchiveToday),
                url: url.to_string(),
                timestamp: Some(first.to_string()),
                target: web_target(rest),
            });
        }
        // A short id (`archive.ph/AbCd1`) names a snapshot without saying
        // of what; service pages (`/submit/`, `/newest/`, ...) are not
        // snapshots.
        if rest.is_empty()
            && (4..=10).contains(&first.len())
            && first.chars().all(|c| c.is_ascii_alphanumeric())
        {
            return Some(ArchiveSnapshot {
                provider: Some(ArchiveProviderId::ArchiveToday),
                url: url.to_string(),
                timestamp: None,
                target: None,
            });
        }
        return None;
    }
    if host == "megalodon.jp" {
        let (stamp, target) = path.split_once('/')?;
        let digits: String = stamp.chars().filter(char::is_ascii_digit).collect();
        let shape = stamp.len() == 17
            && stamp.as_bytes()[4] == b'-'
            && stamp.as_bytes()[9] == b'-'
            && stamp.as_bytes()[14] == b'-'
            && digits.len() == 14;
        if !shape {
            return None;
        }
        return Some(ArchiveSnapshot {
            provider: None,
            url: url.to_string(),
            timestamp: Some(digits),
            target: web_target(target),
        });
    }
    None
}

fn web_target(target: &str) -> Option<String> {
    let lower = target.get(..8).unwrap_or(target).to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://")).then(|| target.to_string())
}

/// A URL reduced for deciding whether a snapshot captured it: percent
/// decoded, lowercased, without scheme, `www.`, default port, or trailing
/// slashes, as the Wayback Archiver plugin compares them.
#[must_use]
pub fn normalize_url_for_comparison(url: &str) -> String {
    let decoded = percent_decode(url).to_lowercase();
    let mut rest = decoded
        .strip_prefix("https://")
        .or_else(|| decoded.strip_prefix("http://"))
        .unwrap_or(&decoded)
        .to_string();
    if let Some(stripped) = rest.strip_prefix("www.") {
        rest = stripped.to_string();
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    let authority = authority
        .strip_suffix(":80")
        .or_else(|| authority.strip_suffix(":443"))
        .unwrap_or(authority);
    format!("{authority}{tail}")
        .trim_end_matches('/')
        .to_string()
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && bytes[index + 1].is_ascii_hexdigit()
            && bytes[index + 2].is_ascii_hexdigit()
        {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("");
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                decoded.push(byte);
                index += 3;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8(decoded).unwrap_or_else(|_| text.to_string())
}

/// Whether `snapshot` captured `url` or one of `alternatives` (the URL
/// after substitution rules). A snapshot that does not say what it
/// captured matches nothing.
#[must_use]
pub fn snapshot_matches(snapshot: &ArchiveSnapshot, url: &str, alternatives: &[&str]) -> bool {
    let Some(target) = snapshot.target.as_deref() else {
        return false;
    };
    let target = normalize_url_for_comparison(target);
    std::iter::once(url)
        .chain(alternatives.iter().copied())
        .any(|candidate| normalize_url_for_comparison(candidate) == target)
}

/// Whether a snapshot taken at `timestamp` is younger than `days` days at
/// `now`. A snapshot without a timestamp is never fresh; `days == 0` means
/// any snapshot is fresh enough.
#[must_use]
pub fn snapshot_is_fresh(timestamp: Option<&str>, days: u32, now: chrono::DateTime<Utc>) -> bool {
    if days == 0 {
        return true;
    }
    let Some(taken) = timestamp
        .and_then(|stamp| NaiveDateTime::parse_from_str(stamp, "%Y%m%d%H%M%S").ok())
        .map(|naive| Utc.from_utc_datetime(&naive))
    else {
        return false;
    };
    let age = now.signed_duration_since(taken);
    age >= chrono::Duration::zero() && age < chrono::Duration::days(i64::from(days))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_archive_hosts() {
        assert!(is_archive_url(
            "https://web.archive.org/web/2020/https://a.example"
        ));
        assert!(is_archive_url("http://archive.ph/AbCd1"));
        assert!(is_archive_url("https://www.archive.today/x"));
        assert!(is_archive_url(
            "https://megalodon.jp/2024-0101-0000-00/https://a"
        ));
        assert!(!is_archive_url("https://archive.org/details/x"));
        assert!(!is_archive_url("https://example.com/web.archive.org"));
        assert!(!is_archive_url("mailto:a@web.archive.org"));
    }

    #[test]
    fn parses_wayback_snapshots() {
        let snapshot = parse_snapshot_url(
            "https://web.archive.org/web/20240102030405/https://a.example/p?q=1",
        )
        .unwrap();
        assert_eq!(snapshot.provider, Some(ArchiveProviderId::Wayback));
        assert_eq!(snapshot.timestamp.as_deref(), Some("20240102030405"));
        assert_eq!(snapshot.target.as_deref(), Some("https://a.example/p?q=1"));

        let modified =
            parse_snapshot_url("https://web.archive.org/web/20240102030405im_/http://a.example")
                .unwrap();
        assert_eq!(modified.timestamp.as_deref(), Some("20240102030405"));
        let partial =
            parse_snapshot_url("https://web.archive.org/web/2024/https://a.example").unwrap();
        assert_eq!(partial.timestamp, None);
        let wildcard =
            parse_snapshot_url("https://web.archive.org/web/*/https://a.example").unwrap();
        assert_eq!(wildcard.target.as_deref(), Some("https://a.example"));
        assert!(parse_snapshot_url("https://web.archive.org/details/x").is_none());
        assert!(parse_snapshot_url("https://web.archive.org/web/abc/https://a").is_none());
    }

    #[test]
    fn parses_archive_today_and_gyotaku_snapshots() {
        let snapshot =
            parse_snapshot_url("https://archive.ph/20240102030405/https://a.example/").unwrap();
        assert_eq!(snapshot.provider, Some(ArchiveProviderId::ArchiveToday));
        assert_eq!(snapshot.target.as_deref(), Some("https://a.example/"));
        let short = parse_snapshot_url("https://archive.md/AbCd1").unwrap();
        assert_eq!(short.target, None);
        assert!(parse_snapshot_url("https://archive.ph/submit/?url=x").is_none());
        let gyotaku =
            parse_snapshot_url("https://megalodon.jp/2024-0102-0304-05/https://a.example").unwrap();
        assert_eq!(gyotaku.provider, None);
        assert_eq!(gyotaku.timestamp.as_deref(), Some("20240102030405"));
    }

    #[test]
    fn compares_urls_loosely() {
        assert_eq!(
            normalize_url_for_comparison("HTTPS://www.Example.com:443/a%20b/"),
            "example.com/a b"
        );
        let snapshot =
            parse_snapshot_url("https://web.archive.org/web/20240102030405/http://example.com/a")
                .unwrap();
        assert!(snapshot_matches(
            &snapshot,
            "https://www.example.com/a/",
            &[]
        ));
        assert!(!snapshot_matches(&snapshot, "https://example.com/b", &[]));
        assert!(snapshot_matches(
            &snapshot,
            "https://m.example.com/a",
            &["https://example.com/a"]
        ));
    }

    #[test]
    fn freshness() {
        let now = Utc.with_ymd_and_hms(2024, 1, 10, 0, 0, 0).unwrap();
        assert!(snapshot_is_fresh(Some("20240105000000"), 7, now));
        assert!(!snapshot_is_fresh(Some("20240101000000"), 7, now));
        assert!(!snapshot_is_fresh(None, 7, now));
        assert!(!snapshot_is_fresh(Some("20241301000000"), 7, now));
        assert!(snapshot_is_fresh(None, 0, now));
    }
}
