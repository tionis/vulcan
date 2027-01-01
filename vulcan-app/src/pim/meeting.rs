//! Person notes for contacts and attendees, and "meeting note from event":
//! an explicit, import-once note bound to the event. After it is created it
//! is ordinary vault content and is never refreshed from the source.

use std::collections::HashMap;
use std::fmt::Write as _;

use serde::Serialize;
use serde_json::Value;
use vulcan_core::bindings::{load_vault_bindings, ExternalBinding};
use vulcan_core::contacts::{person_keys, PersonKeys};
use vulcan_core::pim::ical::DateValue;
use vulcan_core::properties::NoteRecord;
use vulcan_core::{PermissionGuard, VaultConfig, VaultPaths};

use crate::notes::{apply_note_create, NoteCreateReport, NoteCreateRequest};
use crate::AppError;

/// Where meeting notes go unless the caller names a folder.
pub const DEFAULT_MEETING_FOLDER: &str = "Meetings";

/// A note that stands for a person, and why it matched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PersonMatch {
    pub path: String,
    /// `email` or `name`.
    pub matched_by: &'static str,
}

/// The notes for a person with `emails` and `name`: by email address first
/// (an `email`, `emails` or `mail` property, or a VCF Contacts `EMAIL[…]`
/// key), then by name (file name, `title`, an alias, or a contact note's
/// formatted or structured name). More than one match is ambiguous, and
/// callers report it instead of choosing.
#[must_use]
pub fn person_notes<S: std::hash::BuildHasher>(
    index: &HashMap<String, NoteRecord, S>,
    emails: &[String],
    name: Option<&str>,
) -> Vec<PersonMatch> {
    let wanted: Vec<String> = emails.iter().map(|email| normalize_email(email)).collect();
    let keys: Vec<(&NoteRecord, PersonKeys)> = index
        .values()
        .map(|note| (note, note_person_keys(&note.properties)))
        .collect();
    let mut matches: Vec<PersonMatch> = keys
        .iter()
        .filter(|(_, keys)| {
            !wanted.is_empty() && keys.emails.iter().any(|email| wanted.contains(email))
        })
        .map(|(note, _)| PersonMatch {
            path: note.document_path.clone(),
            matched_by: "email",
        })
        .collect();
    if matches.is_empty() {
        if let Some(name) = name.map(str::trim).filter(|name| !name.is_empty()) {
            let name = name.to_lowercase();
            matches = keys
                .iter()
                .filter(|(note, keys)| note_names(note, keys).contains(&name))
                .map(|(note, _)| PersonMatch {
                    path: note.document_path.clone(),
                    matched_by: "name",
                })
                .collect();
        }
    }
    matches.sort_by(|left, right| left.path.cmp(&right.path));
    matches
}

fn normalize_email(email: &str) -> String {
    let email = email.trim();
    let email = email
        .strip_prefix("mailto:")
        .or_else(|| email.strip_prefix("MAILTO:"))
        .unwrap_or(email);
    email.to_lowercase()
}

/// The addresses and contact names of a note's properties.
pub(crate) fn note_person_keys(properties: &Value) -> PersonKeys {
    let frontmatter: Vec<(String, Value)> = properties.as_object().map_or_default(|object| {
        object
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    });
    person_keys(&frontmatter)
}

/// The lower-cased names a note answers to: its file name, `title`,
/// aliases, and contact names.
pub(crate) fn note_names(note: &NoteRecord, keys: &PersonKeys) -> Vec<String> {
    let mut names = vec![note.file_name.to_lowercase()];
    if let Some(title) = note.properties.get("title").and_then(Value::as_str) {
        names.push(title.to_lowercase());
    }
    names.extend(note.aliases.iter().map(|alias| alias.to_lowercase()));
    names.extend(keys.names.iter().map(|name| name.to_lowercase()));
    names
}

/// One attendee (or the organizer) of a planned meeting note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MeetingPerson {
    /// What the note writes: `[[Person]]` when one note matched, else the
    /// name or address.
    pub text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<PersonMatch>,
}

/// What `meeting_note` would create.
#[derive(Debug, Clone, Serialize)]
pub struct MeetingNotePlan {
    pub path: String,
    pub source: String,
    pub uid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub occurrence: Option<String>,
    pub title: String,
    pub start: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    pub attendees: Vec<MeetingPerson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organizer: Option<MeetingPerson>,
    /// Attendees that matched several person notes; written as plain text.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ambiguous: Vec<String>,
    #[serde(skip)]
    pub frontmatter: yaml_serde::Mapping,
    #[serde(skip)]
    pub body: String,
}

/// Plans the meeting note for event `uid` (one `occurrence` of a recurring
/// event, as `calendar agenda` reports its `recurrence_id`). Refuses when a
/// note is already bound to that event or occurrence: the note is created
/// once.
#[allow(clippy::too_many_lines)]
pub fn plan_meeting_note(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &impl PermissionGuard,
    uid: &str,
    source: Option<&str>,
    occurrence: Option<&str>,
    folder: Option<&str>,
) -> Result<MeetingNotePlan, AppError> {
    let events = super::query::find_events(paths, config, guard, uid, source)?;
    let first = events
        .first()
        .ok_or_else(|| AppError::operation(format!("no event with UID `{uid}`")))?;
    let source = first.source.clone();
    if events.iter().any(|row| row.source != source) {
        return Err(AppError::operation(format!(
            "UID `{uid}` is in several calendar sources; pass --source"
        )));
    }
    let master = events
        .iter()
        .find(|row| row.event.recurrence_id.is_none())
        .unwrap_or(first);
    let recurring = master.event.is_recurring();
    if recurring && occurrence.is_none() {
        return Err(AppError::operation(
            "this event repeats: pass the occurrence's `recurrence_id` from `calendar agenda`",
        ));
    }
    let chosen = occurrence.and_then(|wanted| {
        events.iter().find(|row| {
            row.event
                .recurrence_id
                .as_ref()
                .is_some_and(|value| value.civil().to_string() == wanted)
        })
    });
    let event = &chosen.unwrap_or(master).event;
    let (start, end) = if let (Some(wanted), None) = (occurrence, chosen) {
        // An occurrence without an override: the series' times, moved.
        let start: jiff::civil::DateTime = wanted.parse().map_err(|_| {
            AppError::operation(format!(
                "`{wanted}` is not a `recurrence_id` from the agenda"
            ))
        })?;
        let length = match (&event.start, &event.end) {
            (Some(from), Some(to)) => from.civil().until(to.civil()).ok(),
            _ => None,
        };
        let end = length.and_then(|length| start.checked_add(length).ok());
        (start.to_string(), end.map(|end| end.to_string()))
    } else {
        let start = event
            .start
            .as_ref()
            .ok_or_else(|| AppError::operation("the event has no start"))?;
        (
            date_value_text(start),
            event.end.as_ref().map(date_value_text),
        )
    };
    let date = start.get(..10).unwrap_or(&start).to_string();
    let title = event
        .summary
        .clone()
        .filter(|summary| !summary.trim().is_empty())
        .unwrap_or_else(|| "Meeting".to_string());

    let recurrence_id = occurrence.map(str::to_string);
    if let Some(existing) = bound_note(paths, &source, uid, occurrence)? {
        return Err(AppError::operation(format!(
            "{existing} is already the note for this event; meeting notes are created once"
        )));
    }

    let index =
        vulcan_core::properties::load_note_index_with_filter(paths, Some(&guard.read_filter()))
            .map_err(AppError::operation)?;
    let mut ambiguous = Vec::new();
    let mut person = |name: Option<&str>, address: &str| {
        let email = address
            .strip_prefix("mailto:")
            .or_else(|| address.strip_prefix("MAILTO:"))
            .unwrap_or(address)
            .to_string();
        let matches = person_notes(&index, std::slice::from_ref(&email), name);
        let label = name.map_or_else(|| email.clone(), str::to_string);
        let text = match matches.as_slice() {
            [only] => format!(
                "[[{}]]",
                only.path.strip_suffix(".md").unwrap_or(&only.path)
            ),
            [] => label,
            _ => {
                ambiguous.push(label.clone());
                label
            }
        };
        MeetingPerson { text, matches }
    };
    let organizer = event
        .organizer
        .as_deref()
        .map(|organizer| person(None, organizer));
    let attendees: Vec<MeetingPerson> = event
        .attendees
        .iter()
        .map(|attendee| person(attendee.name.as_deref(), &attendee.address))
        .collect();

    let folder = folder
        .unwrap_or(DEFAULT_MEETING_FOLDER)
        .trim_matches('/')
        .to_string();
    let file = format!("{date} {}", safe_file_name(&title));
    let path = if folder.is_empty() {
        format!("{file}.md")
    } else {
        format!("{folder}/{file}.md")
    };

    let binding = ExternalBinding {
        route: source.clone(),
        remote_id: uid.to_string(),
        remote_type: Some("event".to_string()),
        relation: vulcan_core::bindings::BindingRelation::Reference,
        recurrence_id: recurrence_id.clone(),
    };
    let mut frontmatter = yaml_serde::Mapping::new();
    let mut set = |key: &str, value: yaml_serde::Value| {
        frontmatter.insert(yaml_serde::Value::String(key.to_string()), value);
    };
    set("title", yaml_serde::Value::String(title.clone()));
    set("date", yaml_serde::Value::String(date));
    set("start", yaml_serde::Value::String(start.clone()));
    if let Some(end) = &end {
        set("end", yaml_serde::Value::String(end.clone()));
    }
    if let Some(location) = event.location.as_ref().filter(|text| !text.is_empty()) {
        set("location", yaml_serde::Value::String(location.clone()));
    }
    if let Some(organizer) = &organizer {
        set(
            "organizer",
            yaml_serde::Value::String(organizer.text.clone()),
        );
    }
    if !attendees.is_empty() {
        set(
            "attendees",
            yaml_serde::Value::Sequence(
                attendees
                    .iter()
                    .map(|attendee| yaml_serde::Value::String(attendee.text.clone()))
                    .collect(),
            ),
        );
    }
    set(
        "vulcan",
        yaml_serde::to_value(serde_json::json!({ "bindings": [binding.to_json()] }))
            .map_err(AppError::operation)?,
    );

    let mut body = format!("# {title}\n\n");
    if !attendees.is_empty() {
        body.push_str("## Attendees\n\n");
        for attendee in &attendees {
            let _ = writeln!(body, "- {}", attendee.text);
        }
        body.push('\n');
    }
    if let Some(description) = event
        .description
        .as_ref()
        .filter(|text| !text.trim().is_empty())
    {
        body.push_str("## Agenda\n\n");
        body.push_str(description.trim());
        body.push_str("\n\n");
    }
    body.push_str("## Notes\n\n");

    Ok(MeetingNotePlan {
        path,
        source,
        uid: uid.to_string(),
        occurrence: recurrence_id,
        title,
        start,
        end,
        attendees,
        organizer,
        ambiguous,
        frontmatter,
        body,
    })
}

/// The note bound to event `uid` of `source` (or to one `occurrence`), if
/// any: the vault holds one note per event or occurrence.
pub fn bound_note(
    paths: &VaultPaths,
    source: &str,
    uid: &str,
    occurrence: Option<&str>,
) -> Result<Option<String>, AppError> {
    let bindings = load_vault_bindings(paths, None).map_err(AppError::operation)?;
    Ok(bindings
        .iter()
        .find(|note| {
            note.bindings.iter().any(|binding| {
                binding.route == source
                    && binding.remote_id == uid
                    && binding.recurrence_id.as_deref() == occurrence
            })
        })
        .map(|note| note.path.clone()))
}

/// Creates the planned note. Fails if the path is taken.
pub fn create_meeting_note(
    paths: &VaultPaths,
    plan: &MeetingNotePlan,
    permission_profile: Option<&str>,
) -> Result<NoteCreateReport, AppError> {
    apply_note_create(
        paths,
        &NoteCreateRequest {
            path: plan.path.clone(),
            template: None,
            frontmatter: Some(plan.frontmatter.clone()),
            body: plan.body.clone(),
        },
        permission_profile,
        vulcan_core::Verbosity::Quiet,
    )
}

fn date_value_text(value: &DateValue) -> String {
    match value {
        DateValue::Date(date) => date.to_string(),
        other => other.civil().to_string(),
    }
}

/// `text` without characters file systems or wikilinks cannot take.
fn safe_file_name(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|character| {
            if matches!(
                character,
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '#' | '^' | '[' | ']'
            ) || character.is_control()
            {
                ' '
            } else {
                character
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches('.').trim();
    let limited: String = trimmed.chars().take(120).collect();
    if limited.is_empty() {
        "Meeting".to_string()
    } else {
        limited
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::pim::replica::{replica_path, Replica, Resource};
    use vulcan_core::{scan_vault, ProfilePermissionGuard, ScanMode};

    const FEED: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:review\r\nDTSTART;TZID=Europe/Berlin:20261201T140000\r\nDTEND;TZID=Europe/Berlin:20261201T150000\r\nSUMMARY:Design review: v2\r\nLOCATION:Room 1\r\nORGANIZER;CN=Kim Lee:mailto:kim@example.invalid\r\nATTENDEE;CN=Kim Lee:mailto:kim@example.invalid\r\nATTENDEE;CN=Sam:mailto:SAM@example.invalid\r\nATTENDEE;CN=Alex:mailto:alex@example.invalid\r\nDESCRIPTION:Walk through the draft.\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:standup\r\nDTSTART:20261201T090000Z\r\nDTEND:20261201T091500Z\r\nRRULE:FREQ=DAILY;COUNT=5\r\nSUMMARY:Standup\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    fn vault() -> (tempfile::TempDir, VaultPaths, VaultConfig) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let paths = VaultPaths::new(root);
        vulcan_core::initialize_vulcan_dir(&paths).unwrap();
        fs::write(
            paths.config_file(),
            "[integrations.routes.team]\nconnector = \"webcal\"\nprofile = \"team\"\ndirection = \"pull\"\nauthority = \"remote\"\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("People")).unwrap();
        fs::write(
            root.join("People/Kim Lee.md"),
            "---\nemail: Kim@Example.invalid\n---\n",
        )
        .unwrap();
        fs::write(
            root.join("People/Sam.md"),
            "---\nemails: [sam@example.invalid]\n---\n",
        )
        .unwrap();
        fs::write(root.join("People/Alex.md"), "---\ntitle: Alex\n---\n").unwrap();
        fs::write(root.join("Alex.md"), "Another Alex.\n").unwrap();
        Replica::open(&replica_path(&paths, "team"))
            .unwrap()
            .replace_all(
                &[Resource {
                    href: "feed".into(),
                    etag: None,
                    body: FEED.as_bytes().to_vec(),
                }],
                &[],
            )
            .unwrap();
        scan_vault(&paths, ScanMode::Full).unwrap();
        let config = vulcan_core::load_vault_config(&paths).config;
        (dir, paths, config)
    }

    fn guard(paths: &VaultPaths) -> ProfilePermissionGuard {
        ProfilePermissionGuard::new(
            paths,
            vulcan_core::resolve_permission_profile(paths, None).unwrap(),
        )
    }

    #[test]
    fn meeting_notes_resolve_attendees_and_bind_once() {
        let (dir, paths, config) = vault();
        let guard = guard(&paths);
        let plan = plan_meeting_note(&paths, &config, &guard, "review", None, None, None).unwrap();
        assert_eq!(plan.path, "Meetings/2026-12-01 Design review v2.md");
        assert_eq!(plan.start, "2026-12-01T14:00:00");
        assert_eq!(plan.end.as_deref(), Some("2026-12-01T15:00:00"));
        let texts: Vec<&str> = plan.attendees.iter().map(|a| a.text.as_str()).collect();
        assert_eq!(texts, ["[[People/Kim Lee]]", "[[People/Sam]]", "Alex"]);
        assert_eq!(plan.ambiguous, ["Alex"]);
        assert_eq!(plan.organizer.as_ref().unwrap().text, "[[People/Kim Lee]]");

        create_meeting_note(&paths, &plan, None).unwrap();
        let text = fs::read_to_string(dir.path().join(&plan.path)).unwrap();
        assert!(text.contains("relation: reference"), "{text}");
        assert!(
            text.contains("- '[[People/Sam]]'") || text.contains("- \"[[People/Sam]]\""),
            "{text}"
        );
        assert!(
            text.contains("## Agenda\n\nWalk through the draft."),
            "{text}"
        );
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        let again = plan_meeting_note(&paths, &config, &guard, "review", None, None, None)
            .unwrap_err()
            .to_string();
        assert!(again.contains("already the note"), "{again}");
    }

    #[test]
    fn recurring_events_need_an_occurrence() {
        let (_dir, paths, config) = vault();
        let guard = guard(&paths);
        let error = plan_meeting_note(&paths, &config, &guard, "standup", None, None, None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("repeats"), "{error}");
        let plan = plan_meeting_note(
            &paths,
            &config,
            &guard,
            "standup",
            None,
            Some("2026-12-03T09:00:00"),
            Some("Journal/Meetings/"),
        )
        .unwrap();
        assert_eq!(plan.path, "Journal/Meetings/2026-12-03 Standup.md");
        assert_eq!(plan.end.as_deref(), Some("2026-12-03T09:15:00"));
        assert_eq!(plan.occurrence.as_deref(), Some("2026-12-03T09:00:00"));
    }

    #[test]
    fn person_notes_match_email_before_name() {
        let (_dir, paths, _) = vault();
        let index = vulcan_core::properties::load_note_index_with_filter(&paths, None).unwrap();
        let by_email = person_notes(&index, &["mailto:kim@example.invalid".into()], Some("Alex"));
        assert_eq!(by_email[0].path, "People/Kim Lee.md");
        assert_eq!(by_email[0].matched_by, "email");
        let by_name = person_notes(&index, &["nobody@example.invalid".into()], Some("alex"));
        assert_eq!(by_name.len(), 2);
        assert!(by_name.iter().all(|found| found.matched_by == "name"));
    }

    #[test]
    fn contact_notes_of_either_key_format_are_person_notes() {
        let (dir, paths, config) = vault();
        let root = dir.path();
        fs::create_dir_all(root.join("Contacts")).unwrap();
        // VCF Contacts keys: the address is in `EMAIL[WORK]`, the name in `FN`.
        fs::write(
            root.join("Contacts/Alex Stone.md"),
            "---\nN.GN: Alex\nN.FN: Stone\nFN: Alex Stone\nEMAIL[WORK]: ALEX@example.invalid\nUID: urn:uuid:alex\nVERSION: \"4.0\"\n---\n#### Notes\n\n#Contact\n",
        )
        .unwrap();
        // Native keys with a typed address object and a structured name.
        fs::write(
            root.join("Contacts/rh.md"),
            "---\ngiven_name: Robin\nfamily_name: Hart\nemail:\n  - value: robin@example.invalid\n    type: work\ntags: [contact]\n---\n",
        )
        .unwrap();
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        let index = vulcan_core::properties::load_note_index_with_filter(&paths, None).unwrap();
        let alex = person_notes(&index, &["alex@example.invalid".into()], Some("Alex"));
        assert_eq!(
            alex,
            [PersonMatch {
                path: "Contacts/Alex Stone.md".into(),
                matched_by: "email"
            }]
        );
        let by_name = person_notes(&index, &[], Some("alex stone"));
        assert_eq!(by_name[0].path, "Contacts/Alex Stone.md");
        let robin = person_notes(&index, &["robin@example.invalid".into()], None);
        assert_eq!(robin[0].path, "Contacts/rh.md");
        assert_eq!(
            person_notes(&index, &[], Some("Robin Hart"))[0].path,
            "Contacts/rh.md"
        );

        // A meeting note now links Alex to the VCF Contacts note: the email
        // match wins over the two name-only `Alex` notes.
        let plan =
            plan_meeting_note(&paths, &config, &guard(&paths), "review", None, None, None).unwrap();
        let texts: Vec<&str> = plan.attendees.iter().map(|a| a.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "[[People/Kim Lee]]",
                "[[People/Sam]]",
                "[[Contacts/Alex Stone]]"
            ]
        );
        assert!(plan.ambiguous.is_empty());
    }
}
