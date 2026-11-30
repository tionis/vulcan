//! The person panel: for a note about a person, the matching contacts in
//! the readable contact sources and the upcoming events of the readable
//! calendar sources that have them as organizer or attendee.

use jiff::tz::TimeZone;
use jiff::Timestamp;
use serde::Serialize;
use serde_json::Value;
use vulcan_core::pim::contentline::Document;
use vulcan_core::pim::ical::project;
use vulcan_core::pim::identity::disambiguate_uids;
use vulcan_core::pim::occurrences::{occurrences, Occurrence, Window, DEFAULT_SERIES_LIMIT};
use vulcan_core::pim::tz::ZoneResolver;
use vulcan_core::{PermissionGuard, VaultConfig, VaultPaths};

use super::query::SourceContact;
use crate::AppError;

#[derive(Debug, Clone, Serialize)]
pub struct PersonEvent {
    pub source: String,
    #[serde(flatten)]
    pub occurrence: Occurrence,
}

#[derive(Debug, Clone, Serialize)]
pub struct PersonPanel {
    pub path: String,
    /// The addresses the note gives (`email`, `emails`, `mail`).
    pub emails: Vec<String>,
    /// Contacts matching by address, else by name.
    pub contacts: Vec<SourceContact>,
    /// Their events in `[from, to)`.
    pub events: Vec<PersonEvent>,
    pub reproducible: bool,
}

/// The panel for the note at `path`, which `guard` must be able to read.
pub fn person_panel(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &impl PermissionGuard,
    path: &str,
    from: Timestamp,
    to: Timestamp,
    zone: &TimeZone,
) -> Result<PersonPanel, AppError> {
    guard.check_read_path(path).map_err(AppError::operation)?;
    let index =
        vulcan_core::properties::load_note_index_with_filter(paths, Some(&guard.read_filter()))
            .map_err(AppError::operation)?;
    let note = index
        .values()
        .find(|note| note.document_path == path)
        .ok_or_else(|| AppError::operation(format!("`{path}` is not an indexed note")))?;
    let emails: Vec<String> = ["email", "emails", "mail"]
        .iter()
        .filter_map(|key| note.properties.get(*key))
        .flat_map(|value| match value {
            Value::String(text) => vec![text.trim().to_lowercase()],
            Value::Array(items) => items
                .iter()
                .filter_map(Value::as_str)
                .map(|text| text.trim().to_lowercase())
                .collect(),
            _ => Vec::new(),
        })
        .filter(|email| !email.is_empty())
        .collect();
    let mut names = vec![note.file_name.to_lowercase()];
    if let Some(title) = note.properties.get("title").and_then(Value::as_str) {
        names.push(title.to_lowercase());
    }
    names.extend(note.aliases.iter().map(|alias| alias.to_lowercase()));

    let all = super::query::search_contacts(paths, config, guard, "", None, usize::MAX)?;
    let by_email: Vec<SourceContact> = all
        .iter()
        .filter(|row| {
            row.contact
                .emails
                .iter()
                .any(|email| emails.contains(&email.value.trim().to_lowercase()))
        })
        .cloned()
        .collect();
    let contacts = if by_email.is_empty() {
        all.into_iter()
            .filter(|row| {
                row.contact
                    .display_name()
                    .is_some_and(|name| names.contains(&name.to_lowercase()))
            })
            .collect()
    } else {
        by_email
    };

    // Everyone's addresses: the note's and its contacts'.
    let mut addresses = emails.clone();
    for row in &contacts {
        addresses.extend(
            row.contact
                .emails
                .iter()
                .map(|email| email.value.trim().to_lowercase()),
        );
    }
    let mut events = person_events(paths, config, guard, &addresses, from, to, zone)?;
    events.sort_by_key(|event| event.occurrence.span);
    Ok(PersonPanel {
        path: path.to_string(),
        emails,
        contacts,
        events,
        reproducible: false,
    })
}

/// The occurrences in `[from, to)` of readable calendar events whose
/// organizer or an attendee has one of `addresses`.
fn person_events(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &impl PermissionGuard,
    addresses: &[String],
    from: Timestamp,
    to: Timestamp,
    zone: &TimeZone,
) -> Result<Vec<PersonEvent>, AppError> {
    let window = Window {
        from,
        to,
        zone: zone.clone(),
        series_limit: DEFAULT_SERIES_LIMIT,
    };
    let mut events = Vec::new();
    if addresses.is_empty() {
        return Ok(events);
    }
    for (name, route) in super::reference_routes(config) {
        if route.connector == vulcan_core::config::IntegrationConnectorConfig::Carddav
            || !route.enabled
            || guard.check_source_read(name).is_err()
        {
            continue;
        }
        let Some(replica) =
            super::replica::Replica::open_read_only(&super::replica::replica_path(paths, name))
        else {
            continue;
        };
        for resource in replica.resources()? {
            let Ok(text) = String::from_utf8(resource.body) else {
                continue;
            };
            let document = Document::parse(&text);
            let (mut calendar, roots) = project(&document);
            disambiguate_uids(&mut calendar);
            let involved = |address: &str| {
                let address = address.trim();
                let address = address
                    .strip_prefix("mailto:")
                    .or_else(|| address.strip_prefix("MAILTO:"))
                    .unwrap_or(address)
                    .to_lowercase();
                addresses.contains(&address)
            };
            let uids: Vec<Option<String>> = calendar
                .events
                .iter()
                .filter(|event| {
                    event.organizer.as_deref().is_some_and(involved)
                        || event
                            .attendees
                            .iter()
                            .any(|attendee| involved(&attendee.address))
                })
                .map(|event| event.uid.clone())
                .collect();
            calendar.events.retain(|event| uids.contains(&event.uid));
            if calendar.events.is_empty() {
                continue;
            }
            let (zones, _) = ZoneResolver::from_calendar(&document, &roots);
            events.extend(
                occurrences(&calendar, &zones, &window)
                    .occurrences
                    .into_iter()
                    .map(|occurrence| PersonEvent {
                        source: name.clone(),
                        occurrence,
                    }),
            );
        }
    }
    Ok(events)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::pim::replica::{replica_path, Replica, Resource};
    use vulcan_core::{scan_vault, ProfilePermissionGuard, ScanMode};

    #[test]
    fn a_person_note_shows_its_contact_and_meetings() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let paths = VaultPaths::new(root);
        vulcan_core::initialize_vulcan_dir(&paths).unwrap();
        fs::write(
            paths.config_file(),
            "[integrations.routes.team]\nconnector = \"webcal\"\nprofile = \"team\"\ndirection = \"pull\"\nauthority = \"remote\"\n\
             [integrations.routes.people]\nconnector = \"carddav\"\nprofile = \"people\"\ndirection = \"pull\"\nauthority = \"remote\"\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("People")).unwrap();
        fs::write(
            root.join("People/Kim.md"),
            "---\nemail: kim@example.invalid\n---\n",
        )
        .unwrap();
        fs::write(root.join("People/Sam.md"), "Sam has no address.\n").unwrap();
        for (name, body) in [
            ("team", "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:review\r\nDTSTART:20261203T120000Z\r\nSUMMARY:Design review\r\nATTENDEE;CN=Kim:mailto:KIM@example.invalid\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:other\r\nDTSTART:20261204T120000Z\r\nSUMMARY:Unrelated\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"),
            ("people", "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:kim\r\nFN:Kim Lee\r\nEMAIL:kim@example.invalid\r\nEND:VCARD\r\nBEGIN:VCARD\r\nVERSION:4.0\r\nUID:sam\r\nFN:Sam\r\nEND:VCARD\r\n"),
        ] {
            Replica::open(&replica_path(&paths, name))
                .unwrap()
                .replace_all(
                    &[Resource {
                        href: "item".into(),
                        etag: None,
                        body: body.as_bytes().to_vec(),
                    }],
                    &[],
                )
                .unwrap();
        }
        scan_vault(&paths, ScanMode::Full).unwrap();
        let config = vulcan_core::load_vault_config(&paths).config;
        let guard = ProfilePermissionGuard::new(
            &paths,
            vulcan_core::resolve_permission_profile(&paths, None).unwrap(),
        );
        let window = (
            "2026-12-01T00:00:00Z".parse().unwrap(),
            "2026-12-31T00:00:00Z".parse().unwrap(),
        );
        let kim = person_panel(
            &paths,
            &config,
            &guard,
            "People/Kim.md",
            window.0,
            window.1,
            &TimeZone::UTC,
        )
        .unwrap();
        assert_eq!(kim.contacts[0].contact.uid.as_deref(), Some("kim"));
        assert_eq!(kim.events.len(), 1);
        assert_eq!(
            kim.events[0].occurrence.summary.as_deref(),
            Some("Design review")
        );
        let sam = person_panel(
            &paths,
            &config,
            &guard,
            "People/Sam.md",
            window.0,
            window.1,
            &TimeZone::UTC,
        )
        .unwrap();
        assert_eq!(
            sam.contacts[0].contact.uid.as_deref(),
            Some("sam"),
            "matched by name"
        );
        assert!(sam.events.is_empty());
        assert!(person_panel(
            &paths,
            &config,
            &guard,
            "Missing.md",
            window.0,
            window.1,
            &TimeZone::UTC
        )
        .is_err());
    }
}
