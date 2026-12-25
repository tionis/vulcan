//! The calendar and contact host behind the scripting runtime's
//! `vault.calendar`, `vault.contacts`, `dv.calendar()` and `dv.contacts()`
//! (`docs/reference/js-api/calendar.md`).
//!
//! Reads answer from the device-local replicas only, never the network, so
//! they work in the `strict` tier; the profile's `sources.read` scopes apply
//! as on every other surface, and results carry `reproducible: false`.
//! `calendar.materialize` creates an event's note once, as
//! `calendar meeting-note` does, and the runtime lets it run only from the
//! `fs` tier.

use std::sync::Arc;

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use vulcan_core::pim::occurrences::DEFAULT_SERIES_LIMIT;
use vulcan_core::{
    load_vault_config, DataviewJsPimHost, PermissionGuard, ProfilePermissionGuard, VaultConfig,
    VaultPaths,
};

use super::free::FreeOptions;
use super::tasks::TaskStatusFilter;

/// Days `agenda`, `events` and `free` cover when `to` is omitted.
pub const JS_AGENDA_DEFAULT_DAYS: i64 = 7;
/// Days `contacts.forNote` looks ahead for a person's events.
pub const JS_PERSON_DEFAULT_DAYS: i64 = 30;
/// Longest window the JS calendar functions expand.
pub const JS_AGENDA_MAX_DAYS: i64 = 366;

/// Registers the host with the scripting runtime, once per process.
pub fn install_host() {
    vulcan_core::register_dataview_js_pim_host(Arc::new(PimHost));
}

struct PimHost;

impl DataviewJsPimHost for PimHost {
    fn call(
        &self,
        paths: &VaultPaths,
        permissions: Option<&ProfilePermissionGuard>,
        method: &str,
        args: &Value,
    ) -> Result<Value, String> {
        let unrestricted;
        let guard = if let Some(guard) = permissions {
            guard
        } else {
            let selection = vulcan_core::resolve_permission_profile(paths, Some("unrestricted"))
                .map_err(|error| error.to_string())?;
            unrestricted = ProfilePermissionGuard::new(paths, selection);
            &unrestricted
        };
        let config = load_vault_config(paths).config;
        dispatch(paths, &config, guard, permissions.is_some(), method, args)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct WindowArgs {
    from: Option<String>,
    to: Option<String>,
    zone: Option<String>,
    sources: Vec<String>,
    source: Option<String>,
    query: Option<String>,
    minutes: Option<i64>,
    day_start: Option<String>,
    day_end: Option<String>,
    all_day_busy: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ItemArgs {
    source: Option<String>,
    uid: String,
    recurrence_id: Option<String>,
    path: Option<String>,
    template: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct TasksArgs {
    source: Option<String>,
    status: Option<String>,
    zone: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ContactArgs {
    text: String,
    source: Option<String>,
    limit: Option<usize>,
    path: Option<String>,
    from: Option<String>,
    to: Option<String>,
    zone: Option<String>,
}

fn parse<T: DeserializeOwned + Default>(method: &str, args: &Value) -> Result<T, String> {
    if args.is_null() {
        return Ok(T::default());
    }
    serde_json::from_value(args.clone())
        .map_err(|error| format!("invalid arguments to vault.{method}(): {error}"))
}

fn json_value(value: impl serde::Serialize) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|error| error.to_string())
}

fn dispatch(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &ProfilePermissionGuard,
    named_profile: bool,
    method: &str,
    args: &Value,
) -> Result<Value, String> {
    let error = |error: crate::AppError| error.to_string();
    match method {
        "calendar.sources" => {
            let sources = super::list_sources(paths, config, guard).map_err(error)?;
            Ok(json!({ "reproducible": false, "sources": sources }))
        }
        "calendar.agenda" | "calendar.events" | "calendar.free" => {
            window_call(paths, config, guard, method, args)
        }
        "calendar.event" => {
            let item: ItemArgs = parse(method, args)?;
            let mut events =
                super::find_events(paths, config, guard, &item.uid, item.source.as_deref())
                    .map_err(error)?;
            if let Some(wanted) = item.recurrence_id.as_deref() {
                events.retain(|row| {
                    row.event
                        .recurrence_id
                        .as_ref()
                        .is_some_and(|value| value.civil().to_string() == wanted)
                });
            }
            Ok(json!({ "reproducible": false, "events": events }))
        }
        "calendar.tasks" => {
            let tasks: TasksArgs = parse(method, args)?;
            let zone = zone(config, tasks.zone.as_deref())?;
            let status = TaskStatusFilter::parse(tasks.status.as_deref().unwrap_or("open"))
                .map_err(error)?;
            let now = Timestamp::from_millisecond(vulcan_core::current_utc_timestamp_ms())
                .map_err(|error| error.to_string())?;
            let report = super::source_tasks(
                paths,
                config,
                guard,
                tasks.source.as_deref(),
                status,
                now,
                &zone,
                DEFAULT_SERIES_LIMIT,
            )
            .map_err(error)?;
            json_value(report)
        }
        "calendar.materialize" => {
            let item: ItemArgs = parse(method, args)?;
            materialize(paths, config, guard, named_profile, &item)
        }
        "contacts.search" => {
            let search: ContactArgs = parse(method, args)?;
            let contacts = super::search_contacts(
                paths,
                config,
                guard,
                &search.text,
                search.source.as_deref(),
                search.limit.unwrap_or(50).max(1),
            )
            .map_err(error)?;
            Ok(json!({ "reproducible": false, "contacts": contacts }))
        }
        "contacts.get" => {
            let item: ItemArgs = parse(method, args)?;
            let contact =
                super::find_contact(paths, config, guard, &item.uid, item.source.as_deref())
                    .map_err(error)?
                    .into_iter()
                    .next();
            Ok(json!({ "reproducible": false, "contact": contact }))
        }
        "contacts.forNote" => {
            let person: ContactArgs = parse(method, args)?;
            let path = person
                .path
                .as_deref()
                .ok_or("vault.contacts.forNote() needs a note")?;
            let path = vulcan_core::resolve_note_reference(paths, path)
                .map_or_else(|_| path.to_string(), |resolved| resolved.path);
            let zone = zone(config, person.zone.as_deref())?;
            let (from, to) = bounds(
                person.from.as_deref(),
                person.to.as_deref(),
                &zone,
                JS_PERSON_DEFAULT_DAYS,
            )?;
            let panel = super::person::person_panel(paths, config, guard, &path, from, to, &zone)
                .map_err(error)?;
            json_value(panel)
        }
        other => Err(format!("unknown calendar or contact function `{other}`")),
    }
}

/// `agenda`, `events` and `free`, which read one window of the agenda.
fn window_call(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &ProfilePermissionGuard,
    method: &str,
    args: &Value,
) -> Result<Value, String> {
    let error = |error: crate::AppError| error.to_string();
    let window: WindowArgs = parse(method, args)?;
    let zone = zone(config, window.zone.as_deref())?;
    let (from, to) = bounds(
        window.from.as_deref(),
        window.to.as_deref(),
        &zone,
        JS_AGENDA_DEFAULT_DAYS,
    )?;
    let mut names = window.sources.clone();
    names.extend(window.source.clone());
    let agenda = super::source_agenda(
        paths,
        config,
        guard,
        &names,
        from,
        to,
        &zone,
        DEFAULT_SERIES_LIMIT,
    )
    .map_err(error)?;
    match method {
        "calendar.agenda" => json_value(agenda),
        "calendar.events" => {
            let needle = window.query.as_deref().map(str::to_lowercase);
            let events: Vec<_> = agenda
                .occurrences
                .into_iter()
                .filter(|row| {
                    needle.as_deref().is_none_or(|needle| {
                        [&row.occurrence.summary, &row.occurrence.location]
                            .into_iter()
                            .flatten()
                            .any(|text| text.to_lowercase().contains(needle))
                    })
                })
                .collect();
            Ok(json!({
                "from": agenda.from,
                "to": agenda.to,
                "zone": agenda.zone,
                "reproducible": false,
                "sources": agenda.sources,
                "events": events,
            }))
        }
        _ => {
            let minutes = window.minutes.unwrap_or(30);
            if minutes < 1 {
                return Err("`minutes` must be at least 1".to_string());
            }
            let day_hours = match (window.day_start.as_deref(), window.day_end.as_deref()) {
                (Some(start), Some(end)) => Some((clock(start)?, clock(end)?)),
                (None, None) => None,
                _ => return Err("`dayStart` and `dayEnd` go together".to_string()),
            };
            let free = super::free_slots(
                agenda,
                from,
                to,
                &zone,
                FreeOptions {
                    minutes,
                    day_hours,
                    all_day_busy: window.all_day_busy,
                },
            )
            .map_err(error)?;
            json_value(free)
        }
    }
}

/// Creates the note for an event or occurrence once; a second call returns
/// the existing note.
fn materialize(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &ProfilePermissionGuard,
    named_profile: bool,
    item: &ItemArgs,
) -> Result<Value, String> {
    let error = |error: crate::AppError| error.to_string();
    let events = super::find_events(paths, config, guard, &item.uid, item.source.as_deref())
        .map_err(error)?;
    let source = events
        .first()
        .map(|row| row.source.clone())
        .ok_or_else(|| format!("no event with UID `{}`", item.uid))?;
    if let Some(existing) =
        super::meeting::bound_note(paths, &source, &item.uid, item.recurrence_id.as_deref())
            .map_err(error)?
    {
        guard
            .check_read_path(&existing)
            .map_err(|error| error.to_string())?;
        return Ok(json!({ "path": existing, "created": false }));
    }
    let folder = item
        .path
        .as_deref()
        .and_then(|path| path.rsplit_once('/').map(|(folder, _)| folder));
    let mut plan = super::meeting::plan_meeting_note(
        paths,
        config,
        guard,
        &item.uid,
        Some(&source),
        item.recurrence_id.as_deref(),
        folder,
    )
    .map_err(error)?;
    if let Some(path) = item.path.as_deref() {
        plan.path = if std::path::Path::new(path)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        {
            path.to_string()
        } else {
            format!("{path}.md")
        };
    }
    let profile = named_profile.then(|| guard.selection().name.clone());
    let report = crate::notes::apply_note_create(
        paths,
        &crate::notes::NoteCreateRequest {
            path: plan.path.clone(),
            template: item.template.clone(),
            frontmatter: Some(plan.frontmatter.clone()),
            body: if item.template.is_some() {
                String::new()
            } else {
                plan.body.clone()
            },
        },
        profile.as_deref(),
        vulcan_core::Verbosity::Quiet,
    )
    .map_err(error)?;
    Ok(json!({ "path": report.path, "created": true }))
}

fn zone(config: &VaultConfig, name: Option<&str>) -> Result<TimeZone, String> {
    match name {
        Some(name) => TimeZone::get(name).map_err(|_| format!("unknown zone `{name}`")),
        None => super::vault_time_zone(config).map_err(|error| error.to_string()),
    }
}

fn clock(text: &str) -> Result<Time, String> {
    text.trim()
        .parse::<Time>()
        .map_err(|_| format!("`{text}` is not a time of day (HH:MM)"))
}

/// The `[from, to)` window: from today and `default_days` long by default,
/// at most [`JS_AGENDA_MAX_DAYS`].
fn bounds(
    from: Option<&str>,
    to: Option<&str>,
    zone: &TimeZone,
    default_days: i64,
) -> Result<(Timestamp, Timestamp), String> {
    let from = if let Some(text) = from {
        bound(text, zone)?
    } else {
        let today = Timestamp::from_millisecond(vulcan_core::current_utc_timestamp_ms())
            .map_err(|error| error.to_string())?
            .to_zoned(zone.clone())
            .date();
        local(today.to_datetime(Time::midnight()), zone)?
    };
    let days_after = |days: i64| {
        from.to_zoned(zone.clone())
            .checked_add(Span::new().days(days))
            .map(|zoned| zoned.timestamp())
            .map_err(|error| error.to_string())
    };
    let to = match to {
        Some(text) => bound(text, zone)?,
        None => days_after(default_days)?,
    };
    if to <= from {
        return Err("`to` must be after `from`".to_string());
    }
    if to > days_after(JS_AGENDA_MAX_DAYS)? {
        return Err(format!(
            "the window may cover at most {JS_AGENDA_MAX_DAYS} days"
        ));
    }
    Ok((from, to))
}

fn bound(text: &str, zone: &TimeZone) -> Result<Timestamp, String> {
    let text = text.trim();
    if let Ok(instant) = text.parse::<Timestamp>() {
        return Ok(instant);
    }
    let datetime = if let Ok(datetime) = text.parse::<DateTime>() {
        datetime
    } else if let Ok(date) = text.parse::<Date>() {
        date.to_datetime(Time::midnight())
    } else {
        return Err(format!(
            "`{text}` is not a date (YYYY-MM-DD), local date-time, or RFC 3339 instant"
        ));
    };
    local(datetime, zone)
}

fn local(datetime: DateTime, zone: &TimeZone) -> Result<Timestamp, String> {
    zone.to_ambiguous_timestamp(datetime)
        .compatible()
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pim::replica::{meta, replica_path, Replica, Resource};
    use vulcan_core::config::JsRuntimeSandbox;
    use vulcan_core::{evaluate_dataview_js_with_options, DataviewJsEvalOptions};

    const TEAM: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:review\r\nDTSTART:20261201T100000Z\r\nDTEND:20261201T110000Z\r\nSUMMARY:Design review\r\nLOCATION:Room 1\r\nATTENDEE;CN=Kim:mailto:kim@example.invalid\r\nEND:VEVENT\r\nBEGIN:VTODO\r\nUID:milk\r\nSUMMARY:Milk\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
    const PEOPLE: &str = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:kim\r\nFN:Kim\r\nEMAIL:kim@example.invalid\r\nEND:VCARD\r\n";

    fn vault() -> (tempfile::TempDir, VaultPaths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        vulcan_core::initialize_vulcan_dir(&paths).unwrap();
        std::fs::write(
            paths.config_file(),
            "[tasks.reminders]\ntimezone = \"UTC\"\n\
             [integrations.routes.team]\nconnector = \"caldav\"\nprofile = \"team\"\ndirection = \"pull\"\nauthority = \"remote\"\n\
             [integrations.routes.people]\nconnector = \"carddav\"\nprofile = \"people\"\ndirection = \"pull\"\nauthority = \"remote\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("Kim.md"),
            "---\nemail: kim@example.invalid\n---\n# Kim\n",
        )
        .unwrap();
        for (name, body) in [("team", TEAM), ("people", PEOPLE)] {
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
        vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
        install_host();
        (dir, paths)
    }

    fn run(
        paths: &VaultPaths,
        script: &str,
        sandbox: JsRuntimeSandbox,
        profile: Option<&str>,
        deterministic: bool,
    ) -> Result<Value, String> {
        evaluate_dataview_js_with_options(
            paths,
            script,
            None,
            DataviewJsEvalOptions {
                sandbox: Some(sandbox),
                permission_profile: profile.map(str::to_string),
                deterministic_static: deterministic,
                ..DataviewJsEvalOptions::default()
            },
        )
        .map(|result| result.value.unwrap_or(Value::Null))
        .map_err(|error| error.to_string())
    }

    fn strict(paths: &VaultPaths, script: &str) -> Value {
        run(paths, script, JsRuntimeSandbox::Strict, None, false).unwrap()
    }

    #[test]
    fn scripts_read_calendars_tasks_and_contacts_in_the_strict_tier() {
        let (_dir, paths) = vault();
        let window = r#"{ from: "2026-12-01", to: "2026-12-02" }"#;
        assert_eq!(
            strict(
                &paths,
                &format!("vault.calendar.agenda({window}).occurrences[0].summary")
            ),
            "Design review"
        );
        assert_eq!(
            strict(
                &paths,
                &format!("vault.calendar.agenda({window}).reproducible")
            ),
            false
        );
        assert_eq!(strict(&paths, &format!("dv.calendar({window}).length")), 1);
        assert_eq!(
            strict(
                &paths,
                r#"vault.calendar.events({ from: "2026-12-01", to: "2026-12-02", query: "room" }).events.length"#
            ),
            1
        );
        assert_eq!(
            strict(
                &paths,
                r#"vault.calendar.free({ from: "2026-12-01", to: "2026-12-02", minutes: 60, dayStart: "09:00", dayEnd: "12:00" }).slots.map((slot) => slot.minutes)"#
            ),
            json!([60, 60])
        );
        assert_eq!(
            strict(
                &paths,
                r#"vault.calendar.event("team", "review").events[0].summary"#
            ),
            "Design review"
        );
        assert_eq!(
            strict(&paths, "vault.calendar.tasks().tasks[0].summary"),
            "Milk"
        );
        assert_eq!(strict(&paths, "vault.calendar.sources().sources.length"), 2);
        assert_eq!(
            strict(&paths, r#"vault.contacts.search("ki").contacts[0].uid"#),
            "kim"
        );
        assert_eq!(strict(&paths, r#"dv.contacts("ki").length"#), 1);
        assert_eq!(
            strict(
                &paths,
                r#"vault.contacts.get("people", "kim").contact.person_notes[0].path"#
            ),
            "Kim.md"
        );
        assert_eq!(
            strict(
                &paths,
                r#"vault.contacts.forNote("Kim", { from: "2026-12-01", to: "2026-12-31" }).events[0].summary"#
            ),
            "Design review"
        );
    }

    #[test]
    fn sources_follow_the_profile_and_stay_out_of_reproducible_renders() {
        let (_dir, paths) = vault();
        let hidden = run(
            &paths,
            r#"vault.calendar.agenda({ from: "2026-12-01", to: "2026-12-02" }).sources.length"#,
            JsRuntimeSandbox::Strict,
            Some("readonly"),
            false,
        )
        .unwrap();
        assert_eq!(hidden, 0);
        let denied = run(
            &paths,
            r#"vault.calendar.agenda({ sources: ["team"] })"#,
            JsRuntimeSandbox::Strict,
            Some("readonly"),
            false,
        )
        .unwrap_err();
        assert!(denied.contains("team"), "{denied}");
        let static_mode = run(
            &paths,
            "vault.calendar.agenda()",
            JsRuntimeSandbox::Strict,
            None,
            true,
        )
        .unwrap_err();
        assert!(static_mode.contains("static mode"), "{static_mode}");
    }

    #[test]
    fn materialize_creates_an_event_note_once_from_the_fs_tier() {
        let (dir, paths) = vault();
        let script =
            r#"vault.calendar.materialize("team", "review", null, { path: "Meetings/Review" })"#;
        let refused = run(&paths, script, JsRuntimeSandbox::Strict, None, false).unwrap_err();
        assert!(refused.contains("fs"), "{refused}");
        let created = run(&paths, script, JsRuntimeSandbox::Fs, None, false).unwrap();
        assert_eq!(
            created,
            json!({ "path": "Meetings/Review.md", "created": true })
        );
        let note = std::fs::read_to_string(dir.path().join("Meetings/Review.md")).unwrap();
        assert!(note.contains("[[Kim]]"), "{note}");
        vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Incremental).unwrap();
        let again = run(&paths, script, JsRuntimeSandbox::Fs, None, false).unwrap();
        assert_eq!(
            again,
            json!({ "path": "Meetings/Review.md", "created": false })
        );
    }
}
