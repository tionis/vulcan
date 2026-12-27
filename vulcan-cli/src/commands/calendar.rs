//! `vulcan calendar`: stateless inspection and expansion of iCalendar files,
//! and the vault's calendar sources (read-only replicas of remote calendars).

use std::io::Read;
use std::path::Path;

use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp};
use vulcan_core::pim::occurrences::{Occurrence, OccurrenceTime};
use vulcan_core::pim::report::{
    expand_calendar, inspect_calendar, CalendarExpansion, CalendarInspection,
};
use vulcan_core::pim::tz::ZoneSource;

use serde_json::json;
use vulcan_app::integrations::{ensure_route_owner, route_applies_on_this_device};
use vulcan_app::pim::{
    list_sources, reference_routes, refresh_route, source_agenda, source_free, source_tasks,
    FreeOptions, ReadScope, RefreshOutcome, SourceAgenda, SourceFree, SourceTask, TaskStatusFilter,
};
use vulcan_core::config::IntegrationConnectorConfig;
use vulcan_core::{load_vault_config, PermissionGuard, VaultConfig, VaultPaths};

use crate::output::print_json;
use crate::{CalendarCommand, Cli, CliError, ContactCommand, ContactLookupFormat, OutputFormat};

/// Calendar files larger than this are refused.
const MAX_CALENDAR_BYTES: u64 = 32 * 1024 * 1024;
/// The default window length after `--from`.
const DEFAULT_WINDOW_DAYS: i64 = 30;
/// The default window length of `calendar agenda`.
const DEFAULT_AGENDA_DAYS: i64 = 7;

pub(crate) fn handle_calendar_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &CalendarCommand,
) -> Result<(), CliError> {
    match command {
        CalendarCommand::List => list_sources_command(cli, paths),
        CalendarCommand::Refresh { sources } => {
            let config = load_config(paths)?;
            refresh_sources(cli, paths, &config, sources)
        }
        CalendarCommand::Event {
            uid,
            source,
            offline,
        } => show_event(cli, paths, uid, source.as_deref(), *offline),
        CalendarCommand::MeetingNote {
            uid,
            source,
            occurrence,
            folder,
            dry_run,
            no_commit,
            offline,
        } => meeting_note(
            cli,
            paths,
            uid,
            source.as_deref(),
            occurrence.as_deref(),
            folder.as_deref(),
            *dry_run,
            *no_commit,
            *offline,
        ),
        CalendarCommand::Inbox { .. } => inbox_command(cli, paths, command),
        CalendarCommand::FullCalendar { command } => full_calendar(cli, paths, command),
        CalendarCommand::Types {
            command: crate::CalendarTypesCommand::Install { dry_run, no_commit },
        } => install_types(cli, paths, *dry_run, *no_commit),
        CalendarCommand::Agenda {
            from,
            to,
            zone,
            sources,
            series_limit,
            offline,
        } => {
            let guard = crate::selected_permission_guard(cli, paths)?;
            let zone = resolve_zone(zone.as_deref())?;
            let (from, to) = window(from.as_deref(), to.as_deref(), &zone, DEFAULT_AGENDA_DAYS)?;
            let config = load_config(paths)?;
            refresh_for_read(
                paths,
                &config,
                &guard,
                ReadScope::Calendars,
                sources,
                *offline,
            );
            let agenda = source_agenda(
                paths,
                &config,
                &guard,
                sources,
                from,
                to,
                &zone,
                *series_limit,
            )
            .map_err(CliError::operation)?;
            print_agenda(cli.output, &agenda, &zone)
        }
        CalendarCommand::Free { .. } => free_command(cli, paths, command),
        CalendarCommand::Tasks {
            source,
            status,
            zone,
            offline,
        } => tasks_command(
            cli,
            paths,
            source.as_deref(),
            status,
            zone.as_deref(),
            *offline,
        ),
        CalendarCommand::Inspect { file } => {
            let text = read_calendar(file)?;
            print_inspection(cli.output, &inspect_calendar(&text))
        }
        CalendarCommand::Expand {
            file,
            from,
            to,
            zone,
            series_limit,
        } => {
            let zone = resolve_zone(zone.as_deref())?;
            let (from, to) = window(from.as_deref(), to.as_deref(), &zone, DEFAULT_WINDOW_DAYS)?;
            let text = read_calendar(file)?;
            let expansion = expand_calendar(&text, from, to, &zone, (*series_limit).max(1));
            print_expansion(cli.output, &expansion, &zone)
        }
    }
}

fn free_command(cli: &Cli, paths: &VaultPaths, command: &CalendarCommand) -> Result<(), CliError> {
    let CalendarCommand::Free {
        minutes,
        from,
        to,
        zone,
        sources,
        day_start,
        day_end,
        all_day_busy,
        series_limit,
        offline,
    } = command
    else {
        unreachable!("free_command takes `calendar free`");
    };
    let guard = crate::selected_permission_guard(cli, paths)?;
    let zone = resolve_zone(zone.as_deref())?;
    let (from, to) = window(from.as_deref(), to.as_deref(), &zone, DEFAULT_AGENDA_DAYS)?;
    if *minutes < 1 {
        return Err(CliError::operation("--minutes must be at least 1"));
    }
    let day_hours = match (day_start, day_end) {
        (Some(start), Some(end)) => Some((parse_clock(start)?, parse_clock(end)?)),
        _ => None,
    };
    let config = load_config(paths)?;
    refresh_for_read(
        paths,
        &config,
        &guard,
        ReadScope::Calendars,
        sources,
        *offline,
    );
    let free = source_free(
        paths,
        &config,
        &guard,
        sources,
        from,
        to,
        &zone,
        *series_limit,
        FreeOptions {
            minutes: *minutes,
            day_hours,
            all_day_busy: *all_day_busy,
        },
    )
    .map_err(CliError::operation)?;
    print_free(cli.output, &free)
}

fn tasks_command(
    cli: &Cli,
    paths: &VaultPaths,
    source: Option<&str>,
    status: &str,
    zone: Option<&str>,
    offline: bool,
) -> Result<(), CliError> {
    let guard = crate::selected_permission_guard(cli, paths)?;
    let zone = resolve_zone(zone)?;
    let status = TaskStatusFilter::parse(status).map_err(CliError::operation)?;
    let config = load_config(paths)?;
    let only: Vec<String> = source.map(str::to_string).into_iter().collect();
    refresh_for_read(paths, &config, &guard, ReadScope::Calendars, &only, offline);
    let now = Timestamp::from_millisecond(vulcan_core::current_utc_timestamp_ms())
        .map_err(CliError::operation)?;
    let report = source_tasks(
        paths,
        &config,
        &guard,
        source,
        status,
        now,
        &zone,
        vulcan_core::pim::occurrences::DEFAULT_SERIES_LIMIT,
    )
    .map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        return print_json(&report);
    }
    note_unrefreshed(&report.sources);
    if report.tasks.is_empty() {
        println!("No tasks.");
    }
    for row in &report.tasks {
        println!("{}", task_line(row, &zone));
    }
    for diagnostic in &report.diagnostics {
        eprintln!("warning: {}: {}", diagnostic.source, diagnostic.message);
    }
    Ok(())
}

/// Notes on stderr which sources were never refreshed on this device.
fn note_unrefreshed(sources: &[vulcan_app::pim::query::SourceFreshness]) {
    for source in sources {
        if source.refreshed_unix_seconds.is_none() {
            eprintln!(
                "note: source `{}` has not been refreshed on this device; run `vulcan calendar refresh {}`",
                source.source, source.source
            );
        }
    }
}

/// `[x] Summary · due <when> [source]`.
fn task_line(row: &SourceTask, zone: &TimeZone) -> String {
    let task = &row.task;
    let mark = match task.status.as_str() {
        "COMPLETED" => "[x]",
        "CANCELLED" => "[-]",
        "IN-PROCESS" => "[/]",
        _ => "[ ]",
    };
    let when = |time: &OccurrenceTime| match time {
        OccurrenceTime::Date(date) => date.to_string(),
        OccurrenceTime::Floating(local) => local.strftime("%Y-%m-%d %H:%M").to_string(),
        OccurrenceTime::Instant { at, .. } => at
            .to_zoned(zone.clone())
            .strftime("%Y-%m-%d %H:%M")
            .to_string(),
    };
    let mut parts = vec![format!(
        "{mark} {}",
        task.summary.as_deref().unwrap_or("(untitled task)")
    )];
    if let Some(due) = &task.due {
        parts.push(format!("due {}", when(due)));
    } else if let Some(start) = &task.start {
        parts.push(format!("from {}", when(start)));
    }
    if let Some(priority) = task.priority {
        parts.push(format!("priority {priority}"));
    }
    format!("{}\t[{}]", parts.join(" · "), row.source)
}

fn resolve_zone(name: Option<&str>) -> Result<TimeZone, CliError> {
    match name {
        Some(name) => TimeZone::get(name)
            .map_err(|error| CliError::operation(format!("unknown zone `{name}`: {error}"))),
        None => Ok(TimeZone::system()),
    }
}

/// The `[--from, --to)` window, defaulting to today plus `default_days`.
fn window(
    from: Option<&str>,
    to: Option<&str>,
    zone: &TimeZone,
    default_days: i64,
) -> Result<(Timestamp, Timestamp), CliError> {
    let from = match from {
        Some(text) => parse_bound(text, zone)?,
        None => start_of_today(zone)?,
    };
    let to = match to {
        Some(text) => parse_bound(text, zone)?,
        None => from
            .to_zoned(zone.clone())
            .checked_add(Span::new().days(default_days))
            .map_err(CliError::operation)?
            .timestamp(),
    };
    if to <= from {
        return Err(CliError::operation("--to must be after --from"));
    }
    Ok((from, to))
}

fn print_agenda(
    output: OutputFormat,
    agenda: &SourceAgenda,
    zone: &TimeZone,
) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(agenda);
    }
    for source in &agenda.sources {
        if source.refreshed_unix_seconds.is_none() {
            eprintln!(
                "note: source `{}` has not been refreshed on this device; run `vulcan calendar refresh {}`",
                source.source, source.source
            );
        }
    }
    if agenda.occurrences.is_empty() && agenda.tasks.is_empty() {
        println!("No events between {} and {}.", agenda.from, agenda.to);
    }
    for row in &agenda.occurrences {
        println!("{}\t[{}]", human_line(&row.occurrence, zone), row.source);
    }
    if !agenda.tasks.is_empty() {
        println!("Tasks due:");
        for row in &agenda.tasks {
            println!("  {}", task_line(row, zone));
        }
    }
    for diagnostic in &agenda.diagnostics {
        eprintln!("warning: {}: {}", diagnostic.source, diagnostic.message);
    }
    Ok(())
}

/// A local clock time, `HH:MM` (or `HH:MM:SS`).
fn parse_clock(text: &str) -> Result<jiff::civil::Time, CliError> {
    text.trim()
        .parse::<jiff::civil::Time>()
        .map_err(|_| CliError::operation(format!("`{text}` is not a time of day (HH:MM)")))
}

fn print_free(output: OutputFormat, free: &SourceFree) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(free);
    }
    for source in &free.sources {
        if source.refreshed_unix_seconds.is_none() {
            eprintln!(
                "note: source `{}` has not been refreshed on this device; run `vulcan calendar refresh {}`",
                source.source, source.source
            );
        }
    }
    if free.slots.is_empty() {
        println!(
            "No open slot of {} minutes between {} and {}.",
            free.minutes, free.from, free.to
        );
    }
    for slot in &free.slots {
        println!("{} to {}\t({} min)", slot.start, slot.end, slot.minutes);
    }
    for diagnostic in &free.diagnostics {
        eprintln!("warning: {}: {}", diagnostic.source, diagnostic.message);
    }
    Ok(())
}

fn read_calendar(path: &Path) -> Result<String, CliError> {
    let mut bytes = Vec::new();
    if path.as_os_str() == "-" {
        std::io::stdin()
            .take(MAX_CALENDAR_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(CliError::operation)?;
    } else {
        std::fs::File::open(path)
            .and_then(|file| file.take(MAX_CALENDAR_BYTES + 1).read_to_end(&mut bytes))
            .map_err(|error| {
                CliError::operation(format!("cannot read {}: {error}", path.display()))
            })?;
    }
    if bytes.len() as u64 > MAX_CALENDAR_BYTES {
        return Err(CliError::operation(format!(
            "{} is larger than {} MiB",
            path.display(),
            MAX_CALENDAR_BYTES / 1024 / 1024
        )));
    }
    String::from_utf8(bytes)
        .map_err(|_| CliError::operation(format!("{} is not UTF-8 text", path.display())))
}

/// Parse a window bound: an RFC 3339 instant, a local date-time, or a date
/// (midnight), local values in `zone`.
fn parse_bound(text: &str, zone: &TimeZone) -> Result<Timestamp, CliError> {
    let text = text.trim();
    if let Ok(instant) = text.parse::<Timestamp>() {
        return Ok(instant);
    }
    let local = if let Ok(datetime) = text.parse::<DateTime>() {
        datetime
    } else if let Ok(date) = text.parse::<Date>() {
        date.to_datetime(jiff::civil::Time::midnight())
    } else {
        return Err(CliError::operation(format!(
            "`{text}` is not a date (YYYY-MM-DD), local date-time, or RFC 3339 instant"
        )));
    };
    zone.to_ambiguous_timestamp(local)
        .compatible()
        .map_err(CliError::operation)
}

fn start_of_today(zone: &TimeZone) -> Result<Timestamp, CliError> {
    let now = Timestamp::from_millisecond(vulcan_core::current_utc_timestamp_ms())
        .map_err(CliError::operation)?;
    let today = now.to_zoned(zone.clone()).date();
    zone.to_ambiguous_timestamp(today.to_datetime(jiff::civil::Time::midnight()))
        .compatible()
        .map_err(CliError::operation)
}

fn print_inspection(output: OutputFormat, inspection: &CalendarInspection) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(inspection);
    }
    let calendar = &inspection.calendar;
    println!("Calendar: {}", calendar.name.as_deref().unwrap_or("-"));
    let recurring = calendar
        .events
        .iter()
        .filter(|event| event.is_recurring())
        .count();
    let overrides = calendar
        .events
        .iter()
        .filter(|event| event.recurrence_id.is_some())
        .count();
    println!(
        "Events: {} ({recurring} recurring, {overrides} overrides)",
        calendar.events.len()
    );
    for zone in &inspection.zones {
        let source = match zone.source {
            Some(ZoneSource::Iana) => "IANA",
            Some(ZoneSource::Windows) => "Windows name",
            Some(ZoneSource::Embedded) => "VTIMEZONE",
            None => "unresolved",
        };
        match &zone.iana {
            Some(iana) if iana != &zone.tzid => {
                println!("Zone: {} -> {iana} ({source})", zone.tzid);
            }
            _ => println!("Zone: {} ({source})", zone.tzid),
        }
    }
    if !calendar.todos.is_empty() {
        println!("Tasks: {}", calendar.todos.len());
    }
    for (name, count) in &calendar.other_components {
        println!("Other: {count} {name}");
    }
    for diagnostic in &calendar.diagnostics {
        if diagnostic.line == 0 {
            println!("warning: {}", diagnostic.message);
        } else {
            println!("warning: line {}: {}", diagnostic.line, diagnostic.message);
        }
    }
    Ok(())
}

fn print_expansion(
    output: OutputFormat,
    expansion: &CalendarExpansion,
    zone: &TimeZone,
) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(expansion);
    }
    if expansion.occurrences.is_empty() {
        println!(
            "No occurrences between {} and {}.",
            expansion.window.from, expansion.window.to
        );
    }
    for occurrence in &expansion.occurrences {
        println!("{}", human_line(occurrence, zone));
    }
    for diagnostic in &expansion.diagnostics {
        if diagnostic.line == 0 {
            eprintln!("warning: {}", diagnostic.message);
        } else {
            eprintln!("warning: line {}: {}", diagnostic.line, diagnostic.message);
        }
    }
    Ok(())
}

fn human_line(occurrence: &Occurrence, zone: &TimeZone) -> String {
    let when = if let (OccurrenceTime::Date(start), OccurrenceTime::Date(end)) =
        (&occurrence.start, &occurrence.end)
    {
        let last = end.yesterday().unwrap_or(*end);
        if last <= *start {
            format!("{start} (all day)")
        } else {
            format!("{start} to {last} (all day)")
        }
    } else {
        let start = occurrence.span.0.to_zoned(zone.clone());
        let end = occurrence.span.1.to_zoned(zone.clone());
        if start.date() == end.date() {
            format!(
                "{} {}-{}",
                start.date(),
                start.strftime("%H:%M"),
                end.strftime("%H:%M")
            )
        } else {
            format!(
                "{} to {}",
                start.strftime("%Y-%m-%d %H:%M"),
                end.strftime("%Y-%m-%d %H:%M")
            )
        }
    };
    let mut line = format!(
        "{when}  {}",
        occurrence.summary.as_deref().unwrap_or("(no title)")
    );
    if let Some(location) = &occurrence.location {
        line.push_str(" @ ");
        line.push_str(location);
    }
    if occurrence.overridden {
        line.push_str(" [changed]");
    }
    line
}

fn load_config(paths: &VaultPaths) -> Result<VaultConfig, CliError> {
    let loaded = load_vault_config(paths);
    if let Some(diagnostic) = loaded.diagnostics.first() {
        return Err(CliError::operation(format!(
            "fix the configuration first: {}",
            diagnostic.message
        )));
    }
    Ok(loaded.config)
}

fn environment(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// Refreshes the sources a read is about to use that are older than their
/// `max_age_seconds`. A source that cannot be refreshed is reported on stderr
/// and the read answers from its replica.
fn refresh_for_read(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &impl vulcan_core::PermissionGuard,
    scope: ReadScope,
    only: &[String],
    offline: bool,
) {
    let outcome =
        vulcan_app::pim::refresh_for_read(paths, config, guard, scope, only, offline, &environment);
    for stale in &outcome.stale {
        let age = stale.refreshed_unix_seconds.map_or_else(
            || "it was never refreshed on this device".to_string(),
            |at| format!("showing data from {}", describe_time(at)),
        );
        eprintln!(
            "warning: source `{}` could not be refreshed ({}); {age}",
            stale.source, stale.error
        );
    }
}

fn refresh_sources(
    cli: &Cli,
    paths: &VaultPaths,
    config: &VaultConfig,
    names: &[String],
) -> Result<(), CliError> {
    let guard = crate::selected_permission_guard(cli, paths)?;
    let names = if names.is_empty() {
        let all: Vec<String> = reference_routes(config)
            .filter(|(name, route)| {
                route.enabled
                    && route_applies_on_this_device(route)
                    && guard.check_source_read(name).is_ok()
            })
            .map(|(name, _)| name.clone())
            .collect();
        if all.is_empty() {
            return Err(CliError::operation(
                "no enabled calendar sources apply on this device",
            ));
        }
        all
    } else {
        names.to_vec()
    };
    let mut refreshed = Vec::new();
    let mut failed = Vec::new();
    for name in &names {
        let result = config
            .integrations
            .routes
            .get(name)
            .filter(|route| route.connector.is_reference_source())
            .ok_or_else(|| {
                vulcan_app::AppError::operation(format!("no calendar source named `{name}`"))
            })
            .and_then(|route| {
                guard
                    .check_source_read(name)
                    .map_err(vulcan_app::AppError::operation)?;
                ensure_route_owner(name, route)
            })
            .and_then(|()| refresh_route(paths, config, name, &environment));
        match result {
            Ok(report) => {
                if cli.output != OutputFormat::Json {
                    print_refresh_line(&report);
                }
                refreshed.push(report);
            }
            Err(error) => {
                if cli.output != OutputFormat::Json {
                    eprintln!("{name}: refresh failed: {error}");
                }
                failed.push(json!({"source": name, "error": error.to_string()}));
            }
        }
    }
    if cli.output == OutputFormat::Json {
        print_json(&json!({"refreshed": refreshed, "failed": failed}))?;
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(CliError::issues(format!(
            "{} of {} source(s) failed to refresh",
            failed.len(),
            names.len()
        )))
    }
}

/// `integration run <route>` for a reference source: a refresh. A dry run
/// only reports what would happen; it never contacts the server.
pub(crate) fn run_reference_route(
    cli: &Cli,
    paths: &VaultPaths,
    config: &VaultConfig,
    name: &str,
    dry_run: bool,
) -> Result<(), CliError> {
    let route = &config.integrations.routes[name];
    if dry_run {
        let report = vulcan_app::integrations::reference_route_plan(config, name)
            .map_err(CliError::operation)?;
        if cli.output == OutputFormat::Json {
            return print_json(&report);
        }
        println!(
            "{name}: would refresh the `{}` replica (no vault changes)",
            route.connector.as_str()
        );
        return Ok(());
    }
    if !route.enabled {
        return Err(CliError::operation(format!(
            "integration route `{name}` is disabled"
        )));
    }
    crate::selected_permission_guard(cli, paths)?
        .check_source_read(name)
        .map_err(CliError::operation)?;
    ensure_route_owner(name, route).map_err(CliError::operation)?;
    let report = refresh_route(paths, config, name, &environment).map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        return print_json(&report);
    }
    print_refresh_line(&report);
    if let Some(fan_out) = &report.fan_out {
        for diagnostic in &fan_out.diagnostics {
            eprintln!("warning: {diagnostic}");
        }
        for hook in &fan_out.hooks {
            if let Some(message) = &hook.message {
                eprintln!("warning: plugin `{}`: {message}", hook.plugin);
            }
        }
    }
    Ok(())
}

fn print_refresh_line(report: &vulcan_app::pim::RefreshReport) {
    match report.outcome {
        RefreshOutcome::Updated => println!(
            "{}: updated, {} events ({} bytes)",
            report.source, report.events, report.bytes
        ),
        RefreshOutcome::NotModified => {
            println!("{}: not modified, {} events", report.source, report.events);
        }
    }
}

/// The contacts a `contact` command asks for, after refreshing stale sources.
fn find_contacts(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &impl vulcan_core::PermissionGuard,
    command: &ContactCommand,
) -> Result<Vec<vulcan_app::pim::SourceContact>, CliError> {
    Ok(match command {
        ContactCommand::Search {
            query,
            source,
            limit,
            offline,
            ..
        } => {
            refresh_for_read(
                paths,
                config,
                guard,
                ReadScope::Contacts,
                source.as_slice(),
                *offline,
            );
            vulcan_app::pim::search_contacts(
                paths,
                config,
                guard,
                query,
                source.as_deref(),
                (*limit).max(1),
            )
            .map_err(CliError::operation)?
        }
        ContactCommand::Show {
            uid,
            source,
            offline,
        } => {
            refresh_for_read(
                paths,
                config,
                guard,
                ReadScope::Contacts,
                source.as_slice(),
                *offline,
            );
            let found = vulcan_app::pim::find_contact(paths, config, guard, uid, source.as_deref())
                .map_err(CliError::operation)?;
            if found.is_empty() {
                return Err(CliError::operation(format!(
                    "no contact with UID `{uid}` in the readable contact sources"
                )));
            }
            found
        }
        _ => Vec::new(),
    })
}

/// `contacts` as a mail client's address lookup reads them: one line per
/// email address, most preferred first, contacts without one left out.
fn mail_lookup(contacts: &[vulcan_app::pim::SourceContact], format: ContactLookupFormat) -> String {
    let field = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut lines = Vec::new();
    for row in contacts {
        let contact = &row.contact;
        let name = field(&contact.display_name().unwrap_or_default());
        let organization = field(&contact.organization.join(", "));
        let mut emails: Vec<_> = contact.emails.iter().collect();
        emails.sort_by_key(|email| email.preference.unwrap_or(u8::MAX));
        for email in emails {
            let address = field(&email.value);
            if address.is_empty() {
                continue;
            }
            lines.push(match format {
                ContactLookupFormat::Mutt => format!("{address}\t{name}\t{organization}"),
                ContactLookupFormat::Aerc => format!("{address}\t{name}"),
            });
        }
    }
    if format == ContactLookupFormat::Mutt {
        // mutt shows the first line as a status message.
        lines.insert(0, format!("vulcan: {} addresses", lines.len()));
    }
    lines.into_iter().map(|line| line + "\n").collect()
}

fn show_event(
    cli: &Cli,
    paths: &VaultPaths,
    uid: &str,
    source: Option<&str>,
    offline: bool,
) -> Result<(), CliError> {
    let guard = crate::selected_permission_guard(cli, paths)?;
    let config = load_config(paths)?;
    refresh_for_read(
        paths,
        &config,
        &guard,
        ReadScope::Calendars,
        &source.map(str::to_string).into_iter().collect::<Vec<_>>(),
        offline,
    );
    let events = vulcan_app::pim::find_events(paths, &config, &guard, uid, source)
        .map_err(CliError::operation)?;
    if events.is_empty() {
        return Err(CliError::operation(format!(
            "no event with UID `{uid}` in the readable calendar sources"
        )));
    }
    if cli.output == OutputFormat::Json {
        return print_json(&events);
    }
    print_events(&events);
    Ok(())
}

fn describe_time(unix_seconds: u64) -> String {
    i64::try_from(unix_seconds)
        .ok()
        .and_then(|seconds| Timestamp::from_second(seconds).ok())
        .map_or_else(
            || unix_seconds.to_string(),
            |timestamp| format!("refreshed {}", timestamp.strftime("%Y-%m-%d %H:%M:%S UTC")),
        )
}

fn describe_date_value(value: &vulcan_core::pim::ical::DateValue) -> String {
    use vulcan_core::pim::ical::DateValue;
    match value {
        DateValue::Date(date) => format!("{date} (all day)"),
        DateValue::Floating(datetime) => format!("{datetime} (floating)"),
        DateValue::Utc(instant) => instant.to_string(),
        DateValue::Zoned { datetime, tzid } => format!("{datetime} {tzid}"),
    }
}

/// `vulcan contact`: contacts from the vault's contact sources.
pub(crate) fn handle_contact_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &ContactCommand,
) -> Result<(), CliError> {
    if let Some(result) = super::contacts::handle_contact_note_command(cli, paths, command) {
        return result;
    }
    let guard = crate::selected_permission_guard(cli, paths)?;
    let config = load_config(paths)?;
    let contacts = find_contacts(paths, &config, &guard, command)?;
    if let ContactCommand::Search {
        format: Some(format),
        ..
    } = command
    {
        print!("{}", mail_lookup(&contacts, *format));
        return Ok(());
    }
    if cli.output == OutputFormat::Json {
        return print_json(&contacts);
    }
    if contacts.is_empty() {
        println!("No matching contacts.");
    }
    let detailed = matches!(command, ContactCommand::Show { .. });
    for row in &contacts {
        let contact = &row.contact;
        let name = contact
            .display_name()
            .unwrap_or_else(|| "(unnamed)".to_string());
        let email = contact
            .emails
            .first()
            .map_or("", |email| email.value.as_str());
        let phone = contact
            .phones
            .first()
            .map_or("", |phone| phone.value.as_str());
        if !detailed {
            println!("{name}\t{email}\t{phone}\t[{}]", row.source);
            continue;
        }
        println!("{name} [{}]", row.source);
        if let Some(uid) = &contact.uid {
            println!("  uid: {uid}");
        }
        if !contact.organization.is_empty() {
            println!("  organization: {}", contact.organization.join(", "));
        }
        if let Some(title) = &contact.title {
            println!("  title: {title}");
        }
        for (label, values) in [
            ("email", &contact.emails),
            ("phone", &contact.phones),
            ("url", &contact.urls),
        ] {
            for value in values {
                let kind = value
                    .label
                    .clone()
                    .or_else(|| (!value.types.is_empty()).then(|| value.types.join(",")));
                match kind {
                    Some(kind) => println!("  {label} ({kind}): {}", value.value),
                    None => println!("  {label}: {}", value.value),
                }
            }
        }
        if let Some(birthday) = &contact.birthday {
            let month_day = format!(
                "{:02}-{:02}",
                birthday.month.unwrap_or(0),
                birthday.day.unwrap_or(0)
            );
            match birthday.year {
                Some(year) => println!("  birthday: {year}-{month_day}"),
                None => println!("  birthday: --{month_day}"),
            }
        }
        if let Some(note) = &contact.note {
            println!("  note: {note}");
        }
        for note in &row.linked_notes {
            println!("  linked note: {note}");
        }
        for person in &row.person_notes {
            println!("  person note: {} (by {})", person.path, person.matched_by);
        }
    }
    Ok(())
}

fn print_events(events: &[vulcan_app::pim::SourceEvent]) {
    for row in events {
        let event = &row.event;
        let kind = if event.recurrence_id.is_some() {
            "override"
        } else if event.is_recurring() {
            "series"
        } else {
            "event"
        };
        println!(
            "{} [{}] ({kind})",
            event.summary.as_deref().unwrap_or("(untitled)"),
            row.source
        );
        if let Some(start) = &event.start {
            println!("  start: {}", describe_date_value(start));
        }
        if let Some(end) = &event.end {
            println!("  end: {}", describe_date_value(end));
        }
        for rule in &event.rrule {
            println!("  repeats: {rule}");
        }
        if let Some(location) = &event.location {
            println!("  location: {location}");
        }
        if let Some(status) = &event.status {
            println!("  status: {status}");
        }
        if let Some(organizer) = &event.organizer {
            println!("  organizer: {organizer}");
        }
        for attendee in &event.attendees {
            println!(
                "  attendee: {}",
                attendee.name.as_deref().unwrap_or(&attendee.address)
            );
        }
        for note in &row.linked_notes {
            println!("  linked note: {note}");
        }
        if let Some(description) = &event.description {
            println!("  {}", description.replace('\n', "\n  "));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn meeting_note(
    cli: &Cli,
    paths: &VaultPaths,
    uid: &str,
    source: Option<&str>,
    occurrence: Option<&str>,
    folder: Option<&str>,
    dry_run: bool,
    no_commit: bool,
    offline: bool,
) -> Result<(), CliError> {
    let guard = crate::selected_permission_guard(cli, paths)?;
    let config = load_config(paths)?;
    refresh_for_read(
        paths,
        &config,
        &guard,
        ReadScope::Calendars,
        &source.map(str::to_string).into_iter().collect::<Vec<_>>(),
        offline,
    );
    let plan = vulcan_app::pim::meeting::plan_meeting_note(
        paths, &config, &guard, uid, source, occurrence, folder,
    )
    .map_err(CliError::operation)?;
    if !dry_run {
        let auto_commit = crate::AutoCommitPolicy::for_mutation(paths, no_commit);
        let report =
            vulcan_app::pim::meeting::create_meeting_note(paths, &plan, cli.permissions.as_deref())
                .map_err(CliError::operation)?;
        vulcan_app::scan::refresh_cache_for_paths(paths, &report.changed_paths)
            .map_err(CliError::operation)?;
        auto_commit
            .commit(
                paths,
                "meeting-note",
                &report.changed_paths,
                cli.permissions.as_deref(),
                cli.verbosity(),
            )
            .map_err(CliError::operation)?;
    }
    if cli.output == OutputFormat::Json {
        return print_json(&serde_json::json!({ "dry_run": dry_run, "plan": plan }));
    }
    let verb = if dry_run { "Would create" } else { "Created" };
    println!("{verb} {}", plan.path);
    for name in &plan.ambiguous {
        eprintln!("note: `{name}` matches several person notes; written as plain text");
    }
    Ok(())
}

/// `calendar inbox`: refresh each task-inbox source (unless `offline`),
/// then run its inbox under the caller's permission profile.
fn inbox_command(cli: &Cli, paths: &VaultPaths, command: &CalendarCommand) -> Result<(), CliError> {
    let CalendarCommand::Inbox {
        sources: names,
        dry_run,
        no_commit,
        offline,
    } = command
    else {
        return Ok(());
    };
    let options = vulcan_app::pim::inbox::InboxOptions {
        dry_run: *dry_run,
        no_commit: *no_commit,
    };
    let config = load_config(paths)?;
    let guard = crate::selected_permission_guard(cli, paths)?;
    let names: Vec<String> = if names.is_empty() {
        let all: Vec<String> = reference_routes(&config)
            .filter(|(_, route)| {
                route.enabled
                    && route.task_inbox.is_some()
                    && (options.dry_run || route_applies_on_this_device(route))
            })
            .map(|(name, _)| name.clone())
            .collect();
        if all.is_empty() {
            return Err(CliError::operation(
                "no enabled calendar source with `task_inbox` applies on this device",
            ));
        }
        all
    } else {
        names.clone()
    };
    let mut reports = Vec::new();
    let mut failed = Vec::new();
    for name in &names {
        match run_inbox(cli, paths, &config, &guard, name, options, *offline) {
            Ok(report) => reports.push(report),
            Err(error) => {
                if cli.output != OutputFormat::Json {
                    eprintln!("{name}: {error}");
                }
                failed.push(json!({"source": name, "error": error.to_string()}));
            }
        }
    }
    if cli.output == OutputFormat::Json {
        print_json(&json!({"inboxes": reports, "failed": failed}))?;
    } else {
        for report in &reports {
            print_inbox(report);
        }
    }
    let failures = failed.len()
        + reports
            .iter()
            .filter(|report| report.has_failures())
            .count();
    if failures > 0 {
        return Err(CliError::issues(format!(
            "{failures} of {} task inbox(es) failed or left tasks to retry",
            names.len()
        )));
    }
    Ok(())
}

/// One source's inbox for `calendar inbox`: refresh it unless `offline`,
/// then run the inbox under the caller's profile.
fn run_inbox(
    cli: &Cli,
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &vulcan_core::ProfilePermissionGuard,
    name: &str,
    options: vulcan_app::pim::inbox::InboxOptions,
    offline: bool,
) -> Result<vulcan_app::pim::inbox::TaskInboxReport, vulcan_app::AppError> {
    let route = config
        .integrations
        .routes
        .get(name)
        .filter(|route| route.task_inbox.is_some())
        .ok_or_else(|| {
            vulcan_app::AppError::operation(format!(
                "no calendar source with `task_inbox` named `{name}`"
            ))
        })?;
    if !options.dry_run {
        ensure_route_owner(name, route)?;
    }
    if !offline {
        guard
            .check_source_read(name)
            .map_err(vulcan_app::AppError::operation)?;
        if let Err(error) =
            vulcan_app::pim::refresh_route_with(paths, config, name, &environment, false)
        {
            eprintln!("warning: {name}: refresh failed, using the replica: {error}");
        }
    }
    if options.dry_run {
        return vulcan_app::pim::inbox::run_task_inbox(
            paths,
            config,
            name,
            guard,
            cli.permissions.as_deref(),
            &NoServer,
            options,
        );
    }
    inbox_live(
        paths,
        config,
        name,
        guard,
        cli.permissions.as_deref(),
        options,
    )
}

#[cfg(feature = "web")]
fn inbox_live(
    paths: &VaultPaths,
    config: &VaultConfig,
    name: &str,
    guard: &vulcan_core::ProfilePermissionGuard,
    permission_profile: Option<&str>,
    options: vulcan_app::pim::inbox::InboxOptions,
) -> Result<vulcan_app::pim::inbox::TaskInboxReport, vulcan_app::AppError> {
    let server = vulcan_app::pim::inbox::caldav_task_server(paths, config, name, &environment)?;
    vulcan_app::pim::inbox::run_task_inbox(
        paths,
        config,
        name,
        guard,
        permission_profile,
        server.as_ref(),
        options,
    )
}

#[cfg(not(feature = "web"))]
fn inbox_live(
    _paths: &VaultPaths,
    _config: &VaultConfig,
    _name: &str,
    _guard: &vulcan_core::ProfilePermissionGuard,
    _permission_profile: Option<&str>,
    _options: vulcan_app::pim::inbox::InboxOptions,
) -> Result<vulcan_app::pim::inbox::TaskInboxReport, vulcan_app::AppError> {
    Err(vulcan_app::AppError::operation(
        "the task inbox writes to CalDAV and requires the `web` feature",
    ))
}

/// The server of a dry run, which never writes.
struct NoServer;

impl vulcan_app::pim::inbox::TaskServer for NoServer {
    fn complete(
        &self,
        _href: &str,
        _etag: Option<&str>,
        _body: &str,
    ) -> Result<vulcan_app::pim::inbox::ServerWrite, vulcan_app::AppError> {
        Err(vulcan_app::AppError::operation("a dry run writes nothing"))
    }

    fn delete(
        &self,
        _href: &str,
        _etag: Option<&str>,
    ) -> Result<vulcan_app::pim::inbox::ServerWrite, vulcan_app::AppError> {
        Err(vulcan_app::AppError::operation("a dry run writes nothing"))
    }
}

fn print_inbox(report: &vulcan_app::pim::inbox::TaskInboxReport) {
    use vulcan_app::pim::inbox::{NoteAction, ServerAction};
    if report.items.is_empty() {
        println!("{}: no new tasks", report.source);
    }
    for item in &report.items {
        let title = item.summary.as_deref().unwrap_or(&item.uid);
        let note = item.note.as_deref().unwrap_or("-");
        let note_part = match item.note_action {
            NoteAction::Created if report.dry_run => format!("would create {note}"),
            NoteAction::Created => format!("created {note}"),
            NoteAction::Adopted => format!("adopted {note}"),
            NoteAction::Existing => format!("note {note}"),
            NoteAction::None => "no note".to_string(),
        };
        let server_part = match item.server {
            ServerAction::Completed => "completed on the server",
            ServerAction::Deleted => "deleted from the server",
            ServerAction::Gone => "already gone from the server",
            ServerAction::Planned => match report.after {
                vulcan_core::config::TaskInboxAfterConfig::Complete => {
                    "would complete it on the server"
                }
                vulcan_core::config::TaskInboxAfterConfig::Delete => {
                    "would delete it from the server"
                }
            },
            ServerAction::WaitingForCommit => "waiting for the note to be committed",
            ServerAction::Changed => "changed on the server; retried after the next refresh",
            ServerAction::Failed => "failed",
            ServerAction::None => "",
        };
        println!("{}: {title}: {note_part}; {server_part}", report.source);
        if let Some(message) = item
            .message
            .as_deref()
            .filter(|_| item.server == ServerAction::Failed)
        {
            eprintln!("  {message}");
        }
    }
    for diagnostic in &report.diagnostics {
        eprintln!("note: {}: {diagnostic}", report.source);
    }
}

fn list_sources_command(cli: &Cli, paths: &VaultPaths) -> Result<(), CliError> {
    let config = load_config(paths)?;
    let guard = crate::selected_permission_guard(cli, paths)?;
    let sources = list_sources(paths, &config, &guard).map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        return print_json(&sources);
    }
    if sources.is_empty() {
        println!("No calendar sources configured.");
    }
    for source in sources {
        let refreshed = source
            .refreshed_unix_seconds
            .map_or_else(|| "never refreshed".to_string(), describe_time);
        let state = if source.enabled { "" } else { " (disabled)" };
        let items = if source.connector == IntegrationConnectorConfig::Carddav {
            format!("{} contacts", source.contacts)
        } else {
            format!("{} events", source.events)
        };
        println!(
            "{}\t{}\t{items}\t{refreshed}{state}",
            source.name,
            source.connector.as_str(),
        );
        if let Some(error) = source.last_error {
            println!("  last refresh failed: {error}");
        }
    }
    Ok(())
}

fn install_types(
    cli: &Cli,
    paths: &VaultPaths,
    dry_run: bool,
    no_commit: bool,
) -> Result<(), CliError> {
    let auto_commit = crate::AutoCommitPolicy::for_mutation(paths, no_commit);
    let report =
        vulcan_app::pim::types::install_starter_types(paths, cli.permissions.as_deref(), dry_run)
            .map_err(CliError::operation)?;
    if !dry_run && !report.installed.is_empty() {
        vulcan_app::scan::refresh_cache_for_paths(paths, &report.installed)
            .map_err(CliError::operation)?;
        auto_commit
            .commit(
                paths,
                "calendar-types",
                &report.installed,
                cli.permissions.as_deref(),
                cli.verbosity(),
            )
            .map_err(CliError::operation)?;
    }
    if cli.output == OutputFormat::Json {
        return print_json(&report);
    }
    let verb = if dry_run {
        "would install"
    } else {
        "installed"
    };
    for path in &report.installed {
        println!("{verb} {path}");
    }
    for path in &report.kept {
        println!("kept {path} (already exists)");
    }
    Ok(())
}

fn full_calendar(
    cli: &Cli,
    paths: &VaultPaths,
    command: &crate::CalendarFullCalendarCommand,
) -> Result<(), CliError> {
    use vulcan_app::pim::full_calendar as adapter;
    match command {
        crate::CalendarFullCalendarCommand::List => {
            let notes = adapter::local_event_notes(paths).map_err(CliError::operation)?;
            if cli.output == OutputFormat::Json {
                return print_json(&notes);
            }
            if notes.is_empty() {
                println!("No local event notes.");
            }
            for note in &notes {
                match (&note.native, &note.error) {
                    (_, Some(error)) => {
                        println!("{}\t[{}]\terror: {error}", note.path, note.calendar);
                    }
                    (Some(native), None) => {
                        let rule = native
                            .set
                            .get("rrule")
                            .and_then(serde_json::Value::as_str)
                            .map_or_else(String::new, |rule| format!("\t{rule}"));
                        println!("{}\t[{}]{rule}", note.path, note.calendar);
                        for line in &native.notes {
                            println!("  note: {line}");
                        }
                    }
                    (None, None) => {}
                }
            }
            Ok(())
        }
        crate::CalendarFullCalendarCommand::Migrate { dry_run, no_commit } => {
            let auto_commit = crate::AutoCommitPolicy::for_mutation(paths, *no_commit);
            let report = adapter::migrate_local_events(paths, *dry_run, cli.permissions.as_deref())
                .map_err(CliError::operation)?;
            if !dry_run && !report.changed.is_empty() {
                auto_commit
                    .commit(
                        paths,
                        "full-calendar-migrate",
                        &report.changed,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
            }
            if cli.output == OutputFormat::Json {
                return print_json(&report);
            }
            let verb = if *dry_run {
                "would migrate"
            } else {
                "migrated"
            };
            for path in &report.changed {
                println!("{verb} {path}");
            }
            for note in report.notes.iter().filter(|note| note.error.is_some()) {
                println!(
                    "skipped {}: {}",
                    note.path,
                    note.error.as_deref().unwrap_or_default()
                );
            }
            Ok(())
        }
        crate::CalendarFullCalendarCommand::ImportSettings { dry_run } => {
            let config = load_config(paths)?;
            let report =
                adapter::import_settings(paths, &config, *dry_run).map_err(CliError::operation)?;
            if cli.output == OutputFormat::Json {
                return print_json(&report);
            }
            let verb = if *dry_run { "would import" } else { "imported" };
            for source in &report.imported {
                println!(
                    "{verb} {} as `{}` ({})",
                    source.name, source.route, source.connector
                );
                if let Some(variable) = &source.password_env {
                    println!("  set its password in the environment variable {variable}");
                }
            }
            for line in &report.skipped {
                println!("skipped {line}");
            }
            for line in &report.warnings {
                eprintln!("warning: {line}");
            }
            Ok(())
        }
    }
}
