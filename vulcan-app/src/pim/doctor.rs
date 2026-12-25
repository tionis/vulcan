//! `vulcan doctor` checks over the reference-source replicas of this device:
//! sources that are stale or failing, and UIDs held twice within one source
//! or across sources (for example a feed read as `webcal` that a server job
//! also mirrors into a `CalDAV` calendar, so its events show twice).
//!
//! Only enabled sources the profile may read are checked; the others are
//! left out as if they did not exist. Nothing here refreshes or writes.

use std::collections::{BTreeMap, BTreeSet};

use vulcan_core::config::{IntegrationConnectorConfig, VaultConfig};
use vulcan_core::pim::contentline::Document;
use vulcan_core::pim::identity::disambiguate_uids;
use vulcan_core::{DoctorDiagnosticIssue, PermissionGuard, VaultPaths};

use super::replica::{meta, replica_path, Replica};
use super::sources::{reference_routes, route_max_age_seconds, route_poll_bounds_seconds};
use crate::AppError;

/// A source is stale when its last successful refresh is older than this
/// many times the longer of its `max_age_seconds` and `poll_max_seconds`:
/// by then neither the daemon's watcher nor refresh on read has kept it up.
pub const STALE_FACTOR: u64 = 4;

/// How many example UIDs an issue names.
const EXAMPLES: usize = 3;

pub const STALE_SOURCE: &str = "stale-source";
pub const SOURCE_REFRESH_FAILED: &str = "source-refresh-failed";
pub const DUPLICATE_SOURCE_UID: &str = "duplicate-source-uid";

/// The doctor issues of the sources `guard` may read under the vault's
/// configuration, as of now.
pub fn vault_source_doctor_issues(
    paths: &VaultPaths,
    guard: &impl PermissionGuard,
) -> Result<Vec<DoctorDiagnosticIssue>, AppError> {
    let config = vulcan_core::load_vault_config(paths).config;
    source_doctor_issues(paths, &config, guard, super::sources::unix_seconds())
}

/// The doctor issues of the sources `guard` may read, as of `now` (Unix
/// seconds).
pub fn source_doctor_issues(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &impl PermissionGuard,
    now: u64,
) -> Result<Vec<DoctorDiagnosticIssue>, AppError> {
    let mut issues = Vec::new();
    // Per kind (events, contacts), each UID and the sources holding it.
    let mut holders: [BTreeMap<String, BTreeSet<&str>>; 2] = Default::default();
    for (name, route) in reference_routes(config)
        .filter(|(name, route)| route.enabled && guard.check_source_read(name).is_ok())
    {
        let Some(replica) = Replica::open_read_only(&replica_path(paths, name)) else {
            // Never refreshed on this device: nothing to judge yet.
            continue;
        };
        if let Some(error) = replica.meta(meta::LAST_ERROR)? {
            issues.push(issue(
                SOURCE_REFRESH_FAILED,
                format!(
                    "source `{name}`: the last refresh failed ({error}), so it answers from older data; \
                     check its URL and credentials, then run `vulcan calendar refresh {name}`"
                ),
            ));
        }
        let refreshed: Option<u64> = replica
            .meta(meta::REFRESHED)?
            .and_then(|value| value.parse().ok());
        let limit =
            STALE_FACTOR * route_max_age_seconds(route).max(route_poll_bounds_seconds(route).1);
        if let Some(refreshed) = refreshed {
            let age = now.saturating_sub(refreshed);
            if age > limit {
                issues.push(issue(
                    STALE_SOURCE,
                    format!(
                        "source `{name}`: last refreshed {} ago, more than {} allows; run \
                         `vulcan calendar refresh {name}`, and if the daemon should keep it \
                         current, check `vulcan daemon status`",
                        duration(age),
                        duration(limit),
                    ),
                ));
            }
        }
        let contacts = route.connector == IntegrationConnectorConfig::Carddav;
        let mut items: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for resource in replica.resources()? {
            let Ok(text) = std::str::from_utf8(&resource.body) else {
                continue;
            };
            for uid in resource_uids(text, contacts) {
                items.entry(uid).or_default().insert(resource.href.clone());
            }
        }
        let repeated: Vec<&String> = items
            .iter()
            .filter(|(_, hrefs)| hrefs.len() > 1)
            .map(|(uid, _)| uid)
            .collect();
        if !repeated.is_empty() {
            issues.push(issue(
                DUPLICATE_SOURCE_UID,
                format!(
                    "source `{name}` holds {} in more than one item ({}): the server stores \
                     copies; delete the extra copies on the server, then run \
                     `vulcan calendar refresh {name}`",
                    count(repeated.len()),
                    examples(repeated.into_iter()),
                ),
            ));
        }
        for uid in items.into_keys() {
            holders[usize::from(contacts)]
                .entry(uid)
                .or_default()
                .insert(name.as_str());
        }
    }
    for holders in holders {
        // Each pair of sources and the UIDs both hold.
        let mut shared: BTreeMap<(&str, &str), Vec<String>> = BTreeMap::new();
        for (uid, sources) in holders {
            let sources: Vec<&str> = sources.into_iter().collect();
            for (index, first) in sources.iter().enumerate() {
                for second in &sources[index + 1..] {
                    shared.entry((first, second)).or_default().push(uid.clone());
                }
            }
        }
        for ((first, second), uids) in shared {
            issues.push(issue(
                DUPLICATE_SOURCE_UID,
                format!(
                    "sources `{first}` and `{second}` both hold {} ({}): one collection is \
                     probably read twice, for example as a `webcal` feed and through CalDAV, \
                     so its items show twice; disable one of the routes (`enabled = false`)",
                    count(uids.len()),
                    examples(uids.iter()),
                ),
            ));
        }
    }
    Ok(issues)
}

/// The UIDs of one resource: series masters and standalone events after the
/// replica's own disambiguation (a feed reusing one UID for unrelated events
/// is not a duplicate), or contacts.
fn resource_uids(text: &str, contacts: bool) -> BTreeSet<String> {
    let document = Document::parse(text);
    if contacts {
        return vulcan_core::pim::vcard::project(&document)
            .contacts
            .into_iter()
            .filter_map(|contact| contact.uid)
            .collect();
    }
    let (mut calendar, _) = vulcan_core::pim::ical::project(&document);
    disambiguate_uids(&mut calendar);
    calendar
        .events
        .into_iter()
        .filter(|event| event.recurrence_id.is_none())
        .filter_map(|event| event.uid)
        .collect()
}

fn issue(code: &str, message: String) -> DoctorDiagnosticIssue {
    DoctorDiagnosticIssue {
        message,
        code: Some(code.to_string()),
        ..DoctorDiagnosticIssue::default()
    }
}

fn count(uids: usize) -> String {
    if uids == 1 {
        "1 UID".to_string()
    } else {
        format!("{uids} UIDs")
    }
}

fn examples<'a>(uids: impl Iterator<Item = &'a String>) -> String {
    let mut uids = uids.peekable();
    let mut shown: Vec<String> = uids
        .by_ref()
        .take(EXAMPLES)
        .map(|uid| format!("`{uid}`"))
        .collect();
    if uids.peek().is_some() {
        shown.push("…".to_string());
    }
    format!("for example {}", shown.join(", "))
}

/// A duration as whole days, hours or minutes.
fn duration(seconds: u64) -> String {
    let (value, unit) = if seconds >= 86_400 {
        (seconds / 86_400, "day")
    } else if seconds >= 3_600 {
        (seconds / 3_600, "hour")
    } else {
        (seconds / 60, "minute")
    };
    format!("{value} {unit}{}", if value == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pim::replica::Resource;
    use vulcan_core::config::{
        IntegrationRouteAuthorityConfig, IntegrationRouteConfig, IntegrationRouteDirectionConfig,
    };

    const NOW: u64 = 1_796_083_200;

    fn route(connector: IntegrationConnectorConfig) -> IntegrationRouteConfig {
        IntegrationRouteConfig {
            connector,
            profile: "p".into(),
            direction: IntegrationRouteDirectionConfig::Pull,
            authority: IntegrationRouteAuthorityConfig::Remote,
            enabled: true,
            ..IntegrationRouteConfig::default()
        }
    }

    fn event(uid: &str, start: &str) -> String {
        format!("BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART:{start}\r\nSUMMARY:{uid}\r\nEND:VEVENT\r\n")
    }

    fn calendar(events: &[String]) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{}END:VCALENDAR\r\n",
            events.concat()
        )
    }

    fn store(
        paths: &VaultPaths,
        name: &str,
        resources: &[(&str, String)],
        refreshed: u64,
        error: Option<&str>,
    ) {
        let refreshed = refreshed.to_string();
        Replica::open(&replica_path(paths, name))
            .unwrap()
            .replace_all(
                &resources
                    .iter()
                    .map(|(href, body)| Resource {
                        href: (*href).to_string(),
                        etag: None,
                        body: body.as_bytes().to_vec(),
                    })
                    .collect::<Vec<_>>(),
                &[
                    (meta::REFRESHED, Some(refreshed.as_str())),
                    (meta::LAST_ERROR, error),
                ],
            )
            .unwrap();
    }

    fn guard(paths: &VaultPaths, profile: &str) -> vulcan_core::ProfilePermissionGuard {
        vulcan_core::ProfilePermissionGuard::new(
            paths,
            vulcan_core::resolve_permission_profile(paths, Some(profile)).unwrap(),
        )
    }

    fn codes(issues: &[DoctorDiagnosticIssue]) -> Vec<&str> {
        issues
            .iter()
            .map(|issue| issue.code.as_deref().unwrap())
            .collect()
    }

    #[test]
    fn stale_and_failing_sources_are_reported_with_a_fix() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        let mut config = VaultConfig::default();
        for name in ["fresh", "old", "failing", "never"] {
            config
                .integrations
                .routes
                .insert(name.into(), route(IntegrationConnectorConfig::Caldav));
        }
        let mut quiet = route(IntegrationConnectorConfig::Caldav);
        quiet.max_age_seconds = Some(86_400);
        config.integrations.routes.insert("quiet".into(), quiet);
        let body = || calendar(&[event("a", "20261201T120000Z")]);
        // CalDAV defaults: max_age 300 s, poll_max 900 s, so stale after an hour.
        store(&paths, "fresh", &[("a.ics", body())], NOW - 3_000, None);
        store(&paths, "old", &[("a.ics", body())], NOW - 7_200, None);
        store(
            &paths,
            "failing",
            &[("a.ics", body())],
            NOW - 60,
            Some("HTTP 401"),
        );
        store(&paths, "quiet", &[("a.ics", body())], NOW - 7_200, None);
        let issues =
            source_doctor_issues(&paths, &config, &guard(&paths, "unrestricted"), NOW).unwrap();
        // `a` in every source is reported too; look at the freshness issues.
        let freshness: Vec<_> = issues
            .iter()
            .filter(|issue| issue.code.as_deref() != Some(DUPLICATE_SOURCE_UID))
            .collect();
        assert_eq!(freshness.len(), 2, "{issues:#?}");
        assert_eq!(freshness[0].code.as_deref(), Some(SOURCE_REFRESH_FAILED));
        assert!(freshness[0].message.contains("source `failing`"));
        assert!(freshness[0].message.contains("HTTP 401"));
        assert!(freshness[0]
            .message
            .contains("vulcan calendar refresh failing"));
        assert_eq!(freshness[1].code.as_deref(), Some(STALE_SOURCE));
        assert!(
            freshness[1]
                .message
                .contains("source `old`: last refreshed 2 hours ago, more than 1 hour allows"),
            "{}",
            freshness[1].message
        );
    }

    #[test]
    fn duplicate_uids_within_and_across_sources_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        let mut config = VaultConfig::default();
        config
            .integrations
            .routes
            .insert("dav".into(), route(IntegrationConnectorConfig::Caldav));
        config
            .integrations
            .routes
            .insert("feed".into(), route(IntegrationConnectorConfig::Webcal));
        config
            .integrations
            .routes
            .insert("people".into(), route(IntegrationConnectorConfig::Carddav));
        store(
            &paths,
            "dav",
            &[
                ("one.ics", calendar(&[event("talk", "20261201T120000Z")])),
                ("two.ics", calendar(&[event("talk", "20261201T120000Z")])),
                ("three.ics", calendar(&[event("kim", "20261202T120000Z")])),
            ],
            NOW,
            None,
        );
        // A feed reusing one UID for unrelated events is not a duplicate;
        // the replica gives each its own.
        store(
            &paths,
            "feed",
            &[(
                "feed",
                calendar(&[
                    event("talk", "20261201T120000Z"),
                    event("reused", "20261203T120000Z"),
                    event("reused", "20261204T120000Z"),
                ]),
            )],
            NOW,
            None,
        );
        // A contact UID equal to an event UID is no duplicate either.
        store(
            &paths,
            "people",
            &[(
                "kim.vcf",
                "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:kim\r\nFN:Kim\r\nEND:VCARD\r\n".to_string(),
            )],
            NOW,
            None,
        );
        let issues =
            source_doctor_issues(&paths, &config, &guard(&paths, "unrestricted"), NOW).unwrap();
        assert_eq!(codes(&issues), [DUPLICATE_SOURCE_UID, DUPLICATE_SOURCE_UID]);
        assert!(
            issues[0]
                .message
                .starts_with("source `dav` holds 1 UID in more than one item (for example `talk`)"),
            "{}",
            issues[0].message
        );
        assert!(
            issues[1]
                .message
                .starts_with("sources `dav` and `feed` both hold 1 UID (for example `talk`)"),
            "{}",
            issues[1].message
        );
        assert!(issues[1].message.contains("enabled = false"));
    }

    #[test]
    fn hidden_and_disabled_sources_are_not_checked() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(paths.vulcan_dir()).unwrap();
        std::fs::write(
            paths.config_file(),
            "[permissions.profiles.dav_only]\nread = \"all\"\nsources = { read = [\"dav\"] }\n",
        )
        .unwrap();
        let mut config = VaultConfig::default();
        for name in ["dav", "hidden"] {
            config
                .integrations
                .routes
                .insert(name.into(), route(IntegrationConnectorConfig::Caldav));
        }
        let mut off = route(IntegrationConnectorConfig::Caldav);
        off.enabled = false;
        config.integrations.routes.insert("off".into(), off);
        let body = || calendar(&[event("talk", "20261201T120000Z")]);
        store(&paths, "dav", &[("a.ics", body())], NOW, None);
        store(&paths, "hidden", &[("a.ics", body())], 0, Some("HTTP 500"));
        store(&paths, "off", &[("a.ics", body())], 0, None);
        // Unrestricted sees the shared UID and the hidden source's problems.
        let all =
            source_doctor_issues(&paths, &config, &guard(&paths, "unrestricted"), NOW).unwrap();
        assert_eq!(
            codes(&all),
            [SOURCE_REFRESH_FAILED, STALE_SOURCE, DUPLICATE_SOURCE_UID]
        );
        // A profile reading only `dav` sees nothing of `hidden`, and `off` is
        // never checked.
        let limited =
            source_doctor_issues(&paths, &config, &guard(&paths, "dav_only"), NOW).unwrap();
        assert!(limited.is_empty(), "{limited:#?}");
    }
}
