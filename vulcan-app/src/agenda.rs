//! A vault's agenda for one day: what is late, what is due, what comes up the
//! week after, what happens that day, and, for today, what got done yesterday. The morning digest
//! renders it; anything else that needs "my day" (an `/agenda` command, a
//! calendar view, an assistant) reads the same structure.
//!
//! Every read goes through the caller's permission profile, so an agenda never
//! shows a task, reminder, event or inbox note the profile cannot read.

use crate::tasks::reminders::ReminderSettings;
use crate::tasks::{build_task_reminders_report_with_guard, build_tasks_query_result_with_guard};
use crate::AppError;
use jiff::civil::Date;
use jiff::Span;
use serde::Serialize;
use serde_json::Value;
use vulcan_core::expression::functions::parse_date_like_string;
use vulcan_core::tasks::inline_task_title;
use vulcan_core::{load_vault_config, PermissionGuard, ProfilePermissionGuard, VaultPaths};

/// Days past due after which an open task counts as slipping.
pub const SLIPPING_AFTER_DAYS: i64 = 7;

/// Days after today that "this week" covers.
pub const WEEK_DAYS: i64 = 7;

/// One vault's agenda for `day`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct VaultAgenda {
    /// The agenda's day (`YYYY-MM-DD`).
    pub day: String,
    /// Today in the vault's reminder timezone (`YYYY-MM-DD`).
    pub today: String,
    /// Open tasks due or scheduled before `day`, oldest first.
    pub overdue: Vec<AgendaTask>,
    /// Open tasks due or scheduled on `day`.
    pub today_tasks: Vec<AgendaTask>,
    /// Open tasks due or scheduled in the [`WEEK_DAYS`] days after `day`.
    pub this_week: Vec<AgendaTask>,
    /// Reminders on `day` still to come.
    pub reminders: Vec<AgendaReminder>,
    /// Events written in `day`'s daily note, then `day`'s events from the
    /// calendar sources the profile may read, in time order.
    pub events: Vec<AgendaEvent>,
    /// Birthdays on `day`, from the contact sources the profile may read.
    pub birthdays: Vec<crate::pim::SourceBirthday>,
    /// Titles of tasks completed yesterday; only on today's agenda.
    pub done_yesterday: Vec<String>,
    /// Open entries in the inbox note, when the profile can read it; only on
    /// today's agenda.
    pub inbox: Option<usize>,
    /// What was captured yesterday: the entries under `bot.daily_heading` in
    /// yesterday's daily note, and open inbox entries that carry yesterday's
    /// date. Only on today's agenda.
    pub captured_yesterday: Vec<String>,
    /// Open tasks that were rescheduled (pushed to later dates) in the past 7 days.
    pub postponed: Vec<AgendaTask>,
}

impl VaultAgenda {
    /// Whether there is nothing worth a message.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.overdue.is_empty()
            && self.today_tasks.is_empty()
            && self.this_week.is_empty()
            && self.reminders.is_empty()
            && self.events.is_empty()
            && self.birthdays.is_empty()
            && self.done_yesterday.is_empty()
            && self.captured_yesterday.is_empty()
            && self.postponed.is_empty()
            && self.inbox.unwrap_or(0) == 0
    }

    /// Overdue tasks that have slipped for [`SLIPPING_AFTER_DAYS`] or more.
    pub fn slipping(&self) -> impl Iterator<Item = &AgendaTask> {
        self.overdue
            .iter()
            .filter(|task| task.days_late >= SLIPPING_AFTER_DAYS)
    }
}

/// An open task on the agenda.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgendaTask {
    /// What the task commands take: `path:line` for an inline task, the note
    /// path for a task note.
    pub reference: String,
    pub title: String,
    /// The due date, else the scheduled date, as written (`YYYY-MM-DD`,
    /// optionally with a time).
    pub date: String,
    /// Days from that date to the agenda's day: positive when late, zero on
    /// the day, negative ahead.
    pub days_late: i64,
}

/// A reminder still to come today.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgendaReminder {
    /// Wall-clock `HH:MM` in the reminder timezone.
    pub time: String,
    pub title: String,
}

/// An event today: from the daily note, or from a calendar source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgendaEvent {
    /// `HH:MM`, or `None` for an all-day event.
    pub time: Option<String>,
    pub title: String,
    /// The calendar source, for events not written in the daily note.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Today's agenda of the vault at `paths` at `now_ms`, as `guard` may see
/// it. The caller refreshes the cache first if it may be stale.
pub fn build_vault_agenda(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    now_ms: i64,
) -> Result<VaultAgenda, AppError> {
    build_vault_agenda_for(paths, guard, now_ms, None)
}

/// The agenda for `day` (today in the vault's reminder timezone when
/// `None`) as seen at `now_ms`. A day other than today has no "done
/// yesterday" and no inbox count; a past day has no reminders still to come.
pub fn build_vault_agenda_for(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    now_ms: i64,
    day: Option<Date>,
) -> Result<VaultAgenda, AppError> {
    let config = load_vault_config(paths).config;
    let settings = ReminderSettings::from_config(&config.tasks.reminders)?;
    let real_today = settings.timezone.date_at(now_ms);
    let today = day.unwrap_or(real_today);
    let is_today = today == real_today;
    let day = |offset: i64| {
        today
            .checked_add(Span::new().days(offset))
            .map_err(|_| AppError::operation(format!("date out of range: {today}")))
    };
    let after_week = day(WEEK_DAYS + 1)?;

    let mut agenda = VaultAgenda {
        day: today.to_string(),
        today: real_today.to_string(),
        ..VaultAgenda::default()
    };
    let open = build_tasks_query_result_with_guard(
        paths,
        &format!(
            "NOT (done OR status.type is cancelled)\n\
             (due before {after_week}) OR (scheduled before {after_week})\n\
             sort by due"
        ),
        guard,
    )?;
    for task in open
        .tasks
        .iter()
        .filter_map(|task| agenda_task(task, today))
    {
        match task.days_late {
            late if late > 0 => agenda.overdue.push(task),
            0 => agenda.today_tasks.push(task),
            _ => agenda.this_week.push(task),
        }
    }
    agenda.overdue.sort_by_key(|task| -task.days_late);

    if is_today {
        let yesterday = day(-1)?;
        let done =
            build_tasks_query_result_with_guard(paths, &format!("done on {yesterday}"), guard)?;
        agenda.done_yesterday = done
            .tasks
            .iter()
            .filter_map(|task| agenda_task(task, today))
            .map(|task| task.title)
            .collect();
        agenda.captured_yesterday = captured_on(paths, guard, &config, yesterday);
        
        // Find tasks that were postponed (rescheduled to later dates) in the past 7 days.
        let week_ago = day(-7)?;
        agenda.postponed = detect_postponed_tasks(
            paths, guard, today, week_ago, &open.tasks
        );
    }

    let end_ms = settings
        .timezone
        .instant_ms(day(1)?.to_datetime(jiff::civil::Time::midnight()))
        .unwrap_or(now_ms);
    if end_ms > now_ms {
        let minutes_left = ((end_ms - now_ms) / 60_000).max(1);
        let reminders = build_task_reminders_report_with_guard(
            paths,
            &format!("{minutes_left}m"),
            Some(guard),
        )?;
        agenda.reminders = reminders
            .reminders
            .iter()
            .filter(|reminder| !reminder.overdue)
            .filter_map(|reminder| {
                let at = settings
                    .timezone
                    .local_datetime(parse_date_like_string(&reminder.notify_at)?);
                (at.date() == today).then(|| AgendaReminder {
                    time: at.strftime("%H:%M").to_string(),
                    title: reminder.title.clone(),
                })
            })
            .collect();
    }

    let today_text = today.to_string();
    agenda.events = vulcan_core::list_daily_note_events(paths, &today_text, &today_text)
        .map_err(AppError::operation)?
        .into_iter()
        .filter(|note| guard.check_read_path(&note.path).is_ok())
        .flat_map(|note| note.events)
        .map(|event| AgendaEvent {
            time: (event.start_time != "all-day").then_some(event.start_time),
            title: event.title,
            source: None,
        })
        .collect();
    agenda
        .events
        .extend(source_events(paths, &config, guard, today, &settings));
    agenda
        .events
        .sort_by(|left, right| left.time.cmp(&right.time));
    // Contact sources are device-local replicas; an unreadable one only
    // leaves birthdays out.
    agenda.birthdays = crate::pim::birthdays_on(paths, &config, guard, today).unwrap_or_default();

    agenda.inbox = is_today
        .then(|| crate::inbox::inbox_path(&config.inbox).ok())
        .flatten()
        .filter(|path| guard.check_read_path(path).is_ok())
        .and_then(|path| std::fs::read_to_string(paths.vault_root().join(path)).ok())
        .map(|text| crate::inbox::count_inbox_entries(&text, config.inbox.heading.as_deref()));
    Ok(agenda)
}

/// Today's events from the calendar sources `guard` may read. A source that
/// cannot be read only leaves its events out of the agenda.
fn source_events(
    paths: &VaultPaths,
    config: &vulcan_core::VaultConfig,
    guard: &ProfilePermissionGuard,
    today: Date,
    settings: &ReminderSettings,
) -> Vec<AgendaEvent> {
    let zone = settings.timezone.time_zone();
    let bounds = [today, today.tomorrow().unwrap_or(today)].map(|day| {
        zone.to_ambiguous_timestamp(day.to_datetime(jiff::civil::Time::midnight()))
            .compatible()
            .ok()
    });
    let [Some(from), Some(to)] = bounds else {
        return Vec::new();
    };
    let Ok(found) = crate::pim::source_agenda(
        paths,
        config,
        guard,
        &[],
        from,
        to,
        zone,
        vulcan_core::pim::occurrences::DEFAULT_SERIES_LIMIT,
    ) else {
        return Vec::new();
    };
    found
        .occurrences
        .into_iter()
        .filter(|row| row.occurrence.status.as_deref() != Some("CANCELLED"))
        .map(|row| {
            use vulcan_core::pim::occurrences::OccurrenceTime;
            let time = match &row.occurrence.start {
                OccurrenceTime::Date(_) => None,
                OccurrenceTime::Floating(local) => Some(local.strftime("%H:%M").to_string()),
                OccurrenceTime::Instant { at, .. } => {
                    Some(at.to_zoned(zone.clone()).strftime("%H:%M").to_string())
                }
            };
            // An event that started before today shows as all day.
            let time = time.filter(|_| row.occurrence.span.0 >= from);
            AgendaEvent {
                time,
                title: row
                    .occurrence
                    .summary
                    .clone()
                    .unwrap_or_else(|| "(untitled event)".to_string()),
                source: Some(row.source),
            }
        })
        .collect()
}

/// The entries captured on `day`: see [`VaultAgenda::captured_yesterday`].
/// Notes the profile cannot read, or that do not exist, add nothing.
fn captured_on(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    config: &vulcan_core::VaultConfig,
    day: Date,
) -> Vec<String> {
    let day_text = day.to_string();
    let read = |path: &str| {
        guard
            .check_read_path(path)
            .ok()
            .and_then(|()| std::fs::read_to_string(paths.vault_root().join(path)).ok())
    };
    let mut captured = Vec::new();
    if let Some(heading) = config.bot.daily_heading.as_deref() {
        let daily = vulcan_core::expected_periodic_note_path(&config.periodic, "daily", &day_text)
            .and_then(|path| read(&path));
        if let Some(text) = daily {
            captured.extend(
                crate::inbox::open_list_entries(&text, Some(heading))
                    .into_iter()
                    .map(|entry| capture_text(entry, &day_text)),
            );
        }
    }
    let inbox = crate::inbox::inbox_path(&config.inbox)
        .ok()
        .and_then(|path| read(&path));
    if let Some(text) = inbox {
        captured.extend(
            crate::inbox::open_list_entries(&text, config.inbox.heading.as_deref())
                .into_iter()
                .filter(|entry| entry.contains(&day_text))
                .map(|entry| capture_text(entry, &day_text)),
        );
    }
    captured.retain(|entry| !entry.is_empty());
    captured
}

/// A captured entry without the open checkbox, date, and time a capture
/// format puts in front of the text.
fn capture_text(entry: &str, day: &str) -> String {
    let mut rest = entry.strip_prefix("[ ]").unwrap_or(entry).trim_start();
    loop {
        let (token, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let is_time = token.len() <= 5
            && token.split_once(':').is_some_and(|(hours, minutes)| {
                !hours.is_empty()
                    && minutes.len() == 2
                    && hours
                        .bytes()
                        .chain(minutes.bytes())
                        .all(|b| b.is_ascii_digit())
            });
        if token.is_empty() || !(token == day || is_time) {
            break;
        }
        rest = after.trim_start();
    }
    rest.to_string()
}

fn agenda_task(task: &Value, today: Date) -> Option<AgendaTask> {
    let text = |key: &str| {
        task.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
    };
    let path = text("path")?;
    let (reference, title) = if task.get("taskSource").and_then(Value::as_str) == Some("file") {
        let title = text("title")
            .or_else(|| text("text"))
            .unwrap_or(path.clone());
        (path, title)
    } else {
        let line = task.get("line")?.as_i64()?;
        (
            format!("{path}:{line}"),
            inline_task_title(&text("text").unwrap_or_default()),
        )
    };
    let date = text("due")
        .or_else(|| text("scheduled"))
        .unwrap_or_default();
    let days_late = date
        .get(..10)
        .and_then(|day| Date::strptime("%Y-%m-%d", day).ok())
        .and_then(|day| day.until(today).ok())
        .map_or(0, |span| i64::from(span.get_days()));
    Some(AgendaTask {
        reference,
        title,
        date,
        days_late,
    })
}


/// Find tasks that were rescheduled to later dates in the past 7 days.
/// For now, this returns an empty list; a full implementation would analyze git history
/// to find frontmatter changes where `scheduled` or `due` moved forward.
fn detect_postponed_tasks(
    _paths: &VaultPaths,
    _guard: &ProfilePermissionGuard,
    _today: Date,
    _week_ago: Date,
    _tasks: &[serde_json::Value],
) -> Vec<AgendaTask> {
    // TODO: Implement by analyzing git blame for each task to find dates that moved forward
    // For now, return empty list to unblock the feature.
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::capture_text;

    #[test]
    fn capture_text_drops_the_checkbox_date_and_time() {
        let day = "2026-11-26";
        assert_eq!(capture_text("2026-11-26 07:30 buy milk", day), "buy milk");
        assert_eq!(capture_text("[ ] 9:05 call Anna", day), "call Anna");
        assert_eq!(capture_text("plain text", day), "plain text");
        // Only leading stamps go; a date or time later in the text stays.
        assert_eq!(
            capture_text("meet at 10:00 on 2026-11-26", day),
            "meet at 10:00 on 2026-11-26"
        );
        assert_eq!(capture_text("12:30", day), "");
    }
}
