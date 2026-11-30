//! Queries over reference-source replicas: occurrences in a window.
//!
//! Results depend on this device and on when each source was last refreshed,
//! so reports say so (`reproducible: false`) and name each source's refresh
//! time. Nothing here reads or writes vault files.

use jiff::tz::TimeZone;
use jiff::Timestamp;
use serde::Serialize;
use vulcan_core::config::{IntegrationConnectorConfig, VaultConfig};
use vulcan_core::pim::contentline::Document;
use vulcan_core::pim::ical::project;
use vulcan_core::pim::identity::disambiguate_uids;
use vulcan_core::pim::occurrences::{occurrences, Occurrence, Window};
use vulcan_core::pim::tz::ZoneResolver;
use vulcan_core::VaultPaths;

use super::replica::{meta, replica_path, Replica};
use super::sources::reference_routes;
use crate::AppError;

/// One occurrence and the source it came from.
#[derive(Debug, Clone, Serialize)]
pub struct SourceOccurrence {
    pub source: String,
    #[serde(flatten)]
    pub occurrence: Occurrence,
}

/// How current one source's data is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SourceFreshness {
    pub source: String,
    /// Unix seconds of the last successful refresh; `None` if never refreshed
    /// on this device.
    pub refreshed_unix_seconds: Option<u64>,
}

/// A problem in one source's data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SourceDiagnostic {
    pub source: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SourceAgenda {
    pub from: String,
    pub to: String,
    pub zone: String,
    /// Always `false`: replicas are device-local and refreshed at different times.
    pub reproducible: bool,
    pub sources: Vec<SourceFreshness>,
    pub occurrences: Vec<SourceOccurrence>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<SourceDiagnostic>,
}

/// The occurrences in `[from, to)` of every enabled calendar source, or of
/// the named ones. Contact sources are skipped.
pub fn source_agenda(
    paths: &VaultPaths,
    config: &VaultConfig,
    names: &[String],
    from: Timestamp,
    to: Timestamp,
    zone: &TimeZone,
    series_limit: usize,
) -> Result<SourceAgenda, AppError> {
    let calendars: Vec<&String> = reference_routes(config)
        .filter(|(_, route)| route.connector != IntegrationConnectorConfig::Carddav)
        .filter(|(name, route)| {
            if names.is_empty() {
                route.enabled
            } else {
                names.contains(name)
            }
        })
        .map(|(name, _)| name)
        .collect();
    for name in names {
        if !calendars.contains(&name) {
            return Err(AppError::operation(format!(
                "no calendar source named `{name}`"
            )));
        }
    }
    let window = Window {
        from,
        to,
        zone: zone.clone(),
        series_limit: series_limit.max(1),
    };
    let mut agenda = SourceAgenda {
        from: from.to_string(),
        to: to.to_string(),
        zone: zone.iana_name().unwrap_or("local").to_string(),
        reproducible: false,
        sources: Vec::new(),
        occurrences: Vec::new(),
        diagnostics: Vec::new(),
    };
    for name in calendars {
        let Some(replica) = Replica::open_read_only(&replica_path(paths, name)) else {
            agenda.sources.push(SourceFreshness {
                source: name.clone(),
                refreshed_unix_seconds: None,
            });
            continue;
        };
        agenda.sources.push(SourceFreshness {
            source: name.clone(),
            refreshed_unix_seconds: replica
                .meta(meta::REFRESHED)?
                .and_then(|value| value.parse().ok()),
        });
        for resource in replica.resources()? {
            let Ok(text) = std::str::from_utf8(&resource.body) else {
                agenda.diagnostics.push(SourceDiagnostic {
                    source: name.clone(),
                    message: format!("resource `{}` is not UTF-8", resource.href),
                });
                continue;
            };
            expand_resource(name, text, &window, &mut agenda);
        }
    }
    agenda.occurrences.sort_by(|left, right| {
        left.occurrence
            .span
            .cmp(&right.occurrence.span)
            .then_with(|| left.source.cmp(&right.source))
            .then_with(|| left.occurrence.summary.cmp(&right.occurrence.summary))
    });
    Ok(agenda)
}

fn expand_resource(source: &str, text: &str, window: &Window, agenda: &mut SourceAgenda) {
    let document = Document::parse(text);
    let (mut calendar, roots) = project(&document);
    disambiguate_uids(&mut calendar);
    let (zones, zone_diagnostics) = ZoneResolver::from_calendar(&document, &roots);
    let expanded = occurrences(&calendar, &zones, window);
    let diagnostics = calendar
        .diagnostics
        .iter()
        .chain(&zone_diagnostics)
        .chain(&expanded.diagnostics);
    for diagnostic in diagnostics {
        let message = if diagnostic.line == 0 {
            diagnostic.message.clone()
        } else {
            format!("line {}: {}", diagnostic.line, diagnostic.message)
        };
        let entry = SourceDiagnostic {
            source: source.to_string(),
            message,
        };
        if !agenda.diagnostics.contains(&entry) {
            agenda.diagnostics.push(entry);
        }
    }
    agenda
        .occurrences
        .extend(
            expanded
                .occurrences
                .into_iter()
                .map(|occurrence| SourceOccurrence {
                    source: source.to_string(),
                    occurrence,
                }),
        );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pim::replica::Resource;
    use vulcan_core::config::{
        IntegrationRouteAuthorityConfig, IntegrationRouteConfig, IntegrationRouteDirectionConfig,
    };

    const WORK: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:standup\r\nDTSTART;TZID=Europe/Berlin:20261201T090000\r\nDTEND;TZID=Europe/Berlin:20261201T091500\r\nRRULE:FREQ=DAILY;COUNT=3\r\nSUMMARY:Standup\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    const FEED: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:dup\r\nDTSTART:20261201T120000Z\r\nSUMMARY:Lunch talk\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:dup\r\nDTSTART:20261202T120000Z\r\nSUMMARY:Other talk\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    fn route(connector: IntegrationConnectorConfig, enabled: bool) -> IntegrationRouteConfig {
        IntegrationRouteConfig {
            connector,
            profile: "p".into(),
            direction: IntegrationRouteDirectionConfig::Pull,
            authority: IntegrationRouteAuthorityConfig::Remote,
            enabled,
            ..IntegrationRouteConfig::default()
        }
    }

    fn store(paths: &VaultPaths, name: &str, body: &str) {
        let mut replica = Replica::open(&replica_path(paths, name)).unwrap();
        replica
            .replace_all(
                &[Resource {
                    href: "feed".into(),
                    etag: None,
                    body: body.as_bytes().to_vec(),
                }],
                &[(meta::REFRESHED, Some("1796083200"))],
            )
            .unwrap();
    }

    fn agenda(paths: &VaultPaths, config: &VaultConfig, names: &[String]) -> SourceAgenda {
        source_agenda(
            paths,
            config,
            names,
            "2026-12-01T00:00:00Z".parse().unwrap(),
            "2026-12-03T00:00:00Z".parse().unwrap(),
            &TimeZone::get("Europe/Berlin").unwrap(),
            1000,
        )
        .unwrap()
    }

    #[test]
    fn merges_sources_in_time_order_with_stable_ids() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        let mut config = VaultConfig::default();
        for (name, connector, enabled) in [
            ("work", IntegrationConnectorConfig::Caldav, true),
            ("talks", IntegrationConnectorConfig::Webcal, true),
            ("never", IntegrationConnectorConfig::Webcal, true),
            ("off", IntegrationConnectorConfig::Webcal, false),
            ("people", IntegrationConnectorConfig::Carddav, true),
        ] {
            config
                .integrations
                .routes
                .insert(name.into(), route(connector, enabled));
        }
        store(&paths, "work", WORK);
        store(&paths, "talks", FEED);
        store(&paths, "off", WORK);

        let result = agenda(&paths, &config, &[]);
        assert!(!result.reproducible);
        let rows: Vec<(String, String)> = result
            .occurrences
            .iter()
            .map(|row| {
                (
                    row.source.clone(),
                    row.occurrence.summary.clone().unwrap_or_default(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("work".into(), "Standup".into()),
                ("talks".into(), "Lunch talk".into()),
                ("work".into(), "Standup".into()),
                ("talks".into(), "Other talk".into()),
            ]
        );
        // Reused UIDs were disambiguated, so no duplicate-UID diagnostic.
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        let talk_uids: Vec<_> = result
            .occurrences
            .iter()
            .filter(|row| row.source == "talks")
            .map(|row| row.occurrence.uid.clone().unwrap())
            .collect();
        assert_ne!(talk_uids[0], talk_uids[1]);
        let sources: Vec<_> = result
            .sources
            .iter()
            .map(|source| (source.source.as_str(), source.refreshed_unix_seconds))
            .collect();
        assert_eq!(
            sources,
            [
                ("never", None),
                ("talks", Some(1_796_083_200)),
                ("work", Some(1_796_083_200)),
            ]
        );

        let only_off = agenda(&paths, &config, &["off".to_string()]);
        assert_eq!(only_off.occurrences.len(), 2);
        assert!(source_agenda(
            &paths,
            &config,
            &["people".to_string()],
            Timestamp::UNIX_EPOCH,
            Timestamp::MAX,
            &TimeZone::UTC,
            10,
        )
        .is_err());
    }
}
