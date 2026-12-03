//! `TaskNotes`' calendar model: which entries a task puts on a calendar for a
//! range of days.
//!
//! A port of `buildCalendarEntries` from `@tasknotes/model` 0.3.1
//! (`src/calendar.ts`), which `TaskNotes` 5.1's calendar view draws: the
//! scheduled and due dates, the scheduled-to-due span, time entries, and for
//! a recurring task its next scheduled occurrence, the rule's other
//! occurrences ("pattern"), and the completed and skipped instances it
//! recorded. The model's conformance scenarios
//! (`testdata/scenarios.json`, MIT, © Callum Alpass) are the tests.
//!
//! Dates are civil values in the vault's time zone: a date-only value is
//! all day, a date-time without an offset is wall-clock time there, and one
//! with `Z` or an offset is an instant.

use crate::expression::value::DataviewTimeZone;
use crate::pim::ical::DateValue;
use crate::pim::recurrence::{expand_matching, Bounds, Rule};
use jiff::civil::{Date, DateTime, Time};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};

const MINUTE_MS: i64 = 60_000;

/// A task, as the calendar reads it. Dates are as stored.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct CalendarTask {
    #[serde(default)]
    pub id: Option<String>,
    pub path: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub scheduled: Option<String>,
    #[serde(default)]
    pub due: Option<String>,
    /// Minutes.
    #[serde(default, rename = "timeEstimate")]
    pub time_estimate: Option<f64>,
    #[serde(default)]
    pub recurrence: Option<String>,
    #[serde(default)]
    pub recurrence_anchor: Option<String>,
    #[serde(default)]
    pub recurrence_original_date: Option<String>,
    #[serde(default)]
    pub recurrence_parent: Option<String>,
    #[serde(default)]
    pub occurrence_date: Option<String>,
    #[serde(default)]
    pub complete_instances: Vec<String>,
    #[serde(default)]
    pub skipped_instances: Vec<String>,
    #[serde(default, rename = "timeEntries")]
    pub time_entries: Vec<CalendarTimeEntry>,
    #[serde(default, rename = "dateCreated")]
    pub date_created: Option<String>,
    #[serde(default, rename = "googleCalendarExceptionOriginalScheduled")]
    pub google_exception_original_scheduled: Option<String>,
    #[serde(default, rename = "googleCalendarMovedOriginalDates")]
    pub google_moved_original_dates: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct CalendarTimeEntry {
    #[serde(rename = "startTime")]
    pub start_time: String,
    #[serde(default, rename = "endTime")]
    pub end_time: Option<String>,
}

impl CalendarTask {
    /// The task's id, or else its path.
    #[must_use]
    pub fn calendar_id(&self) -> &str {
        self.id
            .as_deref()
            .filter(|id| !id.is_empty())
            .unwrap_or(&self.path)
    }

    /// The task with the dates the model cannot read dropped, as the plugin
    /// does before projecting it, and a space between date and time read as
    /// `T`.
    #[must_use]
    pub fn with_valid_dates(mut self, zone: DataviewTimeZone) -> Self {
        let zone = Zone::new(zone);
        let date = |value: Option<String>| value.and_then(|value| zone.valid(&value));
        let dates = |values: Vec<String>| {
            values
                .into_iter()
                .filter_map(|value| zone.valid(&value))
                .collect()
        };
        self.scheduled = date(self.scheduled.take());
        self.due = date(self.due.take());
        self.date_created = date(self.date_created.take());
        self.complete_instances = dates(std::mem::take(&mut self.complete_instances));
        self.skipped_instances = dates(std::mem::take(&mut self.skipped_instances));
        self.time_entries.retain_mut(|entry| {
            let Some(start) = zone.valid(&entry.start_time) else {
                return false;
            };
            entry.start_time = start;
            match entry.end_time.take() {
                None => true,
                Some(end) => zone.valid(&end).is_some_and(|end| {
                    entry.end_time = Some(end);
                    true
                }),
            }
        });
        self
    }
}

/// What the view shows. The defaults are the model's.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[allow(clippy::struct_excessive_bools)] // the view's toggles
pub struct CalendarSettings {
    pub show_scheduled: bool,
    pub show_due: bool,
    pub show_scheduled_to_due_span: bool,
    pub show_recurring: bool,
    pub show_completed_recurring_instances: bool,
    pub show_skipped_recurring_instances: bool,
    pub show_time_entries: bool,
    pub show_overdue_on_today: bool,
    /// List views hide all-day entries when the all-day slot is off.
    pub show_all_day_slot: Option<bool>,
    /// The layout shown (`listWeek`, `dayGridMonth`, ...).
    pub calendar_view: Option<String>,
    pub hide_completed_from_overdue: bool,
    pub completed_statuses: Vec<String>,
    pub default_timed_minutes: i64,
    pub default_all_day_days: i64,
}

impl Default for CalendarSettings {
    fn default() -> Self {
        Self {
            show_scheduled: true,
            show_due: true,
            show_scheduled_to_due_span: false,
            show_recurring: true,
            show_completed_recurring_instances: true,
            show_skipped_recurring_instances: true,
            show_time_entries: true,
            show_overdue_on_today: false,
            show_all_day_slot: None,
            calendar_view: None,
            hide_completed_from_overdue: true,
            completed_statuses: vec!["done".to_string()],
            default_timed_minutes: 60,
            default_all_day_days: 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CalendarEntryType {
    Scheduled,
    Due,
    ScheduledToDueSpan,
    Recurring,
    TimeEntry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RecurringKind {
    /// The task's own scheduled date.
    NextScheduled,
    /// Another occurrence of the rule.
    Pattern,
    /// A completed or skipped instance.
    Recorded,
}

/// One thing a task puts on the calendar.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[allow(clippy::struct_excessive_bools)] // the model's entry, field for field
pub struct CalendarEntry {
    pub id: String,
    pub task_id: String,
    pub title: String,
    #[serde(rename = "type")]
    pub entry_type: CalendarEntryType,
    pub start: String,
    /// Exclusive; absent when the default length applies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    pub all_day: bool,
    pub duration_minutes: i64,
    pub is_completed: bool,
    pub is_skipped: bool,
    pub start_editable: bool,
    pub duration_editable: bool,
    pub edit_reason: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recurring_kind: Option<RecurringKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recurring_template_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_entry_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_materialized_occurrence: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub occurrence_parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_overdue_on_today: Option<bool>,
}

/// The days to fill, `start` inclusive and `end` exclusive: dates, local
/// date-times, or instants.
#[derive(Debug, Clone, Deserialize)]
pub struct CalendarRange {
    pub start: String,
    pub end: String,
}

pub struct CalendarInput<'a> {
    pub tasks: &'a [CalendarTask],
    pub range: &'a CalendarRange,
    pub zone: DataviewTimeZone,
    /// An instant or local date-time.
    pub now: &'a str,
    pub settings: &'a CalendarSettings,
    /// Parent task (id or path) → the dates of occurrence notes made from
    /// it, including ones outside the view's rows.
    pub materialized_occurrences: &'a HashMap<String, Vec<String>>,
}

/// Every task's entries in the range. `None` when the range or `now` does
/// not read.
#[must_use]
pub fn build_calendar_entries(input: &CalendarInput<'_>) -> Option<Vec<CalendarEntry>> {
    let zone = Zone::new(input.zone);
    let start = zone.instant(&input.range.start)?;
    let end = zone.instant(&input.range.end)?;
    if end <= start {
        return None;
    }
    let now = zone.instant(input.now)?;
    let materialized = materialized_index(input.tasks, input.materialized_occurrences);
    let empty = HashSet::new();
    let context = Context {
        zone: &zone,
        settings: input.settings,
        bounds: (start, end),
        now,
    };
    Some(
        input
            .tasks
            .iter()
            .flat_map(|task| {
                let dates = materialized.get(task.calendar_id()).unwrap_or(&empty);
                task_entries(task, &context, dates)
            })
            .collect(),
    )
}

/// A stored date as shown: `YYYY-MM-DD` when all day, else the local
/// `YYYY-MM-DDTHH:MM` in `zone`.
#[must_use]
pub fn local_civil(value: &str, zone: DataviewTimeZone) -> String {
    if !timed(value) {
        return day(value).to_string();
    }
    let zone = Zone::new(zone);
    zone.instant(value)
        .map_or_else(|| value.to_string(), |ms| zone.civil(ms, false))
}

/// `normalizeTaskReference`: a link or path as a lower-case path without
/// `.md`.
fn normalize_reference(value: &str) -> String {
    let path = link_path(value).replace('\\', "/");
    let path = path.trim_start_matches('/');
    let path = path
        .strip_suffix(".md")
        .or_else(|| path.strip_suffix(".MD"))
        .unwrap_or(path);
    path.trim().to_lowercase()
}

/// The target of `[[target#heading|alias]]` or `[text](target)`, else the
/// text itself.
#[must_use]
pub fn link_path(value: &str) -> String {
    let trimmed = value.trim();
    if let Some(inner) = trimmed
        .strip_prefix("[[")
        .and_then(|rest| rest.strip_suffix("]]"))
    {
        let target = inner.split(['|', '#']).next().unwrap_or(inner).trim();
        if !target.is_empty() {
            return target.to_string();
        }
    }
    if let Some((_, rest)) = trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.split_once("]("))
    {
        if let Some(target) = rest.strip_suffix(')') {
            let target = target.split('#').next().unwrap_or(target).trim();
            return target.replace("%20", " ");
        }
    }
    trimmed.to_string()
}

fn materialized_index(
    tasks: &[CalendarTask],
    external: &HashMap<String, Vec<String>>,
) -> HashMap<String, HashSet<String>> {
    let mut aliases = HashMap::new();
    for task in tasks {
        let id = task.calendar_id().to_string();
        aliases.insert(normalize_reference(&task.path), id.clone());
        aliases.insert(normalize_reference(&id), id);
    }
    let mut result: HashMap<String, HashSet<String>> = HashMap::new();
    let mut add = |parent: &str, date: &str| {
        let key = aliases
            .get(&normalize_reference(parent))
            .cloned()
            .unwrap_or_else(|| parent.to_string());
        result.entry(key).or_default().insert(day(date).to_string());
    };
    let mut external: Vec<_> = external.iter().collect();
    external.sort();
    for (parent, dates) in external {
        for date in dates {
            add(parent, date);
        }
    }
    for task in tasks {
        if let (Some(parent), Some(date)) = (&task.recurrence_parent, &task.occurrence_date) {
            add(parent, date);
        }
    }
    result
}

// ── Civil dates in a zone ────────────────────────────────────────────────────

struct Zone {
    zone: DataviewTimeZone,
    instants: RefCell<HashMap<String, Option<i64>>>,
}

impl Zone {
    fn new(zone: DataviewTimeZone) -> Self {
        Self {
            zone,
            instants: RefCell::new(HashMap::new()),
        }
    }

    /// `calendarDateToInstant`: a date or local date-time in this zone (the
    /// earlier instant when the clock repeats, later when it skips), or an
    /// instant.
    fn instant(&self, value: &str) -> Option<i64> {
        if let Some(cached) = self.instants.borrow().get(value) {
            return *cached;
        }
        let instant = self.parse_instant(value);
        self.instants
            .borrow_mut()
            .insert(value.to_string(), instant);
        instant
    }

    fn parse_instant(&self, value: &str) -> Option<i64> {
        if let Some((wall, fraction)) = civil_wall_ms(value) {
            return Some(wall - self.zone.offset_ms_for_wall(wall) + fraction);
        }
        // An instant: `T` and a trailing `Z` or offset.
        let (_, time) = value.split_once('T')?;
        let offset = time.ends_with(['Z', 'z'])
            || time
                .rfind(['+', '-'])
                .is_some_and(|at| time[at + 1..].chars().filter(char::is_ascii_digit).count() == 4);
        if !offset {
            return None;
        }
        let mut text = value.to_string();
        // `+0530` as `+05:30`.
        if let Some(at) = text.rfind(['+', '-']) {
            let tail = &text[at + 1..];
            if at > 10 && tail.len() == 4 && tail.chars().all(|c| c.is_ascii_digit()) {
                text.insert(at + 3, ':');
            }
        }
        text.parse::<jiff::Timestamp>()
            .ok()
            .map(jiff::Timestamp::as_millisecond)
    }

    /// `calendarInstantToDate`: the local date, or date and minute.
    fn civil(&self, ms: i64, all_day: bool) -> String {
        let local = self.zone.localize_utc_ms(ms);
        let datetime = jiff::Timestamp::from_millisecond(local).map_or_else(
            |_| DateTime::default(),
            |timestamp| timestamp.to_zoned(jiff::tz::TimeZone::UTC).datetime(),
        );
        if all_day {
            datetime.date().strftime("%Y-%m-%d").to_string()
        } else {
            datetime.strftime("%Y-%m-%dT%H:%M").to_string()
        }
    }

    /// `calendarDate`: the value, or it with `T` for a space, when it reads.
    fn valid(&self, value: &str) -> Option<String> {
        let value = value.trim();
        if self.instant(value).is_some() {
            return Some(value.to_string());
        }
        let spaced =
            value.get(10..11) == Some(" ") && value[11..].starts_with(|c: char| c.is_ascii_digit());
        let candidate = if spaced {
            format!("{}T{}", &value[..10], &value[11..])
        } else {
            return None;
        };
        self.instant(&candidate).map(|_| candidate)
    }
}

/// A `YYYY-MM-DD[THH:MM[:SS[.fff]]]` value as milliseconds of wall-clock
/// time (read as UTC), and its fraction of a second.
fn civil_wall_ms(value: &str) -> Option<(i64, i64)> {
    let date: Date = parse_day(value)?;
    let rest = &value[10..];
    let (hour, minute, second, fraction) = if rest.is_empty() {
        (0, 0, 0, 0)
    } else {
        let time = rest.strip_prefix('T')?;
        let digits = |text: &str| -> Option<i8> {
            (text.len() == 2 && text.chars().all(|c| c.is_ascii_digit()))
                .then(|| text.parse().ok())
                .flatten()
        };
        let hour = digits(time.get(..2)?)?;
        if time.get(2..3)? != ":" {
            return None;
        }
        let minute = digits(time.get(3..5)?)?;
        let tail = &time[5..];
        let (second, fraction) = if tail.is_empty() {
            (0, 0)
        } else {
            let tail = tail.strip_prefix(':')?;
            let second = digits(tail.get(..2)?)?;
            let fraction = match &tail[2..] {
                "" => 0,
                more => {
                    let digits = more.strip_prefix('.')?;
                    if digits.is_empty()
                        || digits.len() > 3
                        || !digits.chars().all(|c| c.is_ascii_digit())
                    {
                        return None;
                    }
                    format!("{digits:0<3}").parse().ok()?
                }
            };
            (second, fraction)
        };
        (hour, minute, second, fraction)
    };
    let time = Time::new(hour, minute, second, 0).ok()?;
    let wall = date
        .to_datetime(time)
        .to_zoned(jiff::tz::TimeZone::UTC)
        .ok()?
        .timestamp()
        .as_millisecond();
    Some((wall, fraction))
}

fn parse_day(value: &str) -> Option<Date> {
    let text = value.get(..10)?;
    let bytes = text.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    text.parse().ok()
}

fn day(value: &str) -> &str {
    value.get(..10).unwrap_or(value)
}

fn add_days(value: &str, days: i64) -> String {
    parse_day(value)
        .and_then(|date| date.checked_add(jiff::Span::new().days(days)).ok())
        .map_or_else(
            || day(value).to_string(),
            |date| date.strftime("%Y-%m-%d").to_string(),
        )
}

fn days_between(start: &str, end: &str) -> i64 {
    match (parse_day(start), parse_day(end)) {
        (Some(start), Some(end)) => (end - start).get_days().into(),
        _ => 0,
    }
}

fn timed(value: &str) -> bool {
    value.contains('T')
}

/// `new Date(ms).toISOString()`.
fn iso_instant(ms: i64) -> String {
    let datetime = jiff::Timestamp::from_millisecond(ms).map_or_else(
        |_| DateTime::default(),
        |timestamp| timestamp.to_zoned(jiff::tz::TimeZone::UTC).datetime(),
    );
    format!(
        "{}.{:03}Z",
        datetime.strftime("%Y-%m-%dT%H:%M:%S"),
        ms.rem_euclid(1000)
    )
}

// ── One task ─────────────────────────────────────────────────────────────────

struct Context<'a> {
    zone: &'a Zone,
    settings: &'a CalendarSettings,
    bounds: (i64, i64),
    now: i64,
}

#[allow(clippy::too_many_lines)] // one pass, as the model's buildTaskEntries
fn task_entries(
    task: &CalendarTask,
    context: &Context<'_>,
    materialized: &HashSet<String>,
) -> Vec<CalendarEntry> {
    let settings = context.settings;
    let zone = context.zone;
    let (bounds_start, bounds_end) = context.bounds;
    let instant = |value: &str| zone.instant(value).unwrap_or(0);
    let civil = |value: &str| {
        if timed(value) {
            zone.civil(instant(value), false)
        } else {
            value.to_string()
        }
    };
    let day_of = |value: &str| day(&civil(value)).to_string();
    let end_at = |ms: i64| {
        let local = zone.civil(ms, false);
        // A repeated hour cannot be told apart by its clock alone.
        if zone.instant(&local) == Some(ms) {
            local
        } else {
            iso_instant(ms)
        }
    };
    let start_day = zone.civil(bounds_start, true);
    let end_date = zone.civil(bounds_end, true);
    let end_day = if bounds_end > instant(&end_date) {
        add_days(&end_date, 1)
    } else {
        end_date
    };
    let task_id = task.calendar_id().to_string();
    let is_completed = settings
        .completed_statuses
        .iter()
        .any(|status| Some(status.as_str()) == task.status.as_deref());
    let today = zone.civil(context.now, true);
    let estimate = task.time_estimate.filter(|minutes| *minutes != 0.0);
    let visible = |entry: &CalendarEntry| {
        let start = instant(&entry.start);
        let end = entry.end.as_deref().map_or(start, instant);
        start < bounds_end
            && if end > start {
                end > bounds_start
            } else {
                start >= bounds_start
            }
    };
    let base = |entry_type: CalendarEntryType, start: &str, id: String, end: Option<String>| {
        let all_day = !timed(start);
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
        let duration_minutes = match &end {
            Some(end) if all_day => days_between(start, end) * 1440,
            Some(end) => ((instant(end) - instant(start)) as f64 / MINUTE_MS as f64).round() as i64,
            None if all_day => settings.default_all_day_days * 1440,
            None => settings.default_timed_minutes,
        };
        let mut entry = CalendarEntry {
            id,
            task_id: task_id.clone(),
            title: task.title.clone(),
            entry_type,
            start: start.to_string(),
            end,
            all_day,
            duration_minutes,
            is_completed,
            is_skipped: false,
            start_editable: true,
            duration_editable: matches!(
                entry_type,
                CalendarEntryType::Scheduled
                    | CalendarEntryType::Recurring
                    | CalendarEntryType::TimeEntry
            ),
            edit_reason: match entry_type {
                CalendarEntryType::TimeEntry => "time-entry",
                CalendarEntryType::Due => "deadline-marker",
                CalendarEntryType::ScheduledToDueSpan => "span-shift",
                _ => "date",
            },
            recurring_kind: None,
            instance_date: None,
            recurring_template_time: None,
            time_entry_index: None,
            is_materialized_occurrence: None,
            occurrence_parent: None,
            is_overdue_on_today: None,
        };
        if let (Some(parent), Some(date)) = (&task.recurrence_parent, &task.occurrence_date) {
            entry.is_materialized_occurrence = Some(true);
            entry.instance_date = Some(day(date).to_string());
            entry.occurrence_parent = Some(parent.clone());
        }
        entry
    };
    #[allow(clippy::cast_possible_truncation)]
    let duration_end = |start: &str| {
        estimate.map(|minutes| {
            if timed(start) {
                end_at(instant(start) + (minutes * 60_000.0) as i64)
            } else {
                add_days(day(start), (minutes / 1440.0).ceil() as i64)
            }
        })
    };
    let scheduled_entry = |start: &str| {
        base(
            CalendarEntryType::Scheduled,
            start,
            format!("scheduled-{task_id}"),
            duration_end(start),
        )
    };
    let due_entry = |start: &str| {
        let end = timed(start).then(|| {
            let half_hour = instant(start) + 30 * MINUTE_MS;
            let midnight = instant(&add_days(&zone.civil(instant(start), true), 1));
            end_at(half_hour.min(midnight))
        });
        base(CalendarEntryType::Due, start, format!("due-{task_id}"), end)
    };
    let spans = |scheduled_input: &str, due_input: &str| -> Vec<CalendarEntry> {
        let scheduled = civil(scheduled_input);
        let due = civil(due_input);
        if instant(&due) <= instant(&scheduled) {
            return Vec::new();
        }
        if !timed(&scheduled) {
            let entry = base(
                CalendarEntryType::ScheduledToDueSpan,
                day(&scheduled),
                format!("span-{task_id}"),
                Some(add_days(day(&due), 1)),
            );
            return if visible(&entry) {
                vec![entry]
            } else {
                Vec::new()
            };
        }
        // Clip long spans to the range, keeping overnight work that reaches
        // into it.
        #[allow(clippy::cast_possible_truncation)]
        let lookback = ((estimate.unwrap_or(0.0) / 1440.0).ceil() as i64).max(1);
        let earliest = add_days(&start_day, -lookback);
        let first = if day(&scheduled) > earliest.as_str() {
            day(&scheduled).to_string()
        } else {
            earliest
        };
        let last = if day(&due) < end_day.as_str() {
            day(&due).to_string()
        } else {
            end_day.clone()
        };
        let mut result = Vec::new();
        let mut current = first;
        while current <= last {
            let start = format!("{current}T{}", &scheduled[11..16]);
            let entry = base(
                CalendarEntryType::ScheduledToDueSpan,
                &start,
                format!("span-{task_id}-{current}"),
                duration_end(&start),
            );
            if visible(&entry) {
                result.push(entry);
            }
            current = add_days(&current, 1);
        }
        result
    };

    let mut entries = Vec::new();
    let mut generated: Vec<CalendarEntry> = Vec::new();
    let mut include_scheduled = settings.show_scheduled;
    let mut include_due = settings.show_due;
    let mut allow_span = true;
    if let (Some(recurrence), Some(scheduled)) = (&task.recurrence, &task.scheduled) {
        if settings.show_recurring
            || settings.show_completed_recurring_instances
            || settings.show_skipped_recurring_instances
        {
            let next_date = day_of(scheduled);
            let next_identity =
                if task.recurrence_anchor.as_deref().unwrap_or("scheduled") == "scheduled" {
                    task.recurrence_original_date
                        .as_deref()
                        .map(str::trim)
                        .filter(|date| date.len() == 10 && parse_day(date).is_some())
                        .map_or_else(|| next_date.clone(), str::to_string)
                } else {
                    next_date.clone()
                };
            let scheduled_clock = || {
                let civil = civil(scheduled);
                civil
                    .get(11..16)
                    .map_or_else(|| "09:00".to_string(), str::to_string)
            };
            let template_time = dtstart_clock(recurrence).unwrap_or_else(scheduled_clock);
            let span_offset = match &task.due {
                Some(due)
                    if settings.show_scheduled_to_due_span && instant(due) > instant(scheduled) =>
                {
                    Some(days_between(&civil(scheduled), &civil(due)))
                }
                _ => None,
            };
            #[allow(clippy::cast_possible_truncation)]
            let reach = span_offset
                .unwrap_or(0)
                .max((estimate.unwrap_or(0.0) / 1440.0).ceil() as i64);
            let search_start = add_days(&start_day, -reach);
            let mut moved: HashSet<String> =
                task.google_moved_original_dates.iter().cloned().collect();
            if next_identity != next_date {
                moved.insert(next_identity.clone());
            }
            if let Some(original) = &task.google_exception_original_scheduled {
                moved.insert(day(original).to_string());
            }
            let mut dates: Vec<(String, RecurringKind)> = Vec::new();
            if settings.show_recurring {
                dates.push((next_identity.clone(), RecurringKind::NextScheduled));
                // Occurrence dates are civil anchors: read the rule without
                // its zone, from the task's local scheduled date.
                let rule = strip_tzid(recurrence);
                for occurrence in recurring_days(
                    &rule,
                    Some(&civil(scheduled)),
                    task.date_created.as_deref(),
                    &search_start,
                    &end_day,
                ) {
                    if occurrence.as_str() >= search_start.as_str()
                        && occurrence < end_day
                        && occurrence != next_identity
                        && !moved.contains(&occurrence)
                    {
                        dates.push((occurrence, RecurringKind::Pattern));
                    }
                }
            }
            let mut recorded: Vec<&String> = Vec::new();
            if settings.show_completed_recurring_instances {
                recorded.extend(&task.complete_instances);
            }
            if settings.show_skipped_recurring_instances {
                recorded.extend(&task.skipped_instances);
            }
            recorded.sort();
            for date in recorded {
                if date.as_str() >= search_start.as_str() && date.as_str() < end_day.as_str() {
                    dates.push((date.clone(), RecurringKind::Recorded));
                }
            }
            let mut emitted = HashSet::new();
            for (date, kind) in dates {
                let completed = task.complete_instances.contains(&date);
                let skipped = task.skipped_instances.contains(&date);
                if emitted.contains(&date)
                    || materialized.contains(&date)
                    || (kind != RecurringKind::Recorded
                        && ((completed && !settings.show_completed_recurring_instances)
                            || (skipped && !settings.show_skipped_recurring_instances)))
                {
                    continue;
                }
                let clock = if kind == RecurringKind::NextScheduled {
                    scheduled_clock()
                } else {
                    template_time.clone()
                };
                let start = if kind == RecurringKind::NextScheduled {
                    scheduled.clone()
                } else if timed(scheduled) {
                    format!("{date}T{clock}")
                } else {
                    date.clone()
                };
                let placement = if kind == RecurringKind::NextScheduled {
                    next_date.clone()
                } else {
                    date.clone()
                };
                let recurring_entries = match (span_offset, &task.due) {
                    (Some(offset), Some(due)) => {
                        let due_end = format!(
                            "{}{}",
                            add_days(&placement, offset),
                            if timed(due) {
                                format!("T{}", &civil(due)[11..16])
                            } else {
                                String::new()
                            }
                        );
                        spans(&start, &due_end)
                    }
                    _ => vec![scheduled_entry(&start)],
                };
                for mut entry in recurring_entries {
                    let span = entry.entry_type == CalendarEntryType::ScheduledToDueSpan;
                    entry.id = if span {
                        format!(
                            "span-{}-{task_id}-{date}-{}",
                            match kind {
                                RecurringKind::NextScheduled => "next-scheduled",
                                RecurringKind::Pattern => "pattern",
                                RecurringKind::Recorded => "recorded",
                            },
                            day(&entry.start)
                        )
                    } else {
                        format!(
                            "{}-{task_id}-{date}",
                            match kind {
                                RecurringKind::NextScheduled => "next-scheduled",
                                RecurringKind::Pattern => "recurring",
                                RecurringKind::Recorded => "recurring-recorded",
                            }
                        )
                    };
                    if !span && kind != RecurringKind::NextScheduled {
                        entry.entry_type = CalendarEntryType::Recurring;
                    }
                    entry.recurring_kind = Some(kind);
                    entry.instance_date = Some(date.clone());
                    entry.recurring_template_time = Some(clock.clone());
                    entry.is_completed = completed;
                    entry.is_skipped = skipped;
                    entry.start_editable = !span;
                    entry.duration_editable = !span;
                    entry.edit_reason = if span {
                        "recurring-span-readonly"
                    } else {
                        match kind {
                            RecurringKind::NextScheduled => "next-occurrence",
                            RecurringKind::Pattern => "series-time",
                            RecurringKind::Recorded => "recorded-time",
                        }
                    };
                    if visible(&entry) {
                        generated.push(entry);
                        emitted.insert(date.clone());
                    }
                }
            }
            entries.extend(generated.iter().cloned());
            if settings.show_recurring {
                include_scheduled = false;
                allow_span = false;
                if generated
                    .iter()
                    .any(|entry| entry.entry_type == CalendarEntryType::ScheduledToDueSpan)
                {
                    include_due = false;
                }
            }
        }
    }
    let mut showed_span = false;
    if let (true, true, Some(scheduled), Some(due)) = (
        allow_span,
        settings.show_scheduled_to_due_span,
        &task.scheduled,
        &task.due,
    ) {
        let span_entries = spans(scheduled, due);
        showed_span = !span_entries.is_empty();
        entries.extend(span_entries);
    }
    // An entry outside the range, or (in a list) a copy of it on today when
    // it is overdue. Reports whether it moved to today.
    let add_date = |entries: &mut Vec<CalendarEntry>, entry: CalendarEntry, suppress: bool| {
        if visible(&entry) {
            entries.push(entry);
            return false;
        }
        if !settings.show_overdue_on_today
            || suppress
            || day_of(&entry.start) >= today
            || (settings.hide_completed_from_overdue && entry.is_completed)
            || instant(&entry.start) >= context.now
        {
            return false;
        }
        let start = format!("{today}{}", &civil(&entry.start)[10..]);
        let end = entry.end.as_deref().map(|end| {
            let end_ms = instant(&start) + instant(end) - instant(&entry.start);
            if entry.all_day {
                zone.civil(end_ms, true)
            } else {
                end_at(end_ms)
            }
        });
        let overdue = CalendarEntry {
            id: format!("{}-overdue-today", entry.id),
            start,
            end: end.or(entry.end.clone()),
            is_overdue_on_today: Some(true),
            ..entry
        };
        if !visible(&overdue) {
            return false;
        }
        entries.push(overdue);
        true
    };
    if !showed_span {
        let scheduled_overdue = match (include_scheduled, &task.scheduled) {
            (true, Some(scheduled)) => add_date(&mut entries, scheduled_entry(scheduled), false),
            _ => false,
        };
        if let (true, Some(due)) = (include_due, &task.due) {
            let same_day_due = task
                .scheduled
                .as_deref()
                .is_some_and(|scheduled| !timed(due) && day_of(scheduled) == day_of(due));
            if !((include_scheduled || !generated.is_empty()) && same_day_due) {
                let suppress = !timed(due)
                    && (scheduled_overdue
                        || generated.iter().any(|entry| day_of(&entry.start) == today));
                add_date(&mut entries, due_entry(due), suppress);
            }
        }
    }
    if settings.show_time_entries {
        for (index, time_entry) in task.time_entries.iter().enumerate() {
            // Only finished sessions appear.
            let Some(end) = &time_entry.end_time else {
                continue;
            };
            let mut entry = base(
                CalendarEntryType::TimeEntry,
                &time_entry.start_time,
                format!("timeentry-{task_id}-{index}"),
                Some(end.clone()),
            );
            entry.time_entry_index = Some(index);
            if visible(&entry) {
                entries.push(entry);
            }
        }
    }
    let list = settings
        .calendar_view
        .as_deref()
        .is_some_and(|view| view.starts_with("list"));
    if settings.show_all_day_slot == Some(false) && list {
        entries.retain(|entry| !entry.all_day);
    }
    entries
}

/// The clock of the rule's `DTSTART`, as `HH:MM`.
fn dtstart_clock(recurrence: &str) -> Option<String> {
    let value = dtstart_value(recurrence)?;
    let time = value.get(8..)?.strip_prefix('T')?;
    let digits = time.get(..4)?;
    digits
        .chars()
        .all(|c| c.is_ascii_digit())
        .then(|| format!("{}:{}", &digits[..2], &digits[2..]))
}

/// The value of `DTSTART[;params]:value`, up to a semicolon or line end.
fn dtstart_value(recurrence: &str) -> Option<&str> {
    let at = recurrence.find("DTSTART")?;
    let rest = &recurrence[at + "DTSTART".len()..];
    let rest = if let Some(params) = rest.strip_prefix(';') {
        let colon = params.find(':')?;
        if params[..colon].contains(['\r', '\n']) {
            return None;
        }
        &params[colon + 1..]
    } else {
        rest.strip_prefix(':')?
    };
    let end = rest.find([';', '\r', '\n']).unwrap_or(rest.len());
    Some(&rest[..end])
}

fn strip_tzid(recurrence: &str) -> String {
    let mut out = String::with_capacity(recurrence.len());
    let mut rest = recurrence;
    while let Some(at) = rest.find(";TZID=") {
        out.push_str(&rest[..at]);
        let tail = &rest[at + ";TZID=".len()..];
        let end = tail.find([':', ';', '\r', '\n']).unwrap_or(tail.len());
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// An RRULE date or date-time (`YYYYMMDD[THHMMSS[Z]]`) read as UTC civil
/// time, as rrule.js reads it.
fn rrule_datetime(value: &str) -> Option<DateTime> {
    let digits = |range: std::ops::Range<usize>| -> Option<i16> { value.get(range)?.parse().ok() };
    let date = Date::new(
        digits(0..4)?,
        i8::try_from(digits(4..6)?).ok()?,
        i8::try_from(digits(6..8)?).ok()?,
    )
    .ok()?;
    let time = match value.get(8..9) {
        Some("T") => Time::new(
            i8::try_from(digits(9..11)?).ok()?,
            i8::try_from(digits(11..13)?).ok()?,
            i8::try_from(digits(13..15).unwrap_or(0)).ok()?,
            0,
        )
        .ok()?,
        _ => Time::midnight(),
    };
    Some(date.to_datetime(time))
}

/// `generateRecurringInstances`: the days of the rule's occurrences from
/// `from` to `to` (inclusive), the series starting at the rule's `DTSTART`,
/// else the scheduled date, else the creation date.
fn recurring_days(
    recurrence: &str,
    scheduled: Option<&str>,
    created: Option<&str>,
    from: &str,
    to: &str,
) -> Vec<String> {
    let start = dtstart_value(recurrence)
        .and_then(rrule_datetime)
        .or_else(|| {
            scheduled
                .and_then(parse_day)
                .map(Date::to_datetime_midnight)
        })
        .or_else(|| created.and_then(parse_day).map(Date::to_datetime_midnight));
    let (Some(start), Some(from), Some(to)) = (start, parse_day(from), parse_day(to)) else {
        return Vec::new();
    };
    let lines: Vec<&str> = recurrence
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let mut excluded = BTreeSet::new();
    let mut added = BTreeSet::new();
    let rule_text = if lines.len() > 1 {
        let mut rule = None;
        for line in &lines {
            let (name, value) = line.split_once(':').unwrap_or((line, ""));
            let name = name.split(';').next().unwrap_or(name);
            match name {
                "RRULE" => rule = rule.or(Some(value.to_string())),
                "EXDATE" | "RDATE" => {
                    let days = value
                        .split(',')
                        .filter_map(rrule_datetime)
                        .map(DateTime::date);
                    if name == "EXDATE" {
                        excluded.extend(days);
                    } else {
                        added.extend(days);
                    }
                }
                _ => {}
            }
        }
        match rule {
            Some(rule) => rule,
            None => return Vec::new(),
        }
    } else {
        // `recurrenceRuleText`: the rule without its `DTSTART`.
        let without_start = match dtstart_value(recurrence) {
            Some(value) => {
                let at = recurrence.find("DTSTART").unwrap_or(0);
                let value_end = recurrence[at..]
                    .find(value)
                    .map_or(at, |offset| at + offset + value.len());
                format!("{}{}", &recurrence[..at], &recurrence[value_end..])
            }
            None => recurrence.to_string(),
        };
        let without_start = without_start.trim();
        let without_start = without_start.strip_prefix(';').unwrap_or(without_start);
        without_start
            .strip_prefix("RRULE:")
            .unwrap_or(without_start)
            .to_string()
    };
    let Ok(rule) = Rule::parse(&rule_text) else {
        return Vec::new();
    };
    let until = rule.until.as_ref().map(|until| match until {
        DateValue::Date(date) => date.to_datetime(Time::midnight()),
        DateValue::Floating(datetime) | DateValue::Zoned { datetime, .. } => *datetime,
        DateValue::Utc(timestamp) => timestamp.to_zoned(jiff::tz::TimeZone::UTC).datetime(),
    });
    let window_end = to.to_datetime(Time::new(23, 59, 59, 999_000_000).unwrap_or_default());
    let expansion = expand_matching(
        &rule,
        start,
        Bounds {
            until,
            window_end: Some(window_end),
            limit: 200_000,
        },
    );
    let mut days: BTreeSet<Date> = expansion
        .occurrences
        .iter()
        .map(|occurrence| occurrence.date())
        .filter(|date| *date >= from && *date <= to && !excluded.contains(date))
        .collect();
    days.extend(
        added
            .into_iter()
            .filter(|date| *date >= from && *date <= to && *date >= start.date()),
    );
    days.into_iter()
        .map(|date| date.strftime("%Y-%m-%d").to_string())
        .collect()
}

trait MidnightExt {
    fn to_datetime_midnight(self) -> DateTime;
}

impl MidnightExt for Date {
    fn to_datetime_midnight(self) -> DateTime {
        self.to_datetime(Time::midnight())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[derive(Deserialize)]
    struct ScenarioInput {
        tasks: Vec<CalendarTask>,
        #[serde(default)]
        settings: CalendarSettings,
        range: CalendarRange,
        timezone: String,
        now: String,
        #[serde(default, rename = "materializedOccurrences")]
        materialized_occurrences: HashMap<String, Vec<String>>,
    }

    #[derive(Deserialize)]
    struct Scenario {
        name: String,
        input: ScenarioInput,
        #[serde(default, rename = "expectedEntries")]
        expected_entries: Option<Vec<Value>>,
    }

    /// Every conformance scenario of `@tasknotes/model` 0.3.1 that states
    /// its entries gives exactly those entries.
    #[test]
    fn matches_the_model_conformance_scenarios() {
        let scenarios: Vec<Scenario> =
            serde_json::from_str(include_str!("testdata/scenarios.json")).unwrap();
        let mut checked = 0;
        for scenario in scenarios {
            let Some(expected) = scenario.expected_entries else {
                continue;
            };
            let zone = DataviewTimeZone::parse_zone(&scenario.input.timezone)
                .unwrap_or_else(|| panic!("{}: zone", scenario.name));
            let tasks: Vec<CalendarTask> = scenario
                .input
                .tasks
                .into_iter()
                .map(|task| task.with_valid_dates(zone))
                .collect();
            let entries = build_calendar_entries(&CalendarInput {
                tasks: &tasks,
                range: &scenario.input.range,
                zone,
                now: &scenario.input.now,
                settings: &scenario.input.settings,
                materialized_occurrences: &scenario.input.materialized_occurrences,
            })
            .unwrap_or_else(|| panic!("{}: range", scenario.name));
            let actual: Vec<Value> = entries
                .iter()
                .map(|entry| serde_json::to_value(entry).unwrap())
                .collect();
            assert_eq!(
                actual,
                expected,
                "{}:\n{}",
                scenario.name,
                serde_json::to_string_pretty(&actual).unwrap()
            );
            checked += 1;
        }
        assert!(checked >= 30, "{checked} scenarios");
    }

    #[test]
    fn reads_dtstart_and_strips_zones() {
        assert_eq!(
            dtstart_clock("DTSTART:20260307T100000Z;FREQ=DAILY").as_deref(),
            Some("10:00")
        );
        assert_eq!(dtstart_clock("DTSTART:20260307;FREQ=DAILY"), None);
        assert_eq!(
            strip_tzid("DTSTART;TZID=America/New_York:20260307T233000\nRRULE:FREQ=DAILY"),
            "DTSTART:20260307T233000\nRRULE:FREQ=DAILY"
        );
        assert_eq!(link_path("[[Tasks/a|A]]"), "Tasks/a");
        assert_eq!(link_path("[A](Tasks/a%20b.md)"), "Tasks/a b.md");
        assert_eq!(normalize_reference("[[Tasks/A.md]]"), "tasks/a");
    }

    /// rrule.js counts `DTSTART` only when the rule matches it, and a rule
    /// with no `DTSTART` starts on the scheduled date.
    #[test]
    fn recurring_days_follow_rrule_js() {
        assert_eq!(
            recurring_days(
                "FREQ=WEEKLY;COUNT=2;BYDAY=MO",
                Some("2026-03-07"),
                None,
                "2026-03-01",
                "2026-03-31"
            ),
            ["2026-03-09", "2026-03-16"]
        );
        assert_eq!(
            recurring_days(
                "DTSTART:20260301T090000Z\nRRULE:FREQ=DAILY;COUNT=4\nEXDATE:20260302T090000Z",
                None,
                None,
                "2026-03-01",
                "2026-03-31"
            ),
            ["2026-03-01", "2026-03-03", "2026-03-04"]
        );
        assert_eq!(
            recurring_days(
                "FREQ=DAILY;UNTIL=20260303",
                Some("2026-03-01"),
                None,
                "2026-03-02",
                "2026-03-31"
            ),
            ["2026-03-02", "2026-03-03"]
        );
        assert!(recurring_days(
            "nonsense",
            Some("2026-03-01"),
            None,
            "2026-03-01",
            "2026-03-31"
        )
        .is_empty());
    }
}
