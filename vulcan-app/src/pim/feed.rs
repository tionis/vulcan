//! The agenda feed: the task feed (`tasks.ics`) plus daily-note events,
//! events of the readable calendar sources, and birthdays from readable
//! contact sources, as one read-only iCalendar subscription.

use jiff::civil::Date;
use vulcan_core::pim::contentline::{escape_text, fold};
use vulcan_core::pim::occurrences::{OccurrenceTime, DEFAULT_SERIES_LIMIT};
use vulcan_core::{load_vault_config, PermissionGuard, ProfilePermissionGuard, VaultPaths};

use crate::tasks::{build_task_ics_export_with_guard, TaskIcsExport, TaskIcsRequest};
use crate::AppError;

/// The agenda feed for `request`'s window, read through `guard`.
pub fn build_agenda_ics_with_guard(
    paths: &VaultPaths,
    request: &TaskIcsRequest,
    guard: &ProfilePermissionGuard,
) -> Result<TaskIcsExport, AppError> {
    let mut export = build_task_ics_export_with_guard(paths, request, Some(guard))?;
    let from: Date = export.from.parse().map_err(AppError::operation)?;
    let to: Date = export.to.parse().map_err(AppError::operation)?;
    let config = load_vault_config(paths).config;
    let stamp = jiff::Timestamp::from_millisecond(vulcan_core::current_utc_timestamp_ms())
        .map_err(AppError::operation)?
        .strftime("%Y%m%dT%H%M%SZ")
        .to_string();
    let mut events = Vec::new();

    for note in vulcan_core::list_daily_note_events(paths, &export.from, &export.to)
        .map_err(AppError::operation)?
        .into_iter()
        .filter(|note| guard.check_read_path(&note.path).is_ok())
    {
        let day = note.date.replace('-', "");
        for (index, event) in note.events.iter().enumerate() {
            let mut lines = vec![
                format!("UID:daily-{day}-{index}@vulcan"),
                format!("DTSTAMP:{stamp}"),
                format!("SUMMARY:{}", escape_text(&event.title)),
            ];
            match clock(&event.start_time) {
                Some(start) => {
                    lines.push(format!("DTSTART:{day}T{start}"));
                    if let Some(end) = event.end_time.as_deref().and_then(clock) {
                        lines.push(format!("DTEND:{day}T{end}"));
                    }
                }
                None => lines.push(format!("DTSTART;VALUE=DATE:{day}")),
            }
            events.push(lines);
        }
    }

    let zone = crate::tasks::reminders::ReminderTimezone::from_config(&config.tasks.reminders)?;
    let zone = zone.time_zone();
    let midnight = |day: Date| {
        zone.to_ambiguous_timestamp(day.to_datetime(jiff::civil::Time::midnight()))
            .compatible()
            .map_err(AppError::operation)
    };
    let agenda = super::source_agenda(
        paths,
        &config,
        guard,
        &[],
        midnight(from)?,
        midnight(to.tomorrow().unwrap_or(to))?,
        zone,
        DEFAULT_SERIES_LIMIT,
    )?;
    for row in &agenda.occurrences {
        let occurrence = &row.occurrence;
        if occurrence.status.as_deref() == Some("CANCELLED") {
            continue;
        }
        let uid = occurrence.uid.as_deref().unwrap_or("event");
        let instance = occurrence
            .recurrence_id
            .as_deref()
            .map_or_else(String::new, |id| format!("-{}", id.replace([':', '-'], "")));
        let mut lines = vec![
            format!("UID:{}-{}{instance}@vulcan", row.source, escape_text(uid)),
            format!("DTSTAMP:{stamp}"),
            format!(
                "SUMMARY:{}",
                escape_text(occurrence.summary.as_deref().unwrap_or("(untitled event)"))
            ),
        ];
        lines.push(format!("DTSTART{}", time_value(&occurrence.start)));
        lines.push(format!("DTEND{}", time_value(&occurrence.end)));
        if let Some(location) = &occurrence.location {
            lines.push(format!("LOCATION:{}", escape_text(location)));
        }
        lines.push(format!("CATEGORIES:{}", escape_text(&row.source)));
        events.push(lines);
    }

    events.extend(birthday_events(paths, &config, guard, &stamp)?);

    if !events.is_empty() {
        let mut extra = String::new();
        for lines in &events {
            extra.push_str("BEGIN:VEVENT\r\n");
            for line in lines {
                // `fold` ends the line with the break.
                extra.push_str(&fold(line, "\r\n"));
            }
            extra.push_str("END:VEVENT\r\n");
        }
        let end = export
            .content
            .rfind("END:VCALENDAR")
            .ok_or_else(|| AppError::operation("the task feed has no END:VCALENDAR"))?;
        export.content.insert_str(end, &extra);
        export.event_count += events.len();
    }
    Ok(export)
}

/// One yearly all-day event per readable contact with a birthday.
fn birthday_events(
    paths: &VaultPaths,
    config: &vulcan_core::VaultConfig,
    guard: &ProfilePermissionGuard,
    stamp: &str,
) -> Result<Vec<Vec<String>>, AppError> {
    let mut events = Vec::new();
    for contact in super::query::birthday_contacts(paths, config, guard)? {
        let year = contact.year.unwrap_or(1970);
        let Ok(date) = jiff::civil::Date::new(year, contact.month, contact.day) else {
            continue;
        };
        let mut lines = vec![
            format!(
                "UID:birthday-{}-{}@vulcan",
                contact.source,
                escape_text(contact.uid.as_deref().unwrap_or(&contact.name))
            ),
            format!("DTSTAMP:{stamp}"),
            format!("SUMMARY:{}", escape_text(&format!("🎂 {}", contact.name))),
            format!("DTSTART;VALUE=DATE:{}", date.strftime("%Y%m%d")),
            "RRULE:FREQ=YEARLY".to_string(),
            "TRANSP:TRANSPARENT".to_string(),
        ];
        lines.push(format!("CATEGORIES:{}", escape_text(&contact.source)));
        events.push(lines);
    }
    Ok(events)
}

/// `HH:MM` as `HHMMSS`; `None` for all-day and anything else.
fn clock(text: &str) -> Option<String> {
    let (hour, minute) = text.trim().split_once(':')?;
    let hour: u8 = hour.parse().ok()?;
    let minute: u8 = minute.get(..2)?.parse().ok()?;
    (hour < 24 && minute < 60).then(|| format!("{hour:02}{minute:02}00"))
}

fn time_value(time: &OccurrenceTime) -> String {
    match time {
        OccurrenceTime::Date(date) => format!(";VALUE=DATE:{}", date.strftime("%Y%m%d")),
        OccurrenceTime::Floating(local) => format!(":{}", local.strftime("%Y%m%dT%H%M%S")),
        OccurrenceTime::Instant { at, .. } => format!(":{}", at.strftime("%Y%m%dT%H%M%SZ")),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::pim::replica::{replica_path, Replica, Resource};
    use vulcan_core::{scan_vault, ScanMode};

    #[test]
    fn the_agenda_feed_adds_daily_events_sources_and_birthdays() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let paths = VaultPaths::new(root);
        vulcan_core::initialize_vulcan_dir(&paths).unwrap();
        fs::write(
            paths.config_file(),
            "[tasks.reminders]\ntimezone = \"UTC\"\n[periodic.daily]\nschedule_heading = \"Schedule\"\n\
             [integrations.routes.team]\nconnector = \"webcal\"\nprofile = \"team\"\ndirection = \"pull\"\nauthority = \"remote\"\n\
             [integrations.routes.people]\nconnector = \"carddav\"\nprofile = \"people\"\ndirection = \"pull\"\nauthority = \"remote\"\n\
             [permissions.profiles.notes-only]\nread = \"all\"\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("Journal/Daily")).unwrap();
        fs::write(
            root.join("Journal/Daily/2026-12-02.md"),
            "## Schedule\n- 09:00-09:30 Standup\n- all-day Offsite\n",
        )
        .unwrap();
        for (name, body) in [
            ("team", "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:review\r\nDTSTART:20261203T120000Z\r\nDTEND:20261203T130000Z\r\nSUMMARY:Design review\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"),
            ("people", "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:kim\r\nFN:Kim\r\nBDAY:--1205\r\nEND:VCARD\r\n"),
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
        let request = TaskIcsRequest {
            from: Some("2026-12-01".into()),
            to: Some("2026-12-10".into()),
            calendar_name: Some("Agenda".into()),
        };
        let guard = |profile: &str| {
            ProfilePermissionGuard::new(
                &paths,
                vulcan_core::resolve_permission_profile(&paths, Some(profile)).unwrap(),
            )
        };
        let feed = build_agenda_ics_with_guard(&paths, &request, &guard("unrestricted")).unwrap();
        let text = &feed.content;
        assert!(
            text.contains("SUMMARY:Standup\r\nDTSTART:20261202T090000\r\nDTEND:20261202T093000"),
            "{text}"
        );
        assert!(text.contains("DTSTART;VALUE=DATE:20261202"), "{text}");
        assert!(
            text.contains("SUMMARY:Design review") && text.contains("DTSTART:20261203T120000Z"),
            "{text}"
        );
        assert!(
            text.contains("DTSTART;VALUE=DATE:19701205\r\nRRULE:FREQ=YEARLY"),
            "{text}"
        );
        assert!(text.trim_end().ends_with("END:VCALENDAR"));
        let parsed = vulcan_core::pim::report::inspect_calendar(text);
        assert!(parsed.valid, "{:?}", parsed.calendar.diagnostics);

        let notes_only =
            build_agenda_ics_with_guard(&paths, &request, &guard("notes-only")).unwrap();
        assert!(notes_only.content.contains("Standup"));
        assert!(
            !notes_only.content.contains("Design review") && !notes_only.content.contains("Kim")
        );
    }
}
