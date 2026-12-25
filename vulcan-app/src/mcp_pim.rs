//! MCP tools over calendar and contact sources: `calendar_agenda`,
//! `calendar_free`, `calendar_tasks`, `event_show`, `contact_search`, and `contact_show`. They read the
//! device-local replicas through the caller's `sources` scopes and never
//! touch vault files.

use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp};
use serde::Deserialize;
use serde_json::{json, Value};
use vulcan_core::pim::occurrences::DEFAULT_SERIES_LIMIT;
use vulcan_core::{load_vault_config, ProfilePermissionGuard, VaultPaths};

use crate::mcp_protocol::McpMethodError;
use crate::mcp_schemas::{schema_array, schema_integer, schema_object, schema_string};
use crate::tasks::reminders::ReminderTimezone;

/// Days `calendar_agenda` covers when `to` is omitted.
pub const MCP_AGENDA_DEFAULT_DAYS: i64 = 7;
/// Longest window `calendar_agenda` expands.
pub const MCP_AGENDA_MAX_DAYS: i64 = 366;
/// Shortest slot `calendar_free` reports when `minutes` is omitted.
pub const MCP_FREE_DEFAULT_MINUTES: i64 = 30;
pub const MCP_CONTACT_DEFAULT_LIMIT: usize = 20;
pub const MCP_CONTACT_MAX_LIMIT: usize = 200;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpCalendarAgendaArgs {
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub zone: Option<String>,
    #[serde(default)]
    pub sources: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpCalendarFreeArgs {
    #[serde(default)]
    pub minutes: Option<i64>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub zone: Option<String>,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub day_start: Option<String>,
    #[serde(default)]
    pub day_end: Option<String>,
    #[serde(default)]
    pub all_day_busy: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpCalendarTasksArgs {
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub zone: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpEventShowArgs {
    pub uid: String,
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpContactSearchArgs {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpContactShowArgs {
    pub uid: String,
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpMeetingNoteArgs {
    pub uid: String,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub occurrence: Option<String>,
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub no_commit: bool,
}

#[must_use]
pub fn meeting_note_create_input_schema() -> Value {
    schema_object(
        vec![
            ("uid", schema_string("The event UID, as `calendar_agenda` reports it.")),
            ("source", schema_string("Only this calendar source.")),
            (
                "occurrence",
                schema_string("For a recurring event, the occurrence's `recurrence_id` from `calendar_agenda`."),
            ),
            ("folder", schema_string("Folder for the note; default `Meetings`.")),
            ("dry_run", crate::mcp_schemas::schema_boolean("Plan the note without creating it.")),
            ("no_commit", crate::mcp_schemas::schema_boolean("Suppress auto-commit.")),
        ],
        &["uid"],
    )
}

#[must_use]
pub fn calendar_agenda_input_schema() -> Value {
    schema_object(
        vec![
            (
                "from",
                schema_string("Window start: a date (YYYY-MM-DD), a local date-time, or an RFC 3339 instant; default today."),
            ),
            (
                "to",
                schema_string("Window end (exclusive), same forms; default 7 days after `from`, at most 366 days."),
            ),
            (
                "zone",
                schema_string("IANA zone for dates, local times and all-day events; default the vault's reminder timezone."),
            ),
            (
                "sources",
                schema_array(
                    schema_string("Calendar source name."),
                    "Only these calendar sources; default every readable one.",
                ),
            ),
        ],
        &[],
    )
}

#[must_use]
pub fn calendar_free_input_schema() -> Value {
    schema_object(
        vec![
            ("minutes", schema_integer("Shortest slot to report, in minutes; default 30.")),
            (
                "from",
                schema_string("Window start: a date (YYYY-MM-DD), a local date-time, or an RFC 3339 instant; default today."),
            ),
            (
                "to",
                schema_string("Window end (exclusive), same forms; default 7 days after `from`, at most 366 days."),
            ),
            (
                "zone",
                schema_string("IANA zone for dates, local times and day hours; default the vault's reminder timezone."),
            ),
            (
                "sources",
                schema_array(
                    schema_string("Calendar source name."),
                    "Only these calendar sources; default every readable one.",
                ),
            ),
            ("day_start", schema_string("Only look from this local time (HH:MM) each day; needs `day_end`.")),
            ("day_end", schema_string("Only look until this local time (HH:MM) each day; before `day_start` runs past midnight.")),
            (
                "all_day_busy",
                crate::mcp_schemas::schema_boolean("Let all-day events take up their days (by default they do not)."),
            ),
        ],
        &[],
    )
}

#[must_use]
pub fn calendar_tasks_input_schema() -> Value {
    schema_object(
        vec![
            ("source", schema_string("Only this calendar (task-list) source.")),
            (
                "status",
                schema_string("`open` (default: neither completed nor cancelled), `done`, or `all`."),
            ),
            (
                "zone",
                schema_string("IANA zone for all-day and floating times; default the vault's reminder timezone."),
            ),
        ],
        &[],
    )
}

#[must_use]
pub fn event_show_input_schema() -> Value {
    schema_object(
        vec![
            (
                "uid",
                schema_string("The event UID, as `calendar_agenda` reports it."),
            ),
            ("source", schema_string("Only this calendar source.")),
        ],
        &["uid"],
    )
}

#[must_use]
pub fn contact_search_input_schema() -> Value {
    schema_object(
        vec![
            (
                "query",
                schema_string("Text in a name, nickname, organization or email, or digits of a phone number; empty lists every contact."),
            ),
            ("source", schema_string("Only this contact source.")),
            ("limit", schema_integer("Most contacts to return (default 20, at most 200).")),
        ],
        &[],
    )
}

#[must_use]
pub fn contact_show_input_schema() -> Value {
    schema_object(
        vec![
            (
                "uid",
                schema_string("The contact UID, as `contact_search` reports it."),
            ),
            ("source", schema_string("Only this contact source.")),
        ],
        &["uid"],
    )
}

fn tool_error(error: impl std::fmt::Display) -> McpMethodError {
    McpMethodError::tool(error.to_string())
}

fn config(paths: &VaultPaths) -> vulcan_core::VaultConfig {
    load_vault_config(paths).config
}

/// The zone and `[from, to)` window of an agenda-style call: `zone` or the
/// vault's reminder timezone, from today and for [`MCP_AGENDA_DEFAULT_DAYS`]
/// by default, at most [`MCP_AGENDA_MAX_DAYS`].
fn agenda_window(
    config: &vulcan_core::VaultConfig,
    from: Option<&str>,
    to: Option<&str>,
    zone: Option<&str>,
) -> Result<(TimeZone, Timestamp, Timestamp), McpMethodError> {
    let zone = match zone {
        Some(name) => TimeZone::get(name)
            .map_err(|_| McpMethodError::invalid_params(format!("unknown zone `{name}`")))?,
        None => ReminderTimezone::from_config(&config.tasks.reminders)
            .map_err(tool_error)?
            .time_zone()
            .clone(),
    };
    let from = if let Some(text) = from {
        parse_bound(text, &zone)?
    } else {
        let today = Timestamp::from_millisecond(vulcan_core::current_utc_timestamp_ms())
            .map_err(tool_error)?
            .to_zoned(zone.clone())
            .date();
        local_instant(today.to_datetime(jiff::civil::Time::midnight()), &zone)?
    };
    let days_after = |days: i64| {
        from.to_zoned(zone.clone())
            .checked_add(Span::new().days(days))
            .map(|zoned| zoned.timestamp())
            .map_err(tool_error)
    };
    let to = match to {
        Some(text) => parse_bound(text, &zone)?,
        None => days_after(MCP_AGENDA_DEFAULT_DAYS)?,
    };
    if to <= from {
        return Err(McpMethodError::invalid_params("`to` must be after `from`"));
    }
    if to > days_after(MCP_AGENDA_MAX_DAYS)? {
        return Err(McpMethodError::invalid_params(format!(
            "the window may cover at most {MCP_AGENDA_MAX_DAYS} days"
        )));
    }
    Ok((zone, from, to))
}

pub fn calendar_agenda(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    args: &McpCalendarAgendaArgs,
) -> Result<Value, McpMethodError> {
    let config = config(paths);
    let (zone, from, to) = agenda_window(
        &config,
        args.from.as_deref(),
        args.to.as_deref(),
        args.zone.as_deref(),
    )?;
    let stale = refresh_for_read(
        paths,
        &config,
        guard,
        crate::pim::ReadScope::Calendars,
        &args.sources,
    );
    let agenda = crate::pim::source_agenda(
        paths,
        &config,
        guard,
        &args.sources,
        from,
        to,
        &zone,
        DEFAULT_SERIES_LIMIT,
    )
    .map_err(tool_error)?;
    Ok(with_stale(
        serde_json::to_value(agenda).map_err(tool_error)?,
        &stale,
    ))
}

pub fn calendar_free(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    args: &McpCalendarFreeArgs,
) -> Result<Value, McpMethodError> {
    let config = config(paths);
    let (zone, from, to) = agenda_window(
        &config,
        args.from.as_deref(),
        args.to.as_deref(),
        args.zone.as_deref(),
    )?;
    let minutes = args.minutes.unwrap_or(MCP_FREE_DEFAULT_MINUTES);
    if minutes < 1 {
        return Err(McpMethodError::invalid_params(
            "`minutes` must be at least 1",
        ));
    }
    let clock = |text: &str| {
        text.trim().parse::<jiff::civil::Time>().map_err(|_| {
            McpMethodError::invalid_params(format!("`{text}` is not a time of day (HH:MM)"))
        })
    };
    let day_hours = match (args.day_start.as_deref(), args.day_end.as_deref()) {
        (Some(start), Some(end)) => Some((clock(start)?, clock(end)?)),
        (None, None) => None,
        _ => {
            return Err(McpMethodError::invalid_params(
                "`day_start` and `day_end` go together",
            ))
        }
    };
    let stale = refresh_for_read(
        paths,
        &config,
        guard,
        crate::pim::ReadScope::Calendars,
        &args.sources,
    );
    let free = crate::pim::source_free(
        paths,
        &config,
        guard,
        &args.sources,
        from,
        to,
        &zone,
        DEFAULT_SERIES_LIMIT,
        crate::pim::FreeOptions {
            minutes,
            day_hours,
            all_day_busy: args.all_day_busy,
        },
    )
    .map_err(tool_error)?;
    Ok(with_stale(
        serde_json::to_value(free).map_err(tool_error)?,
        &stale,
    ))
}

pub fn calendar_tasks(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    args: &McpCalendarTasksArgs,
) -> Result<Value, McpMethodError> {
    let config = config(paths);
    let zone = match args.zone.as_deref() {
        Some(name) => TimeZone::get(name)
            .map_err(|_| McpMethodError::invalid_params(format!("unknown zone `{name}`")))?,
        None => crate::pim::vault_time_zone(&config).map_err(tool_error)?,
    };
    let status = crate::pim::TaskStatusFilter::parse(args.status.as_deref().unwrap_or("open"))
        .map_err(|error| McpMethodError::invalid_params(error.to_string()))?;
    let only: Vec<String> = args.source.iter().cloned().collect();
    let stale = refresh_for_read(
        paths,
        &config,
        guard,
        crate::pim::ReadScope::Calendars,
        &only,
    );
    let now =
        Timestamp::from_millisecond(vulcan_core::current_utc_timestamp_ms()).map_err(tool_error)?;
    let tasks = crate::pim::source_tasks(
        paths,
        &config,
        guard,
        args.source.as_deref(),
        status,
        now,
        &zone,
        DEFAULT_SERIES_LIMIT,
    )
    .map_err(tool_error)?;
    Ok(with_stale(
        serde_json::to_value(tasks).map_err(tool_error)?,
        &stale,
    ))
}

/// Refreshes the sources a read is about to use that are older than their
/// `max_age_seconds`; sources that cannot be refreshed are answered from their
/// replica and listed in the result's `stale_sources`.
fn refresh_for_read(
    paths: &VaultPaths,
    config: &vulcan_core::VaultConfig,
    guard: &ProfilePermissionGuard,
    scope: crate::pim::ReadScope,
    only: &[String],
) -> Vec<crate::pim::StaleSource> {
    crate::pim::refresh_for_read(paths, config, guard, scope, only, false, &|name| {
        std::env::var(name).ok()
    })
    .stale
}

fn with_stale(mut value: Value, stale: &[crate::pim::StaleSource]) -> Value {
    if !stale.is_empty() {
        if let Some(object) = value.as_object_mut() {
            object.insert("stale_sources".into(), json!(stale));
        }
    }
    value
}

pub fn event_show(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    args: &McpEventShowArgs,
) -> Result<Value, McpMethodError> {
    let config = config(paths);
    let only: Vec<String> = args.source.iter().cloned().collect();
    let stale = refresh_for_read(
        paths,
        &config,
        guard,
        crate::pim::ReadScope::Calendars,
        &only,
    );
    let events = crate::pim::find_events(paths, &config, guard, &args.uid, args.source.as_deref())
        .map_err(tool_error)?;
    if events.is_empty() {
        return Err(tool_error(format!(
            "no event with UID `{}` in the readable calendar sources",
            args.uid
        )));
    }
    Ok(with_stale(
        json!({ "events": events, "reproducible": false }),
        &stale,
    ))
}

pub fn contact_search(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    args: &McpContactSearchArgs,
) -> Result<Value, McpMethodError> {
    let limit = args.limit.unwrap_or(MCP_CONTACT_DEFAULT_LIMIT);
    if limit == 0 || limit > MCP_CONTACT_MAX_LIMIT {
        return Err(McpMethodError::invalid_params(format!(
            "`limit` must be between 1 and {MCP_CONTACT_MAX_LIMIT}"
        )));
    }
    let config = config(paths);
    let only: Vec<String> = args.source.iter().cloned().collect();
    let stale = refresh_for_read(
        paths,
        &config,
        guard,
        crate::pim::ReadScope::Contacts,
        &only,
    );
    let contacts = crate::pim::search_contacts(
        paths,
        &config,
        guard,
        &args.query,
        args.source.as_deref(),
        limit,
    )
    .map_err(tool_error)?;
    Ok(with_stale(
        json!({ "contacts": contacts, "reproducible": false }),
        &stale,
    ))
}

pub fn contact_show(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    args: &McpContactShowArgs,
) -> Result<Value, McpMethodError> {
    let config = config(paths);
    let only: Vec<String> = args.source.iter().cloned().collect();
    let stale = refresh_for_read(
        paths,
        &config,
        guard,
        crate::pim::ReadScope::Contacts,
        &only,
    );
    let contacts =
        crate::pim::find_contact(paths, &config, guard, &args.uid, args.source.as_deref())
            .map_err(tool_error)?;
    if contacts.is_empty() {
        return Err(tool_error(format!(
            "no contact with UID `{}` in the readable contact sources",
            args.uid
        )));
    }
    Ok(with_stale(
        json!({ "contacts": contacts, "reproducible": false }),
        &stale,
    ))
}

/// Creates the meeting note for an event once: bound to it, attendees as
/// `[[Person]]` links where one person note matches.
pub fn meeting_note_create(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    profile_name: &str,
    args: &McpMeetingNoteArgs,
) -> Result<Value, McpMethodError> {
    let plan = crate::pim::meeting::plan_meeting_note(
        paths,
        &config(paths),
        guard,
        &args.uid,
        args.source.as_deref(),
        args.occurrence.as_deref(),
        args.folder.as_deref(),
    )
    .map_err(tool_error)?;
    if !args.dry_run {
        vulcan_core::PermissionGuard::check_write_path(guard, &plan.path).map_err(tool_error)?;
        let report = crate::pim::meeting::create_meeting_note(paths, &plan, Some(profile_name))
            .map_err(tool_error)?;
        crate::scan::refresh_cache_for_paths(paths, &report.changed_paths).map_err(tool_error)?;
        crate::commit::AutoCommitPolicy::for_mutation(paths, args.no_commit)
            .commit(
                paths,
                "meeting-note",
                &report.changed_paths,
                Some(profile_name),
                vulcan_core::Verbosity::Quiet,
            )
            .map_err(tool_error)?;
    }
    Ok(json!({ "dry_run": args.dry_run, "plan": plan }))
}

/// An RFC 3339 instant, a local date-time, or a date (midnight) in `zone`.
fn parse_bound(text: &str, zone: &TimeZone) -> Result<Timestamp, McpMethodError> {
    let text = text.trim();
    if let Ok(instant) = text.parse::<Timestamp>() {
        return Ok(instant);
    }
    let local = if let Ok(datetime) = text.parse::<DateTime>() {
        datetime
    } else if let Ok(date) = text.parse::<Date>() {
        date.to_datetime(jiff::civil::Time::midnight())
    } else {
        return Err(McpMethodError::invalid_params(format!(
            "`{text}` is not a date (YYYY-MM-DD), local date-time, or RFC 3339 instant"
        )));
    };
    local_instant(local, zone)
}

fn local_instant(local: DateTime, zone: &TimeZone) -> Result<Timestamp, McpMethodError> {
    zone.to_ambiguous_timestamp(local)
        .compatible()
        .map_err(tool_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pim::replica::{meta, replica_path, Replica, Resource};

    fn vault() -> (tempfile::TempDir, VaultPaths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(paths.vulcan_dir()).unwrap();
        std::fs::write(
            paths.config_file(),
            "[tasks.reminders]\ntimezone = \"Europe/Berlin\"\n\
             [integrations.routes.team]\nconnector = \"webcal\"\nprofile = \"team\"\ndirection = \"pull\"\nauthority = \"remote\"\n\
             [integrations.routes.people]\nconnector = \"carddav\"\nprofile = \"people\"\ndirection = \"pull\"\nauthority = \"remote\"\n",
        )
        .unwrap();
        for (name, body) in [
            (
                "team",
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:review\r\nDTSTART:20261201T120000Z\r\nDTEND:20261201T130000Z\r\nSUMMARY:Design review\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
            ),
            (
                "people",
                "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:kim\r\nFN:Kim\r\nEND:VCARD\r\n",
            ),
        ] {
            Replica::open(&replica_path(&paths, name))
                .unwrap()
                .replace_all(
                    &[Resource {
                        href: "item".into(),
                        etag: None,
                        body: body.as_bytes().to_vec(),
                    }],
                    &[(meta::REFRESHED, Some("1"))],
                )
                .unwrap();
        }
        (dir, paths)
    }

    fn guard(paths: &VaultPaths, profile: &str) -> ProfilePermissionGuard {
        ProfilePermissionGuard::new(
            paths,
            vulcan_core::resolve_permission_profile(paths, Some(profile)).unwrap(),
        )
    }

    #[test]
    fn tools_read_sources_through_scopes() {
        let (_dir, paths) = vault();
        let all = guard(&paths, "unrestricted");
        let agenda = calendar_agenda(
            &paths,
            &all,
            &McpCalendarAgendaArgs {
                from: Some("2026-12-01".into()),
                to: None,
                zone: None,
                sources: Vec::new(),
            },
        )
        .unwrap();
        assert_eq!(agenda["zone"], "Europe/Berlin");
        assert_eq!(agenda["occurrences"][0]["summary"], "Design review");
        let event = event_show(
            &paths,
            &all,
            &McpEventShowArgs {
                uid: "review".into(),
                source: None,
            },
        )
        .unwrap();
        assert_eq!(event["events"][0]["source"], "team");
        let found = contact_search(
            &paths,
            &all,
            &McpContactSearchArgs {
                query: "ki".into(),
                source: None,
                limit: None,
            },
        )
        .unwrap();
        assert_eq!(found["contacts"][0]["uid"], "kim");
        assert!(contact_show(
            &paths,
            &all,
            &McpContactShowArgs {
                uid: "kim".into(),
                source: Some("people".into()),
            },
        )
        .is_ok());

        let readonly = guard(&paths, "readonly");
        let hidden = contact_search(
            &paths,
            &readonly,
            &McpContactSearchArgs {
                query: String::new(),
                source: None,
                limit: None,
            },
        )
        .unwrap();
        assert_eq!(hidden["contacts"], json!([]));
        assert!(event_show(
            &paths,
            &readonly,
            &McpEventShowArgs {
                uid: "review".into(),
                source: Some("team".into()),
            },
        )
        .is_err());
    }

    #[test]
    fn meeting_notes_are_planned_and_created_once() {
        let (_dir, paths) = vault();
        vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
        let all = guard(&paths, "unrestricted");
        let args = |dry_run: bool| McpMeetingNoteArgs {
            uid: "review".into(),
            source: None,
            occurrence: None,
            folder: Some("Notes".into()),
            dry_run,
            no_commit: true,
        };
        let planned = meeting_note_create(&paths, &all, "unrestricted", &args(true)).unwrap();
        assert_eq!(planned["plan"]["path"], "Notes/2026-12-01 Design review.md");
        assert!(!paths.vault_root().join("Notes").exists());
        meeting_note_create(&paths, &all, "unrestricted", &args(false)).unwrap();
        assert!(paths
            .vault_root()
            .join("Notes/2026-12-01 Design review.md")
            .is_file());
        assert!(meeting_note_create(&paths, &all, "unrestricted", &args(false)).is_err());
    }

    #[test]
    fn free_slots_skip_the_readable_events() {
        let (_dir, paths) = vault();
        let all = guard(&paths, "unrestricted");
        let args = McpCalendarFreeArgs {
            minutes: Some(60),
            from: Some("2026-12-01".into()),
            to: Some("2026-12-02".into()),
            zone: None,
            sources: Vec::new(),
            day_start: Some("09:00".into()),
            day_end: Some("17:00".into()),
            all_day_busy: false,
        };
        let free = calendar_free(&paths, &all, &args).unwrap();
        assert_eq!(free["reproducible"], false);
        let starts: Vec<&str> = free["slots"]
            .as_array()
            .unwrap()
            .iter()
            .map(|slot| slot["start"].as_str().unwrap())
            .collect();
        assert_eq!(starts.len(), 2, "{free}");
        assert!(starts[0].starts_with("2026-12-01T09:00:00+01:00"));

        let readonly = guard(&paths, "readonly");
        let open = calendar_free(&paths, &readonly, &args).unwrap();
        assert_eq!(open["slots"][0]["minutes"], 480);
        assert!(calendar_free(
            &paths,
            &all,
            &McpCalendarFreeArgs {
                day_end: None,
                ..args
            }
        )
        .is_err());
    }

    #[test]
    fn tasks_come_from_readable_task_lists() {
        let (_dir, paths) = vault();
        Replica::open(&replica_path(&paths, "team"))
            .unwrap()
            .replace_all(
                &[Resource {
                    href: "list".into(),
                    etag: None,
                    body: b"BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:milk\r\nSUMMARY:Milk\r\nEND:VTODO\r\nEND:VCALENDAR\r\n".to_vec(),
                }],
                &[(meta::REFRESHED, Some("1"))],
            )
            .unwrap();
        let args = |status: Option<&str>| McpCalendarTasksArgs {
            source: None,
            status: status.map(str::to_string),
            zone: None,
        };
        let all = guard(&paths, "unrestricted");
        let found = calendar_tasks(&paths, &all, &args(None)).unwrap();
        assert_eq!(found["tasks"][0]["summary"], "Milk");
        assert_eq!(found["tasks"][0]["source"], "team");
        assert_eq!(found["status"], "open");
        let done = calendar_tasks(&paths, &all, &args(Some("done"))).unwrap();
        assert_eq!(done["tasks"], json!([]));
        assert!(calendar_tasks(&paths, &all, &args(Some("soon"))).is_err());
        let readonly = guard(&paths, "readonly");
        let hidden = calendar_tasks(&paths, &readonly, &args(None)).unwrap();
        assert_eq!(hidden["tasks"], json!([]));
    }

    #[test]
    fn agenda_windows_are_bounded() {
        let (_dir, paths) = vault();
        let all = guard(&paths, "unrestricted");
        let args = |from: &str, to: &str| McpCalendarAgendaArgs {
            from: Some(from.into()),
            to: Some(to.into()),
            zone: Some("UTC".into()),
            sources: Vec::new(),
        };
        assert!(calendar_agenda(&paths, &all, &args("2026-12-02", "2026-12-01")).is_err());
        assert!(calendar_agenda(&paths, &all, &args("2026-01-01", "2028-01-01")).is_err());
        assert!(calendar_agenda(&paths, &all, &args("soon", "2026-12-01")).is_err());
    }
}
