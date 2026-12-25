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
use vulcan_core::{PermissionGuard, VaultPaths};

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
    /// Why the last refresh failed, so the data may be older than expected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// The replica's generation, which grows with every refresh that changed
    /// something: views that keep what they read refetch when it moves.
    pub generation: u64,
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
    /// Open tasks of task-list sources due (else starting) in the window.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<SourceTask>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<SourceDiagnostic>,
}

/// One task (a `VTODO` instance) and the task-list source it came from.
#[derive(Debug, Clone, Serialize)]
pub struct SourceTask {
    pub source: String,
    #[serde(flatten)]
    pub task: vulcan_core::pim::todos::TaskInstance,
}

/// The occurrences in `[from, to)` of every enabled calendar source `guard`
/// may read, or of the named ones (an error if one is not readable). Contact
/// sources are skipped.
#[allow(clippy::too_many_arguments)]
pub fn source_agenda(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &impl PermissionGuard,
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
                route.enabled && guard.check_source_read(name).is_ok()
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
        guard.check_source_read(name).map_err(AppError::operation)?;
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
        tasks: Vec::new(),
        diagnostics: Vec::new(),
    };
    for name in calendars {
        let (freshness, replica) = open_source(paths, name)?;
        agenda.sources.push(freshness);
        let Some(replica) = replica else {
            continue;
        };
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
    agenda.tasks.sort_by_key(|row| row.task.at);
    Ok(agenda)
}

/// Source `name`'s freshness and its replica, which is `None` when the
/// source was never refreshed on this device.
pub(crate) fn open_source(
    paths: &VaultPaths,
    name: &str,
) -> Result<(SourceFreshness, Option<Replica>), AppError> {
    let Some(replica) = Replica::open_read_only(&replica_path(paths, name)) else {
        return Ok((
            SourceFreshness {
                source: name.to_string(),
                refreshed_unix_seconds: None,
                last_error: None,
                generation: 0,
            },
            None,
        ));
    };
    let freshness = SourceFreshness {
        source: name.to_string(),
        refreshed_unix_seconds: replica
            .meta(meta::REFRESHED)?
            .and_then(|value| value.parse().ok()),
        last_error: replica.meta(meta::LAST_ERROR)?,
        generation: replica.generation()?,
    };
    Ok((freshness, Some(replica)))
}

/// A projection diagnostic as a source diagnostic, with its line.
pub(crate) fn source_diagnostic(
    source: &str,
    diagnostic: &vulcan_core::pim::contentline::Diagnostic,
) -> SourceDiagnostic {
    let message = if diagnostic.line == 0 {
        diagnostic.message.clone()
    } else {
        format!("line {}: {}", diagnostic.line, diagnostic.message)
    };
    SourceDiagnostic {
        source: source.to_string(),
        message,
    }
}

/// The generation and freshness of every enabled calendar and contact source
/// `guard` may read, without reading their items: the cheap poll behind live
/// views, which refetch what they show when a generation moves. Sources the
/// profile may not read are left out, exactly like sources that do not exist.
pub fn source_generations(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &impl PermissionGuard,
) -> Result<Vec<SourceFreshness>, AppError> {
    reference_routes(config)
        .filter(|(name, route)| route.enabled && guard.check_source_read(name).is_ok())
        .map(|(name, _)| open_source(paths, name).map(|(freshness, _)| freshness))
        .collect()
}

/// One `VEVENT` of a calendar source: a series master or one override.
#[derive(Debug, Clone, Serialize)]
pub struct SourceEvent {
    pub source: String,
    #[serde(flatten)]
    pub event: vulcan_core::pim::ical::Event,
    /// Readable notes with a `reference` binding to this event (or this
    /// occurrence, for an override).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub linked_notes: Vec<String>,
}

/// One contact of a contact source.
#[derive(Debug, Clone, Serialize)]
pub struct SourceContact {
    pub source: String,
    #[serde(flatten)]
    pub contact: vulcan_core::pim::vcard::Contact,
    /// Readable notes with a `reference` binding to this contact.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub linked_notes: Vec<String>,
    /// Readable person notes matching the contact by email, then name.
    /// Several are ambiguous.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub person_notes: Vec<super::meeting::PersonMatch>,
}

/// The sources of `kind` (calendars or contacts) to read: `source` alone
/// (an error if it is unknown, of the other kind, or not readable), else
/// every enabled one `guard` may read.
fn readable_sources<'a>(
    config: &'a VaultConfig,
    guard: &impl PermissionGuard,
    contacts: bool,
    source: Option<&str>,
) -> Result<Vec<&'a String>, AppError> {
    let of_kind = |connector: IntegrationConnectorConfig| {
        (connector == IntegrationConnectorConfig::Carddav) == contacts
    };
    let noun = if contacts { "contact" } else { "calendar" };
    if let Some(source) = source {
        let (name, _) = reference_routes(config)
            .find(|(name, route)| name.as_str() == source && of_kind(route.connector))
            .ok_or_else(|| AppError::operation(format!("no {noun} source named `{source}`")))?;
        guard.check_source_read(name).map_err(AppError::operation)?;
        return Ok(vec![name]);
    }
    Ok(reference_routes(config)
        .filter(|(name, route)| {
            route.enabled && of_kind(route.connector) && guard.check_source_read(name).is_ok()
        })
        .map(|(name, _)| name)
        .collect())
}

/// Each UTF-8 resource text of source `name`'s replica.
fn resource_texts(paths: &VaultPaths, name: &str) -> Result<Vec<String>, AppError> {
    let Some(replica) = Replica::open_read_only(&replica_path(paths, name)) else {
        return Ok(Vec::new());
    };
    Ok(replica
        .resources()?
        .into_iter()
        .filter_map(|resource| String::from_utf8(resource.body).ok())
        .collect())
}

/// The events (master and overrides) with UID `uid`, as the agenda reports
/// it (so a disambiguated `<uid>#<digest>` works), in the readable calendar
/// sources.
pub fn find_events(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &impl PermissionGuard,
    uid: &str,
    source: Option<&str>,
) -> Result<Vec<SourceEvent>, AppError> {
    let mut found = Vec::new();
    for name in readable_sources(config, guard, false, source)? {
        for text in resource_texts(paths, name)? {
            let (mut calendar, _) = project(&Document::parse(&text));
            disambiguate_uids(&mut calendar);
            found.extend(
                calendar
                    .events
                    .into_iter()
                    .filter(|event| event.uid.as_deref() == Some(uid))
                    .map(|event| SourceEvent {
                        source: name.clone(),
                        event,
                        linked_notes: Vec::new(),
                    }),
            );
        }
    }
    let notes = readable_bindings(paths, guard);
    for row in &mut found {
        let recurrence = row
            .event
            .recurrence_id
            .as_ref()
            .map(|value| value.civil().to_string());
        row.linked_notes = linked_notes(&notes, &row.source, uid, recurrence.as_deref());
    }
    Ok(found)
}

/// The readable notes' bindings; none when the cache cannot be read.
fn readable_bindings(
    paths: &VaultPaths,
    guard: &impl PermissionGuard,
) -> Vec<vulcan_core::bindings::NoteBindings> {
    vulcan_core::bindings::load_vault_bindings(paths, Some(&guard.read_filter()))
        .unwrap_or_default()
}

fn linked_notes(
    notes: &[vulcan_core::bindings::NoteBindings],
    source: &str,
    uid: &str,
    recurrence_id: Option<&str>,
) -> Vec<String> {
    let mut paths: Vec<String> =
        vulcan_core::bindings::notes_bound_to(notes, source, uid, recurrence_id)
            .into_iter()
            .map(|(path, _)| path.to_string())
            .collect();
    paths.dedup();
    paths
}

fn contacts_of(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &impl PermissionGuard,
    source: Option<&str>,
) -> Result<Vec<SourceContact>, AppError> {
    let mut contacts = Vec::new();
    for name in readable_sources(config, guard, true, source)? {
        for text in resource_texts(paths, name)? {
            contacts.extend(
                vulcan_core::pim::vcard::project(&Document::parse(&text))
                    .contacts
                    .into_iter()
                    .map(|contact| SourceContact {
                        source: name.clone(),
                        contact,
                        linked_notes: Vec::new(),
                        person_notes: Vec::new(),
                    }),
            );
        }
    }
    Ok(contacts)
}

/// Contacts whose name, nickname, organization, email or phone contains
/// `query` (case-insensitive; phone digits match ignoring punctuation), by
/// display name, at most `limit`.
pub fn search_contacts(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &impl PermissionGuard,
    query: &str,
    source: Option<&str>,
    limit: usize,
) -> Result<Vec<SourceContact>, AppError> {
    let needle = query.trim().to_lowercase();
    let digits: String = needle.chars().filter(char::is_ascii_digit).collect();
    let mut matches: Vec<SourceContact> = contacts_of(paths, config, guard, source)?
        .into_iter()
        .filter(|row| {
            let contact = &row.contact;
            let texts = contact
                .display_name()
                .into_iter()
                .chain(contact.nicknames.iter().cloned())
                .chain(contact.organization.iter().cloned())
                .chain(contact.emails.iter().map(|email| email.value.clone()));
            let text_match = texts
                .map(|text| text.to_lowercase())
                .any(|text| needle.is_empty() || text.contains(&needle));
            let phone_match = digits.len() >= 3
                && contact.phones.iter().any(|phone| {
                    phone
                        .value
                        .chars()
                        .filter(char::is_ascii_digit)
                        .collect::<String>()
                        .contains(&digits)
                });
            text_match || phone_match
        })
        .collect();
    matches.sort_by_key(|row| {
        row.contact
            .display_name()
            .unwrap_or_default()
            .to_lowercase()
    });
    matches.truncate(limit);
    Ok(matches)
}

/// The contacts with UID `uid` in the readable contact sources.
pub fn find_contact(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &impl PermissionGuard,
    uid: &str,
    source: Option<&str>,
) -> Result<Vec<SourceContact>, AppError> {
    let notes = readable_bindings(paths, guard);
    let index =
        vulcan_core::properties::load_note_index_with_filter(paths, Some(&guard.read_filter()))
            .unwrap_or_default();
    Ok(contacts_of(paths, config, guard, source)?
        .into_iter()
        .filter(|row| row.contact.uid.as_deref() == Some(uid))
        .map(|mut row| {
            row.linked_notes = linked_notes(&notes, &row.source, uid, None);
            let emails: Vec<String> = row
                .contact
                .emails
                .iter()
                .map(|email| email.value.clone())
                .collect();
            row.person_notes = super::meeting::person_notes(
                &index,
                &emails,
                row.contact.display_name().as_deref(),
            );
            row
        })
        .collect())
}

/// Whether source `name`'s replica holds an event (by UID as the agenda
/// reports it) or, for contact sources, a contact with `uid`; `None` when
/// the source has no replica on this device.
#[must_use]
pub fn item_exists(paths: &VaultPaths, name: &str, contacts: bool, uid: &str) -> Option<bool> {
    let replica = Replica::open_read_only(&replica_path(paths, name))?;
    let texts: Vec<String> = replica
        .resources()
        .ok()?
        .into_iter()
        .filter_map(|resource| String::from_utf8(resource.body).ok())
        .collect();
    Some(texts.iter().any(|text| {
        let document = Document::parse(text);
        if contacts {
            vulcan_core::pim::vcard::project(&document)
                .contacts
                .iter()
                .any(|contact| contact.uid.as_deref() == Some(uid))
        } else {
            let (mut calendar, _) = project(&document);
            disambiguate_uids(&mut calendar);
            calendar
                .events
                .iter()
                .any(|event| event.uid.as_deref() == Some(uid))
        }
    }))
}

/// A readable contact with a birthday that has a month and day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BirthdayContact {
    pub source: String,
    pub name: String,
    pub uid: Option<String>,
    pub year: Option<i16>,
    pub month: i8,
    pub day: i8,
}

/// Every contact with a birthday in the enabled contact sources `guard`
/// may read.
pub fn birthday_contacts(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &impl PermissionGuard,
) -> Result<Vec<BirthdayContact>, AppError> {
    Ok(contacts_of(paths, config, guard, None)?
        .into_iter()
        .filter_map(|row| {
            let birthday = row.contact.birthday?;
            Some(BirthdayContact {
                name: row
                    .contact
                    .display_name()
                    .unwrap_or_else(|| "(unnamed contact)".to_string()),
                uid: row.contact.uid.clone(),
                year: birthday.year,
                month: birthday.month?,
                day: birthday.day?,
                source: row.source,
            })
        })
        .collect())
}

/// A contact whose birthday falls on the asked-for day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SourceBirthday {
    pub source: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uid: Option<String>,
    /// The age reached that day, when the birth year is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub age: Option<i16>,
}

/// The contacts of every enabled contact source `guard` may read whose
/// birthday is `day`. A 29 February birthday counts on 28 February in other
/// years.
pub fn birthdays_on(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &impl PermissionGuard,
    day: jiff::civil::Date,
) -> Result<Vec<SourceBirthday>, AppError> {
    let leap_day_moved = day.month() == 2 && day.day() == 28 && !day.in_leap_year();
    let mut birthdays = Vec::new();
    for (name, route) in reference_routes(config) {
        if route.connector != IntegrationConnectorConfig::Carddav
            || !route.enabled
            || guard.check_source_read(name).is_err()
        {
            continue;
        }
        let Some(replica) = Replica::open_read_only(&replica_path(paths, name)) else {
            continue;
        };
        for resource in replica.resources()? {
            let Ok(text) = std::str::from_utf8(&resource.body) else {
                continue;
            };
            for contact in vulcan_core::pim::vcard::project(&Document::parse(text)).contacts {
                let Some(birthday) = contact.birthday else {
                    continue;
                };
                let (Some(month), Some(date)) = (birthday.month, birthday.day) else {
                    continue;
                };
                let matches = (month == day.month() && date == day.day())
                    || (leap_day_moved && month == 2 && date == 29);
                if !matches {
                    continue;
                }
                birthdays.push(SourceBirthday {
                    source: name.clone(),
                    name: contact
                        .display_name()
                        .unwrap_or_else(|| "(unnamed contact)".to_string()),
                    uid: contact.uid.clone(),
                    age: birthday.year.map(|year| day.year() - year),
                });
            }
        }
    }
    birthdays.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(birthdays)
}

fn expand_resource(source: &str, text: &str, window: &Window, agenda: &mut SourceAgenda) {
    let document = Document::parse(text);
    let (mut calendar, roots) = project(&document);
    disambiguate_uids(&mut calendar);
    let (zones, zone_diagnostics) = ZoneResolver::from_calendar(&document, &roots);
    let expanded = occurrences(&calendar, &zones, window);
    let tasks = vulcan_core::pim::todos::task_instances(&calendar, &zones, window);
    let diagnostics = calendar
        .diagnostics
        .iter()
        .chain(&zone_diagnostics)
        .chain(&expanded.diagnostics)
        .chain(&tasks.diagnostics);
    for diagnostic in diagnostics {
        let entry = source_diagnostic(source, diagnostic);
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
    // Tasks belong to the window they are due (else start) in, and only
    // open ones are on the agenda.
    agenda.tasks.extend(
        tasks
            .tasks
            .into_iter()
            .filter(|task| {
                task.is_open()
                    && task
                        .at
                        .is_some_and(|at| at >= window.from && at < window.to)
            })
            .map(|task| SourceTask {
                source: source.to_string(),
                task,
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

    fn guard(paths: &VaultPaths, profile: &str) -> vulcan_core::ProfilePermissionGuard {
        vulcan_core::ProfilePermissionGuard::new(
            paths,
            vulcan_core::resolve_permission_profile(paths, Some(profile)).unwrap(),
        )
    }

    fn agenda(paths: &VaultPaths, config: &VaultConfig, names: &[String]) -> SourceAgenda {
        source_agenda(
            paths,
            config,
            &guard(paths, "unrestricted"),
            names,
            "2026-12-01T00:00:00Z".parse().unwrap(),
            "2026-12-03T00:00:00Z".parse().unwrap(),
            &TimeZone::get("Europe/Berlin").unwrap(),
            1000,
        )
        .unwrap()
    }

    #[test]
    fn agenda_lists_the_open_tasks_due_in_the_window() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        let mut config = VaultConfig::default();
        config.integrations.routes.insert(
            "home".into(),
            route(IntegrationConnectorConfig::Caldav, true),
        );
        store(
            &paths,
            "home",
            "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:call\r\nSUMMARY:Call Kim\r\nDUE:20261202T100000Z\r\nEND:VTODO\r\n\
             BEGIN:VTODO\r\nUID:done\r\nSUMMARY:Done\r\nDUE:20261202T100000Z\r\nSTATUS:COMPLETED\r\nEND:VTODO\r\n\
             BEGIN:VTODO\r\nUID:later\r\nSUMMARY:Later\r\nDUE:20261210T100000Z\r\nEND:VTODO\r\n\
             BEGIN:VTODO\r\nUID:undated\r\nSUMMARY:Undated\r\nEND:VTODO\r\nEND:VCALENDAR\r\n",
        );
        let found = agenda(&paths, &config, &[]);
        let summaries: Vec<_> = found
            .tasks
            .iter()
            .map(|row| (row.source.as_str(), row.task.summary.as_deref()))
            .collect();
        assert_eq!(summaries, [("home", Some("Call Kim"))]);
        assert!(found.occurrences.is_empty());
    }

    #[test]
    fn agenda_reads_report_each_source_s_generation() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        let mut config = VaultConfig::default();
        for name in ["talks", "never"] {
            config
                .integrations
                .routes
                .insert(name.into(), route(IntegrationConnectorConfig::Webcal, true));
        }
        store(&paths, "talks", FEED);
        Replica::open(&replica_path(&paths, "talks"))
            .unwrap()
            .set_generation(7)
            .unwrap();
        let generations: Vec<_> = agenda(&paths, &config, &[])
            .sources
            .iter()
            .map(|source| (source.source.clone(), source.generation))
            .collect();
        assert_eq!(
            generations,
            [("never".to_string(), 0), ("talks".to_string(), 7)]
        );
    }

    #[test]
    fn generations_cover_readable_sources_and_hide_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(paths.vulcan_dir()).unwrap();
        std::fs::write(
            paths.config_file(),
            "[permissions.profiles.team_only]\nread = \"all\"\nsources = { read = [\"talks\"] }\n",
        )
        .unwrap();
        let mut config = VaultConfig::default();
        config.integrations.routes.insert(
            "talks".into(),
            route(IntegrationConnectorConfig::Webcal, true),
        );
        config.integrations.routes.insert(
            "people".into(),
            route(IntegrationConnectorConfig::Carddav, true),
        );
        config.integrations.routes.insert(
            "off".into(),
            route(IntegrationConnectorConfig::Webcal, false),
        );
        store(&paths, "talks", FEED);
        Replica::open(&replica_path(&paths, "talks"))
            .unwrap()
            .set_generation(3)
            .unwrap();
        let all = source_generations(&paths, &config, &guard(&paths, "unrestricted")).unwrap();
        assert_eq!(
            all.iter()
                .map(|source| (source.source.as_str(), source.generation))
                .collect::<Vec<_>>(),
            [("people", 0), ("talks", 3)]
        );
        assert_eq!(all[1].refreshed_unix_seconds, Some(1_796_083_200));
        assert_eq!(all[0].refreshed_unix_seconds, None);
        // A source the profile may not read is absent, as if it did not exist.
        let limited = source_generations(&paths, &config, &guard(&paths, "team_only")).unwrap();
        assert_eq!(
            limited
                .iter()
                .map(|source| source.source.as_str())
                .collect::<Vec<_>>(),
            ["talks"]
        );
    }

    #[test]
    fn events_and_contacts_are_found_in_readable_sources() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        let mut config = VaultConfig::default();
        config.integrations.routes.insert(
            "talks".into(),
            route(IntegrationConnectorConfig::Webcal, true),
        );
        config.integrations.routes.insert(
            "people".into(),
            route(IntegrationConnectorConfig::Carddav, true),
        );
        store(&paths, "talks", FEED);
        store(
            &paths,
            "people",
            "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:kim\r\nFN:Kim Lee\r\nORG:Example Co\r\nEMAIL:kim@example.invalid\r\nTEL:+49 (30) 1234-567\r\nEND:VCARD\r\nBEGIN:VCARD\r\nVERSION:4.0\r\nUID:ada\r\nFN:Ada\r\nEND:VCARD\r\n",
        );
        let all = guard(&paths, "unrestricted");

        let agenda = agenda(&paths, &config, &[]);
        let uid = agenda.occurrences[0].occurrence.uid.clone().unwrap();
        let events = find_events(&paths, &config, &all, &uid, None).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event.summary.as_deref(), Some("Lunch talk"));
        assert!(find_events(&paths, &config, &all, &uid, Some("people")).is_err());

        let names = |rows: Vec<SourceContact>| {
            rows.into_iter()
                .map(|row| row.contact.display_name().unwrap_or_default())
                .collect::<Vec<_>>()
        };
        let search = |query: &str| search_contacts(&paths, &config, &all, query, None, 10).unwrap();
        assert_eq!(names(search("example co")), ["Kim Lee"]);
        assert_eq!(names(search("KIM@")), ["Kim Lee"]);
        assert_eq!(names(search("301234")), ["Kim Lee"]);
        assert_eq!(names(search("")), ["Ada", "Kim Lee"]);
        assert_eq!(
            names(find_contact(&paths, &config, &all, "ada", None).unwrap()),
            ["Ada"]
        );
        let readonly = guard(&paths, "readonly");
        assert!(search_contacts(&paths, &config, &readonly, "", None, 10)
            .unwrap()
            .is_empty());
        assert!(find_contact(&paths, &config, &readonly, "ada", Some("people")).is_err());
    }

    #[test]
    fn birthdays_come_from_readable_contact_sources() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        let mut config = VaultConfig::default();
        config.integrations.routes.insert(
            "people".into(),
            route(IntegrationConnectorConfig::Carddav, true),
        );
        store(
            &paths,
            "people",
            "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:kim\r\nFN:Kim\r\nBDAY:19900301\r\nEND:VCARD\r\nBEGIN:VCARD\r\nVERSION:3.0\r\nFN:Lee\r\nBDAY:--0301\r\nEND:VCARD\r\nBEGIN:VCARD\r\nVERSION:4.0\r\nFN:Leap\r\nBDAY:20000229\r\nEND:VCARD\r\n",
        );
        let all = guard(&paths, "unrestricted");
        let march = birthdays_on(&paths, &config, &all, jiff::civil::date(2027, 3, 1)).unwrap();
        let names: Vec<_> = march
            .iter()
            .map(|birthday| (birthday.name.as_str(), birthday.age))
            .collect();
        assert_eq!(names, [("Kim", Some(37)), ("Lee", None)]);
        assert_eq!(march[0].uid.as_deref(), Some("kim"));
        let leap = birthdays_on(&paths, &config, &all, jiff::civil::date(2027, 2, 28)).unwrap();
        assert_eq!(leap[0].name, "Leap");
        assert!(
            birthdays_on(&paths, &config, &all, jiff::civil::date(2028, 2, 28))
                .unwrap()
                .is_empty()
        );
        let hidden = birthdays_on(
            &paths,
            &config,
            &guard(&paths, "readonly"),
            jiff::civil::date(2027, 3, 1),
        )
        .unwrap();
        assert!(hidden.is_empty());
    }

    #[test]
    #[allow(clippy::too_many_lines)] // One fixture covers ordering, identity and scopes.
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

        // A profile that names no sources sees none, and naming one is refused.
        let readonly = guard(&paths, "readonly");
        let window = (
            "2026-12-01T00:00:00Z".parse().unwrap(),
            "2026-12-03T00:00:00Z".parse().unwrap(),
        );
        let hidden = source_agenda(
            &paths,
            &config,
            &readonly,
            &[],
            window.0,
            window.1,
            &TimeZone::UTC,
            10,
        )
        .unwrap();
        assert!(hidden.occurrences.is_empty() && hidden.sources.is_empty());
        let denied = source_agenda(
            &paths,
            &config,
            &readonly,
            &["work".to_string()],
            window.0,
            window.1,
            &TimeZone::UTC,
            10,
        )
        .unwrap_err()
        .to_string();
        assert!(denied.contains("source `work`"), "{denied}");

        let only_off = agenda(&paths, &config, &["off".to_string()]);
        assert_eq!(only_off.occurrences.len(), 2);
        assert!(source_agenda(
            &paths,
            &config,
            &guard(&paths, "unrestricted"),
            &["people".to_string()],
            Timestamp::UNIX_EPOCH,
            Timestamp::MAX,
            &TimeZone::UTC,
            10,
        )
        .is_err());
    }
}
