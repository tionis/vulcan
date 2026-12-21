//! Calendar view types from Bases plugins, computed from a view's rows and
//! drawn statically:
//!
//! - `TaskNotes` 5.1 `tasknotesCalendar`: a task's scheduled and due dates,
//!   their span, its time entries, a recurring task's occurrences and
//!   recorded instances (from `crate::tasknotes_calendar`, the plugin's
//!   model), timeblocks from daily notes, and property-based events, in a
//!   month, week, N-day, day, agenda-list, or year layout.
//! - `TaskNotes` 5.1 `tasknotesMiniCalendar`: one date per row on a month
//!   heat grid.
//! - Calendar Bases 0.2 `calendar`: all-day entries from a start (and
//!   inclusive end) property on a six-week month grid.
//!
//! `docs/specs/bases-plugin-views.md` §6 is the contract.

use crate::bases::BasesRow;
use crate::bases_charts::value_text;
use crate::config::TaskNotesConfig;
use crate::expression::value::DataviewTimeZone;
use crate::tasknotes_calendar::{
    build_calendar_entries, local_civil, CalendarEntry, CalendarEntryType, CalendarInput,
    CalendarRange, CalendarSettings, CalendarTask, CalendarTimeEntry, RecurringKind,
};
use jiff::civil::{Date, DateTime, Time};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fmt::Write as _;

/// The calendar plugin a view type belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalendarPlugin {
    TaskNotes,
    TaskNotesMini,
    CalendarBases,
}

impl CalendarPlugin {
    #[must_use]
    pub fn from_view_type(view_type: &str) -> Option<Self> {
        match view_type.to_ascii_lowercase().as_str() {
            "tasknotescalendar" => Some(Self::TaskNotes),
            "tasknotesminicalendar" => Some(Self::TaskNotesMini),
            "calendar" => Some(Self::CalendarBases),
            _ => None,
        }
    }
}

/// How a calendar is laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CalendarLayout {
    /// A month grid, whole weeks.
    Month,
    /// Days side by side (week, N days, one day).
    Days,
    /// An agenda: each day's items in turn.
    List,
    /// Twelve small months.
    Year,
    /// A month grid shading each day by how many items fall on it.
    Heat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CalendarItemKind {
    Scheduled,
    Due,
    /// From scheduled to due, as one bar.
    Span,
    /// Another occurrence of a recurring task, or an instance it recorded.
    Recurring,
    TimeEntry,
    /// A block of time planned in a daily note.
    Timeblock,
    /// From the view's own date properties.
    Property,
    /// A row placed by its date (Calendar Bases, the mini calendar).
    Note,
}

/// Which occurrence of a recurring task an item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CalendarRecurrence {
    /// The task's own scheduled date.
    NextScheduled,
    /// Another date the rule gives.
    Pattern,
    /// A completed or skipped instance off the rule.
    Recorded,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CalendarDetail {
    pub name: String,
    pub value: String,
}

/// One thing on the calendar.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[allow(clippy::struct_excessive_bools)] // independent flags the plugins draw
pub struct CalendarItem {
    pub path: String,
    pub title: String,
    pub kind: CalendarItemKind,
    /// `YYYY-MM-DD`, or `YYYY-MM-DDTHH:MM` when timed (local time).
    pub start: String,
    /// All day: the last day, inclusive, when it spans several. Timed: the
    /// end time, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    pub all_day: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Done; for an occurrence of a recurring task, that instance.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub completed: bool,
    /// An occurrence of a recurring task that was skipped.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skipped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recurring: Option<CalendarRecurrence>,
    /// A copy on today of a date that has passed (agenda lists).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub overdue: bool,
    /// Calendar Bases: the card's other properties, as shown; a timeblock's
    /// description.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<CalendarDetail>,
}

impl CalendarItem {
    fn start_date(&self) -> Option<Date> {
        self.start.get(..10)?.parse().ok()
    }

    /// The last day the item covers.
    fn end_date(&self) -> Option<Date> {
        let start = self.start_date()?;
        match &self.end {
            Some(end) if self.all_day => end.get(..10)?.parse().ok().filter(|end| *end >= start),
            _ => Some(start),
        }
    }

    fn time(&self) -> Option<&str> {
        (!self.all_day).then(|| self.start.get(11..16)).flatten()
    }

    fn covers(&self, day: Date) -> bool {
        match (self.start_date(), self.end_date()) {
            (Some(start), Some(end)) => start <= day && day <= end,
            _ => false,
        }
    }
}

/// A calendar view's items and the stretch of days the plugin opens on.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BasesCalendar {
    pub layout: CalendarLayout,
    /// The day the plugin opens on (`initialDate`, the first row's date, or
    /// today).
    pub focus: String,
    /// The first and last days shown, inclusive.
    pub first_day: String,
    pub last_day: String,
    /// 0 is Sunday.
    pub week_start: u8,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub week_numbers: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hide_weekends: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub twelve_hour: bool,
    /// Heat grid: the count that shades a day fully.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heat_max: Option<u32>,
    /// Every item, in calendar order, inside the shown days or not.
    pub items: Vec<CalendarItem>,
}

/// A daily note: its path and frontmatter.
pub struct DailyNote {
    pub path: String,
    pub frontmatter: Value,
}

/// What a calendar needs from its view.
pub struct CalendarViewContext<'a> {
    pub plugin: CalendarPlugin,
    pub config: &'a Map<String, Value>,
    /// The view's `order` columns.
    pub columns: &'a [String],
    pub display_name: &'a dyn Fn(&str) -> String,
    pub tasknotes: &'a TaskNotesConfig,
    pub time_zone: DataviewTimeZone,
    pub today: Date,
    /// Now, in milliseconds since the epoch.
    pub now_ms: i64,
    /// The daily note for a day, when it exists and may be read.
    pub daily_note: &'a dyn Fn(Date) -> Option<DailyNote>,
    /// Recurring task path → the dates of occurrence notes made from it
    /// (`recurrence_parent` and `occurrence_date`), from the whole vault.
    pub materialized_occurrences: &'a HashMap<String, Vec<String>>,
}

/// The property ids a calendar view reads from each row, besides the
/// frontmatter every row carries (`TaskNotes`' fields).
#[must_use]
pub fn calendar_value_keys(
    plugin: CalendarPlugin,
    config: &Map<String, Value>,
    columns: &[String],
) -> Vec<String> {
    let mut keys = Vec::new();
    match plugin {
        CalendarPlugin::CalendarBases => {
            keys.extend(property(config, "startDate"));
            keys.extend(property(config, "endDate"));
            keys.extend(columns.iter().cloned());
        }
        CalendarPlugin::TaskNotesMini => {
            keys.push(property(config, "dateProperty").unwrap_or_else(|| "file.ctime".into()));
            keys.extend(property(config, "titleProperty"));
        }
        CalendarPlugin::TaskNotes => {
            for key in ["startDateProperty", "endDateProperty", "titleProperty"] {
                keys.extend(tasknotes_property(config, key));
            }
            keys.extend(tasknotes_property(config, "initialDateProperty"));
        }
    }
    let mut seen = std::collections::HashSet::new();
    keys.retain(|key| seen.insert(key.clone()));
    keys
}

/// A view key naming a property, as a property id.
fn property(config: &Map<String, Value>, key: &str) -> Option<String> {
    config
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

/// A `TaskNotes` view key: on the view, else under a legacy `config` or
/// `options` mapping.
fn tasknotes_option<'a>(config: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    config.get(key).or_else(|| {
        ["config", "options"]
            .iter()
            .find_map(|nested| config.get(*nested)?.get(key))
    })
}

fn tasknotes_property(config: &Map<String, Value>, key: &str) -> Option<String> {
    tasknotes_option(config, key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn tasknotes_bool(config: &Map<String, Value>, key: &str, default: bool) -> bool {
    match tasknotes_option(config, key) {
        Some(Value::Bool(value)) => *value,
        Some(Value::String(value)) => match value.as_str() {
            "true" => true,
            "false" => false,
            _ => default,
        },
        _ => default,
    }
}

fn tasknotes_number(config: &Map<String, Value>, key: &str) -> Option<f64> {
    match tasknotes_option(config, key)? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn row_value(row: &BasesRow, key: &str) -> Value {
    if let Some(value) = row.cells.get(key) {
        return value.clone();
    }
    match key {
        "file.name" | "file.basename" => Value::String(row.file_name.clone()),
        "file.path" => Value::String(row.document_path.clone()),
        _ => row
            .properties
            .get(key.strip_prefix("note.").unwrap_or(key))
            .cloned()
            .unwrap_or(Value::Null),
    }
}

// ── Dates ────────────────────────────────────────────────────────────────────

/// A day, with a time of day when the value has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Moment {
    date: Date,
    time: Option<Time>,
}

impl Moment {
    fn text(self) -> String {
        match self.time {
            None => self.date.strftime("%Y-%m-%d").to_string(),
            Some(time) => format!(
                "{}T{}",
                self.date.strftime("%Y-%m-%d"),
                time.strftime("%H:%M")
            ),
        }
    }

    fn from_datetime(datetime: DateTime) -> Self {
        Self {
            date: datetime.date(),
            time: Some(datetime.time()),
        }
    }
}

fn local_datetime(timestamp_ms: i64, time_zone: DataviewTimeZone) -> Option<DateTime> {
    let local = time_zone.localize_utc_ms(timestamp_ms);
    let timestamp = jiff::Timestamp::from_millisecond(local).ok()?;
    Some(timestamp.to_zoned(jiff::tz::TimeZone::UTC).datetime())
}

/// A date or date-time value: `YYYY-MM-DD` (all day), a local
/// `YYYY-MM-DD[T ]HH:MM[:SS]`, an instant with `Z` or an offset (shown in
/// the vault's zone), or a file time in milliseconds.
fn moment(value: &Value, key: &str, time_zone: DataviewTimeZone) -> Option<Moment> {
    match value {
        Value::String(text) => {
            let text = text.trim();
            let date: Date = text.get(..10)?.parse().ok()?;
            let rest = &text[10..];
            if rest.is_empty() {
                return Some(Moment { date, time: None });
            }
            let time = rest.strip_prefix(['T', ' '])?;
            let normalised = format!("{}T{time}", &text[..10]);
            let zoned =
                time.ends_with('Z') || time.get(5..).is_some_and(|tail| tail.contains(['+', '-']));
            if zoned {
                let timestamp: jiff::Timestamp = normalised.parse().ok()?;
                return local_datetime(timestamp.as_millisecond(), time_zone)
                    .map(Moment::from_datetime);
            }
            let datetime: DateTime = normalised.parse().ok()?;
            Some(Moment::from_datetime(datetime))
        }
        Value::Number(number) if key.starts_with("file.") =>
        {
            #[allow(clippy::cast_possible_truncation)]
            local_datetime(number.as_f64()? as i64, time_zone).map(Moment::from_datetime)
        }
        _ => None,
    }
}

/// The mini calendar's day for a value: a date or date-time as above,
/// `YYYY/MM/DD`, `YYYY.MM.DD`, or the first `YYYY-MM-DD` inside text.
fn mini_day(value: &Value, key: &str, time_zone: DataviewTimeZone) -> Option<Date> {
    if let Some(moment) = moment(value, key, time_zone) {
        return Some(moment.date);
    }
    let Value::String(text) = value else {
        return None;
    };
    let text = text.trim();
    if let Some(head) = text.get(..10) {
        let dashed = head.replace(['/', '.'], "-");
        if let Ok(date) = dashed.parse::<Date>() {
            return Some(date);
        }
    }
    let bytes = text.as_bytes();
    (0..bytes.len().saturating_sub(9)).find_map(|start| {
        let candidate = text.get(start..start + 10)?;
        let shape = candidate.bytes().enumerate().all(|(index, byte)| {
            if index == 4 || index == 7 {
                byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        });
        shape.then(|| candidate.parse().ok()).flatten()
    })
}

fn add_days(date: Date, days: i64) -> Date {
    date.checked_add(jiff::Span::new().days(days))
        .unwrap_or(date)
}

/// The first day of the week holding `date`.
fn week_start_of(date: Date, week_start: u8) -> Date {
    let weekday = i64::from(date.weekday().to_sunday_zero_offset());
    let offset = (weekday - i64::from(week_start)).rem_euclid(7);
    add_days(date, -offset)
}

fn first_of_month(date: Date) -> Date {
    date.first_of_month()
}

// ── Building ─────────────────────────────────────────────────────────────────

/// The calendar a view draws; `None` (with a warning) when it lacks what it
/// needs.
pub fn build_calendar(
    context: &CalendarViewContext<'_>,
    rows: &[BasesRow],
    warn: &mut dyn FnMut(&str, String),
) -> Option<BasesCalendar> {
    match context.plugin {
        CalendarPlugin::CalendarBases => calendar_bases(context, rows, warn),
        CalendarPlugin::TaskNotesMini => Some(mini_calendar(context, rows)),
        CalendarPlugin::TaskNotes => Some(tasknotes_calendar(context, rows)),
    }
}

/// Plugin order within the calendar: by start, longer first, all-day
/// first, then by title.
fn sort_items(items: &mut [CalendarItem]) {
    items.sort_by(|left, right| {
        let span = |item: &CalendarItem| {
            item.end_date()
                .zip(item.start_date())
                .map_or(0, |(end, start)| (end - start).get_days())
        };
        left.start
            .get(..10)
            .cmp(&right.start.get(..10))
            .then_with(|| right.all_day.cmp(&left.all_day))
            .then_with(|| span(right).cmp(&span(left)))
            .then_with(|| left.start.cmp(&right.start))
            .then_with(|| left.title.cmp(&right.title))
    });
}

fn calendar_bases(
    context: &CalendarViewContext<'_>,
    rows: &[BasesRow],
    warn: &mut dyn FnMut(&str, String),
) -> Option<BasesCalendar> {
    let config = context.config;
    let Some(start_key) = property(config, "startDate") else {
        warn(
            "startDate",
            "calendar view has no `startDate` property; it shows no calendar".to_string(),
        );
        return None;
    };
    let end_key = property(config, "endDate");
    let week_start = match config.get("weekStartDay").and_then(Value::as_str) {
        Some("sunday") => 0,
        Some("tuesday") => 2,
        Some("wednesday") => 3,
        Some("thursday") => 4,
        Some("friday") => 5,
        Some("saturday") => 6,
        _ => 1,
    };
    let mut items = Vec::new();
    for row in rows {
        let Some(start) = moment(&row_value(row, &start_key), &start_key, context.time_zone) else {
            continue;
        };
        let end = end_key
            .as_deref()
            .and_then(|key| moment(&row_value(row, key), key, context.time_zone))
            .map(|end| end.date)
            .filter(|end| *end > start.date);
        // The card shows the view's properties that have a value: the first
        // as its title, the rest below; else the file's name.
        let mut shown = context.columns.iter().filter_map(|column| {
            let value = row_value(row, column);
            let text = value_text(&value);
            (!value.is_null() && !text.is_empty()).then(|| ((context.display_name)(column), text))
        });
        let title = shown
            .next()
            .map_or_else(|| row.file_name.clone(), |(_, text)| text);
        let details = shown
            .map(|(name, value)| CalendarDetail { name, value })
            .collect();
        items.push(CalendarItem {
            path: row.document_path.clone(),
            title,
            kind: CalendarItemKind::Note,
            start: start.date.strftime("%Y-%m-%d").to_string(),
            end: end.map(|end| end.strftime("%Y-%m-%d").to_string()),
            all_day: true,
            color: None,
            completed: false,
            skipped: false,
            recurring: None,
            overdue: false,
            details,
        });
    }
    sort_items(&mut items);
    // Six weeks from the week holding the first of this month.
    let first = week_start_of(first_of_month(context.today), week_start);
    Some(BasesCalendar {
        layout: CalendarLayout::Month,
        focus: context.today.strftime("%Y-%m-%d").to_string(),
        first_day: first.strftime("%Y-%m-%d").to_string(),
        last_day: add_days(first, 41).strftime("%Y-%m-%d").to_string(),
        week_start,
        week_numbers: false,
        hide_weekends: false,
        twelve_hour: false,
        heat_max: None,
        items,
    })
}

fn mini_calendar(context: &CalendarViewContext<'_>, rows: &[BasesRow]) -> BasesCalendar {
    let config = context.config;
    let date_key =
        tasknotes_property(config, "dateProperty").unwrap_or_else(|| "file.ctime".into());
    let title_key = tasknotes_property(config, "titleProperty");
    let mut items = Vec::new();
    for row in rows {
        let Some(day) = mini_day(&row_value(row, &date_key), &date_key, context.time_zone) else {
            continue;
        };
        // A task's title, else the title property, else the file's name.
        let task_title = format!("note.{}", context.tasknotes.field_mapping.title);
        let title = [Some(task_title.as_str()), title_key.as_deref()]
            .into_iter()
            .flatten()
            .map(|key| value_text(&row_value(row, key)))
            .find(|title| !title.is_empty())
            .unwrap_or_else(|| row.file_name.clone());
        items.push(CalendarItem {
            path: row.document_path.clone(),
            title,
            kind: CalendarItemKind::Note,
            start: day.strftime("%Y-%m-%d").to_string(),
            end: None,
            all_day: true,
            color: None,
            completed: false,
            skipped: false,
            recurring: None,
            overdue: false,
            details: Vec::new(),
        });
    }
    sort_items(&mut items);
    // The plugin's week start (Monday by default), six weeks.
    let week_start = 1;
    let first = week_start_of(first_of_month(context.today), week_start);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let heat_max =
        tasknotes_number(config, "heatMapMaxCount").map_or(6, |max| max.clamp(1.0, 20.0) as u32);
    BasesCalendar {
        layout: CalendarLayout::Heat,
        focus: context.today.strftime("%Y-%m-%d").to_string(),
        first_day: first.strftime("%Y-%m-%d").to_string(),
        last_day: add_days(first, 41).strftime("%Y-%m-%d").to_string(),
        week_start,
        week_numbers: true,
        hide_weekends: false,
        twelve_hour: false,
        heat_max: Some(heat_max),
        items,
    }
}

/// The `TaskNotes` calendar's layout and the days it shows, from the view.
fn tasknotes_layout(
    context: &CalendarViewContext<'_>,
    rows: &[BasesRow],
) -> (CalendarLayout, Date, Date, Date, u8) {
    let config = context.config;
    let zone = context.time_zone;
    // Where the calendar opens.
    let focus = tasknotes_property(config, "initialDate")
        .and_then(|text| moment(&Value::String(text), "", zone))
        .map(|moment| moment.date)
        .or_else(|| {
            let key = tasknotes_property(config, "initialDateProperty")?;
            let mut dates = rows
                .iter()
                .filter_map(|row| moment(&row_value(row, &key), &key, zone))
                .map(|moment| moment.date);
            match tasknotes_property(config, "initialDateStrategy").as_deref() {
                Some("earliest") => dates.min(),
                Some("latest") => dates.max(),
                _ => dates.next(),
            }
        })
        .unwrap_or(context.today);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let week_start =
        tasknotes_number(config, "firstDay").map_or(1, |day| day.clamp(0.0, 6.0) as u8);
    #[allow(clippy::cast_possible_truncation)]
    let count = |key: &str, default: f64, max: f64| -> i64 {
        tasknotes_number(config, key)
            .unwrap_or(default)
            .clamp(1.0, max) as i64
    };
    let view = tasknotes_property(config, "calendarView");
    let (layout, first, last) = match view.as_deref() {
        Some("timeGridWeek") => {
            let first = week_start_of(focus, week_start);
            (CalendarLayout::Days, first, add_days(first, 6))
        }
        Some("timeGridCustom") => {
            let days = count("customDayCount", 3.0, 14.0);
            (CalendarLayout::Days, focus, add_days(focus, days - 1))
        }
        Some("timeGridDay") => (CalendarLayout::Days, focus, focus),
        Some("listWeek") => {
            let days = count("listDayCount", 7.0, 365.0);
            (CalendarLayout::List, focus, add_days(focus, days - 1))
        }
        Some("multiMonthYear") => {
            let first = focus.first_of_year();
            (CalendarLayout::Year, first, focus.last_of_year())
        }
        _ => {
            let first = week_start_of(first_of_month(focus), week_start);
            let last_of_month = focus.last_of_month();
            let last = add_days(week_start_of(last_of_month, week_start), 6);
            (CalendarLayout::Month, first, last)
        }
    };
    (layout, focus, first, last, week_start)
}

/// A row as the `TaskNotes` calendar model reads a task.
fn calendar_task(context: &CalendarViewContext<'_>, row: &BasesRow) -> CalendarTask {
    let mapping = &context.tasknotes.field_mapping;
    let value = |field: &str| row_value(row, &format!("note.{field}"));
    let text = |field: &str| match value(field) {
        Value::Null => None,
        Value::String(text) => Some(text.trim().to_string()).filter(|text| !text.is_empty()),
        other => Some(value_text(&other)).filter(|text| !text.is_empty()),
    };
    let texts = |field: &str| match value(field) {
        Value::Array(values) => values
            .iter()
            .filter_map(|value| match value {
                Value::String(text) => Some(text.trim().to_string()),
                Value::Null => None,
                other => Some(value_text(other)),
            })
            .collect(),
        Value::String(text) if !text.trim().is_empty() => vec![text.trim().to_string()],
        _ => Vec::new(),
    };
    let time_entries = match value(&mapping.time_entries) {
        Value::Array(entries) => entries
            .iter()
            .filter_map(|entry| {
                let read = |key: &str| entry.get(key).and_then(Value::as_str).map(str::to_string);
                Some(CalendarTimeEntry {
                    start_time: read("startTime")?,
                    end_time: read("endTime"),
                })
            })
            .collect(),
        _ => Vec::new(),
    };
    CalendarTask {
        id: None,
        path: row.document_path.clone(),
        title: text(&mapping.title).unwrap_or_else(|| row.file_name.clone()),
        status: text(&mapping.status),
        scheduled: text(&mapping.scheduled),
        due: text(&mapping.due),
        time_estimate: match value(&mapping.time_estimate) {
            Value::Number(number) => number.as_f64(),
            _ => None,
        },
        recurrence: text(&mapping.recurrence),
        recurrence_anchor: text(&mapping.recurrence_anchor),
        recurrence_original_date: text(&mapping.recurrence_original_date),
        recurrence_parent: text(&mapping.recurrence_parent),
        occurrence_date: text(&mapping.occurrence_date),
        complete_instances: texts(&mapping.complete_instances),
        skipped_instances: texts(&mapping.skipped_instances),
        time_entries,
        date_created: text(&mapping.date_created),
        google_exception_original_scheduled: text("googleCalendarExceptionOriginalScheduled"),
        google_moved_original_dates: texts("googleCalendarMovedOriginalDates"),
    }
    .with_valid_dates(context.time_zone)
}

/// A model entry as a calendar item: local dates, an inclusive last day
/// when all day.
fn entry_item(
    entry: &CalendarEntry,
    path: &str,
    color: Option<&String>,
    zone: DataviewTimeZone,
) -> CalendarItem {
    let start = local_civil(&entry.start, zone);
    let end = entry.end.as_deref().and_then(|end| {
        if entry.all_day {
            let last = end
                .get(..10)?
                .parse::<Date>()
                .ok()
                .map(|end| add_days(end, -1))?;
            (last.strftime("%Y-%m-%d").to_string() > start)
                .then(|| last.strftime("%Y-%m-%d").to_string())
        } else {
            Some(local_civil(end, zone))
        }
    });
    let (kind, recurring) = match entry.entry_type {
        CalendarEntryType::Scheduled => (CalendarItemKind::Scheduled, entry.recurring_kind),
        CalendarEntryType::Due => (CalendarItemKind::Due, None),
        CalendarEntryType::ScheduledToDueSpan => (CalendarItemKind::Span, entry.recurring_kind),
        CalendarEntryType::Recurring => (CalendarItemKind::Recurring, entry.recurring_kind),
        CalendarEntryType::TimeEntry => (CalendarItemKind::TimeEntry, None),
    };
    CalendarItem {
        path: path.to_string(),
        title: entry.title.clone(),
        kind,
        start,
        end,
        all_day: entry.all_day,
        color: (kind != CalendarItemKind::TimeEntry)
            .then(|| color.cloned())
            .flatten(),
        completed: entry.is_completed,
        skipped: entry.is_skipped,
        recurring: recurring.map(|kind| match kind {
            RecurringKind::NextScheduled => CalendarRecurrence::NextScheduled,
            RecurringKind::Pattern => CalendarRecurrence::Pattern,
            RecurringKind::Recorded => CalendarRecurrence::Recorded,
        }),
        overdue: entry.is_overdue_on_today == Some(true),
        details: Vec::new(),
    }
}

/// The timeblocks `TaskNotes` keeps in daily notes' `timeblocks`
/// frontmatter, on the days shown.
fn timeblock_items(
    context: &CalendarViewContext<'_>,
    first: Date,
    last: Date,
) -> Vec<CalendarItem> {
    let mut items = Vec::new();
    let mut day = first;
    while day <= last {
        if let Some(note) = (context.daily_note)(day) {
            let date = day.strftime("%Y-%m-%d").to_string();
            let blocks = note.frontmatter.get("timeblocks").and_then(Value::as_array);
            for block in blocks.into_iter().flatten() {
                let read = |key: &str| block.get(key).and_then(Value::as_str);
                // A timeblock needs an id and both times.
                let (Some(_), Some(start), Some(end)) =
                    (read("id"), read("startTime"), read("endTime"))
                else {
                    continue;
                };
                let start_minutes = clock_minutes(start);
                let end =
                    if end == "24:00" || (end == "00:00" && start_minutes.is_some_and(|m| m > 0)) {
                        format!("{}T00:00", add_days(day, 1).strftime("%Y-%m-%d"))
                    } else {
                        format!("{date}T{end}")
                    };
                items.push(CalendarItem {
                    path: note.path.clone(),
                    title: read("title").unwrap_or_default().to_string(),
                    kind: CalendarItemKind::Timeblock,
                    start: format!("{date}T{start}"),
                    end: Some(end),
                    all_day: false,
                    color: Some(
                        read("color")
                            .filter(|color| !color.trim().is_empty())
                            .unwrap_or("#6366f1")
                            .to_string(),
                    ),
                    completed: false,
                    skipped: false,
                    recurring: None,
                    overdue: false,
                    details: read("description")
                        .filter(|text| !text.trim().is_empty())
                        .map(|text| CalendarDetail {
                            name: "description".to_string(),
                            value: text.to_string(),
                        })
                        .into_iter()
                        .collect(),
                });
            }
        }
        day = add_days(day, 1);
    }
    items
}

fn clock_minutes(text: &str) -> Option<u32> {
    let (hour, minute) = text.split_once(':')?;
    Some(hour.parse::<u32>().ok()? * 60 + minute.parse::<u32>().ok()?)
}

#[allow(clippy::too_many_lines)] // the view's options, then each kind of item
fn tasknotes_calendar(context: &CalendarViewContext<'_>, rows: &[BasesRow]) -> BasesCalendar {
    let config = context.config;
    let tasknotes = context.tasknotes;
    let zone = context.time_zone;
    let (layout, focus, first, last, week_start) = tasknotes_layout(context, rows);
    let show_property_events = tasknotes_bool(config, "showPropertyBasedEvents", true);
    let start_property = tasknotes_property(config, "startDateProperty");
    let end_property = tasknotes_property(config, "endDateProperty");
    let title_property = tasknotes_property(config, "titleProperty");

    let settings = CalendarSettings {
        show_scheduled: tasknotes_bool(config, "showScheduled", true),
        show_due: tasknotes_bool(config, "showDue", true),
        show_scheduled_to_due_span: tasknotes_bool(config, "showScheduledToDueSpan", false),
        show_recurring: tasknotes_bool(config, "showRecurring", true),
        show_completed_recurring_instances: tasknotes_bool(
            config,
            "showCompletedRecurringInstances",
            true,
        ),
        show_skipped_recurring_instances: tasknotes_bool(
            config,
            "showSkippedRecurringInstances",
            true,
        ),
        show_time_entries: tasknotes_bool(config, "showTimeEntries", false),
        show_overdue_on_today: tasknotes_bool(config, "showOverdueOnToday", false),
        show_all_day_slot: Some(tasknotes_bool(config, "showAllDaySlot", true)),
        calendar_view: tasknotes_property(config, "calendarView"),
        hide_completed_from_overdue: true,
        completed_statuses: tasknotes
            .statuses
            .iter()
            .filter(|status| status.is_completed)
            .map(|status| status.value.clone())
            .collect(),
        ..CalendarSettings::default()
    };
    let tasks: Vec<CalendarTask> = rows.iter().map(|row| calendar_task(context, row)).collect();
    let colors: HashMap<&str, Option<String>> = rows
        .iter()
        .map(|row| {
            let priority = Some(value_text(&row_value(
                row,
                &format!("note.{}", tasknotes.field_mapping.priority),
            )))
            .filter(|priority| !priority.is_empty())
            .unwrap_or_else(|| tasknotes.default_priority.clone());
            let color = tasknotes
                .priorities
                .iter()
                .find(|candidate| candidate.value == priority)
                .map(|candidate| candidate.color.clone());
            (row.document_path.as_str(), color)
        })
        .collect();
    let now = jiff::Timestamp::from_millisecond(context.now_ms)
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
        .to_string();
    let day_text = |date: Date| date.strftime("%Y-%m-%d").to_string();
    let to_items = |entries: Vec<CalendarEntry>| -> Vec<CalendarItem> {
        entries
            .iter()
            .map(|entry| {
                let color = colors.get(entry.task_id.as_str()).and_then(Option::as_ref);
                entry_item(entry, &entry.task_id, color, zone)
            })
            .collect()
    };
    let build = |settings: &CalendarSettings, start: String, end: String| {
        build_calendar_entries(&CalendarInput {
            tasks: &tasks,
            range: &CalendarRange { start, end },
            zone,
            now: &now,
            settings,
            materialized_occurrences: context.materialized_occurrences,
        })
        .unwrap_or_default()
    };
    // The shown days, as the plugin fills them.
    let mut items = to_items(build(
        &settings,
        day_text(first),
        day_text(add_days(last, 1)),
    ));
    // A static page cannot move to other days, so each task's own dates
    // outside them are listed after.
    let elsewhere = CalendarSettings {
        show_recurring: false,
        show_completed_recurring_instances: false,
        show_skipped_recurring_instances: false,
        show_time_entries: false,
        show_overdue_on_today: false,
        ..settings.clone()
    };
    items.extend(
        to_items(build(&elsewhere, "1900-01-01".into(), "2200-01-01".into()))
            .into_iter()
            .filter(|item| {
                item.end_date().is_some_and(|end| end < first)
                    || item.start_date().is_some_and(|start| start > last)
            }),
    );
    if tasknotes_bool(config, "showTimeblocks", true) {
        items.extend(timeblock_items(context, first, last));
    }
    if let (true, Some(key)) = (show_property_events, start_property.as_deref()) {
        for row in rows {
            let Some(start) = moment(&row_value(row, key), key, zone) else {
                continue;
            };
            // The plugin passes the end on as an exclusive end.
            let end = end_property
                .as_deref()
                .and_then(|key| moment(&row_value(row, key), key, zone))
                .filter(|end| *end > start);
            let all_day = start.time.is_none() && end.is_none_or(|end| end.time.is_none());
            let end = end.map(|end| {
                if all_day {
                    add_days(end.date, -1).strftime("%Y-%m-%d").to_string()
                } else {
                    end.text()
                }
            });
            let title = title_property
                .as_deref()
                .map(|key| value_text(&row_value(row, key)))
                .filter(|title| !title.is_empty())
                .unwrap_or_else(|| row.file_name.clone());
            items.push(CalendarItem {
                path: row.document_path.clone(),
                title,
                kind: CalendarItemKind::Property,
                start: if all_day {
                    start.date.strftime("%Y-%m-%d").to_string()
                } else {
                    start.text()
                },
                end: end.filter(|end| end.as_str() > start.text().as_str()),
                all_day,
                color: None,
                completed: false,
                skipped: false,
                recurring: None,
                overdue: false,
                details: Vec::new(),
            });
        }
    }
    sort_items(&mut items);
    if layout == CalendarLayout::List && !tasknotes_bool(config, "showAllDaySlot", true) {
        items.retain(|item| !item.all_day);
    }
    BasesCalendar {
        layout,
        focus: day_text(focus),
        first_day: day_text(first),
        last_day: day_text(last),
        week_start,
        week_numbers: tasknotes_bool(config, "weekNumbers", false),
        hide_weekends: !tasknotes_bool(config, "showWeekends", true),
        twelve_hour: tasknotes_property(config, "timeFormat").as_deref() == Some("12")
            || tasknotes_number(config, "timeFormat") == Some(12.0),
        heat_max: None,
        items,
    }
}

// ── Drawing ──────────────────────────────────────────────────────────────────

const WEEKDAY_NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

impl BasesCalendar {
    fn first(&self) -> Option<Date> {
        self.first_day.parse().ok()
    }

    fn last(&self) -> Option<Date> {
        self.last_day.parse().ok()
    }

    fn days(&self) -> Vec<Date> {
        let (Some(first), Some(last)) = (self.first(), self.last()) else {
            return Vec::new();
        };
        let mut days = Vec::new();
        let mut day = first;
        while day <= last && days.len() < 400 {
            if !(self.hide_weekends && is_weekend(day)) {
                days.push(day);
            }
            day = add_days(day, 1);
        }
        days
    }

    fn items_on(&self, day: Date) -> impl Iterator<Item = &CalendarItem> {
        self.items.iter().filter(move |item| item.covers(day))
    }

    /// Items that fall wholly outside the shown days.
    fn outside(&self) -> Vec<&CalendarItem> {
        let (Some(first), Some(last)) = (self.first(), self.last()) else {
            return Vec::new();
        };
        self.items
            .iter()
            .filter(|item| {
                item.end_date().is_some_and(|end| end < first)
                    || item.start_date().is_some_and(|start| start > last)
            })
            .collect()
    }

    fn weekday_order(&self) -> Vec<u8> {
        (0..7)
            .map(|offset| (self.week_start + offset) % 7)
            .filter(|day| !(self.hide_weekends && (*day == 0 || *day == 6)))
            .collect()
    }

    fn clock(&self, time: &str) -> String {
        if !self.twelve_hour {
            return time.to_string();
        }
        let (hour, minute) = time.split_once(':').unwrap_or((time, "00"));
        let hour: u32 = hour.parse().unwrap_or(0);
        let suffix = if hour < 12 { "am" } else { "pm" };
        let hour = match hour % 12 {
            0 => 12,
            other => other,
        };
        format!("{hour}:{minute}{suffix}")
    }
}

fn is_weekend(day: Date) -> bool {
    matches!(
        day.weekday(),
        jiff::civil::Weekday::Saturday | jiff::civil::Weekday::Sunday
    )
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

const CALENDAR_CSS: &str = ".bases-calendar table{border-collapse:collapse;width:100%;table-layout:fixed}.bases-calendar th,.bases-calendar td{border:1px solid var(--background-modifier-border,var(--border-strong,#ddd));vertical-align:top;padding:2px 4px;font-size:.85em}.bases-calendar td.out{opacity:.45}.bases-calendar .day{color:var(--text-muted,var(--muted,#666))}.bases-calendar ul{list-style:none;margin:0;padding:0}.bases-calendar li{margin:1px 0;padding:0 3px;border-left:3px solid var(--event-color,var(--interactive-accent,#7b6cd9));overflow:hidden;text-overflow:ellipsis;white-space:nowrap}.bases-calendar li.due{border-left-style:dotted}.bases-calendar li.done{text-decoration:line-through;opacity:.7}.bases-calendar li.pattern{border-left-style:dashed;opacity:.7}.bases-calendar li.pattern.done{opacity:.4}.bases-calendar li.skipped{opacity:.5;font-style:italic}.bases-calendar li.timeblock{background:color-mix(in srgb,var(--event-color,#6366f1) 20%,transparent)}.bases-calendar li.overdue{color:var(--text-error,#c0392b)}.bases-calendar .wk{width:2.5em;color:var(--text-muted,var(--muted,#666))}.bases-calendar .heat{display:inline-block;width:.7em;height:.7em;border-radius:50%;background:var(--interactive-accent,#7b6cd9);margin-left:4px}.bases-calendar .year{display:grid;grid-template-columns:repeat(auto-fill,minmax(14em,1fr));gap:1em}.bases-calendar .detail{display:block;color:var(--text-muted,var(--muted,#666));font-size:.9em}";

/// A calendar as static HTML: the layout the plugin opens on, linked to
/// its notes where `href` knows them, and the items outside it after.
#[must_use]
pub fn render_calendar_html(
    calendar: &BasesCalendar,
    href: &dyn Fn(&str) -> Option<String>,
) -> String {
    let mut out = format!(
        "<div class=\"bases-calendar bases-calendar-{}\"><style>{CALENDAR_CSS}</style>",
        format!("{:?}", calendar.layout).to_ascii_lowercase()
    );
    match calendar.layout {
        CalendarLayout::Month | CalendarLayout::Heat => {
            month_html(&mut out, calendar, calendar.first(), calendar.last(), href);
        }
        CalendarLayout::Days => days_html(&mut out, calendar, href),
        CalendarLayout::List => list_html(&mut out, calendar, &calendar.days(), href),
        CalendarLayout::Year => {
            out.push_str("<div class=\"year\">");
            if let Some(first) = calendar.first() {
                for month in 0..12 {
                    let start = first
                        .checked_add(jiff::Span::new().months(month))
                        .unwrap_or(first);
                    let _ = write!(out, "<section><h5>{}</h5>", start.strftime("%B %Y"));
                    let grid_first = week_start_of(start, calendar.week_start);
                    let grid_last =
                        add_days(week_start_of(start.last_of_month(), calendar.week_start), 6);
                    let mut small = calendar.clone();
                    small.layout = CalendarLayout::Heat;
                    small.heat_max = Some(3);
                    small.first_day = start.strftime("%Y-%m-%d").to_string();
                    small.last_day = start.last_of_month().strftime("%Y-%m-%d").to_string();
                    month_html(&mut out, &small, Some(grid_first), Some(grid_last), href);
                    out.push_str("</section>");
                }
            }
            out.push_str("</div>");
        }
    }
    let outside = calendar.outside();
    if !outside.is_empty() {
        let _ = write!(
            out,
            "<details class=\"bases-calendar-more\"><summary>{} more outside {} – {}</summary><ul>",
            outside.len(),
            calendar.first_day,
            calendar.last_day
        );
        for item in outside {
            let _ = write!(
                out,
                "<li>{} {}</li>",
                escape(&item.start.replace('T', " ")),
                item_link(item, href)
            );
        }
        out.push_str("</ul></details>");
    }
    out.push_str("</div>");
    out
}

fn item_link(item: &CalendarItem, href: &dyn Fn(&str) -> Option<String>) -> String {
    let title = escape(&item.title);
    match href(&item.path) {
        Some(url) => format!("<a href=\"{}\">{title}</a>", escape(&url)),
        None => title,
    }
}

fn item_html(
    out: &mut String,
    calendar: &BasesCalendar,
    item: &CalendarItem,
    href: &dyn Fn(&str) -> Option<String>,
) {
    let kind = format!("{:?}", item.kind).to_ascii_lowercase();
    let mut classes = vec![kind.as_str()];
    if item.completed {
        classes.push("done");
    }
    if item.skipped {
        classes.push("skipped");
    }
    if item.recurring == Some(CalendarRecurrence::Pattern) {
        classes.push("pattern");
    }
    if item.overdue {
        classes.push("overdue");
    }
    let style = item
        .color
        .as_deref()
        .filter(|color| {
            color.chars().all(|c| {
                c.is_ascii_alphanumeric()
                    || matches!(c, '#' | '(' | ')' | ',' | '.' | ' ' | '%' | '-')
            })
        })
        .map_or_default(|color| format!(" style=\"--event-color:{color}\""));
    let time = item
        .time()
        .map_or_default(|time| format!("{} ", calendar.clock(time)));
    let mut tooltip = format!("{} ({kind})", item.title);
    if let Some(end) = &item.end {
        let _ = write!(
            tooltip,
            ": {} – {}",
            item.start.replace('T', " "),
            end.replace('T', " ")
        );
    }
    let _ = write!(
        out,
        "<li class=\"{}\"{style} title=\"{}\">{}{}",
        classes.join(" "),
        escape(&tooltip),
        escape(&time),
        item_link(item, href)
    );
    for detail in &item.details {
        let _ = write!(
            out,
            "<span class=\"detail\">{}: {}</span>",
            escape(&detail.name),
            escape(&detail.value)
        );
    }
    out.push_str("</li>");
}

fn month_html(
    out: &mut String,
    calendar: &BasesCalendar,
    grid_first: Option<Date>,
    grid_last: Option<Date>,
    href: &dyn Fn(&str) -> Option<String>,
) {
    let (Some(first), Some(last)) = (grid_first, grid_last) else {
        return;
    };
    // The month the grid is for: the one holding most of its days.
    let month = add_days(first, ((last - first).get_days() / 2).into());
    let heat = calendar.layout == CalendarLayout::Heat;
    let _ = write!(
        out,
        "<table><caption>{}</caption><thead><tr>",
        month.strftime("%B %Y")
    );
    if calendar.week_numbers {
        out.push_str("<th class=\"wk\">Wk</th>");
    }
    for day in calendar.weekday_order() {
        let _ = write!(out, "<th>{}</th>", WEEKDAY_NAMES[usize::from(day)]);
    }
    out.push_str("</tr></thead><tbody>");
    let mut week = week_start_of(first, calendar.week_start);
    while week <= last {
        out.push_str("<tr>");
        if calendar.week_numbers {
            let iso = add_days(week, 3).iso_week_date().week();
            let _ = write!(out, "<td class=\"wk\">{iso}</td>");
        }
        for offset in 0..7 {
            let day = add_days(week, offset);
            if calendar.hide_weekends && is_weekend(day) {
                continue;
            }
            let class = if day.month() == month.month() {
                ""
            } else {
                " class=\"out\""
            };
            let items: Vec<&CalendarItem> = calendar.items_on(day).collect();
            let _ = write!(out, "<td{class}><span class=\"day\">{}</span>", day.day());
            if heat {
                if !items.is_empty() {
                    let max = f64::from(calendar.heat_max.unwrap_or(6).max(1));
                    #[allow(clippy::cast_precision_loss)]
                    let ratio = items.len() as f64 / max;
                    let opacity = if ratio >= 1.0 {
                        1.0
                    } else if ratio <= 1.0 / 6.0 {
                        0.65
                    } else if ratio <= 0.5 {
                        0.8
                    } else {
                        0.9
                    };
                    let names: Vec<&str> = items
                        .iter()
                        .take(5)
                        .map(|item| item.title.as_str())
                        .collect();
                    let mut title = format!(
                        "{} note{}: {}",
                        items.len(),
                        if items.len() == 1 { "" } else { "s" },
                        names.join(", ")
                    );
                    if items.len() > 5 {
                        let _ = write!(title, " (+{} more)", items.len() - 5);
                    }
                    let _ = write!(
                        out,
                        "<span class=\"heat\" style=\"opacity:{opacity}\" title=\"{}\"></span>",
                        escape(&title)
                    );
                }
            } else if !items.is_empty() {
                out.push_str("<ul>");
                for item in items {
                    item_html(out, calendar, item, href);
                }
                out.push_str("</ul>");
            }
            out.push_str("</td>");
        }
        out.push_str("</tr>");
        week = add_days(week, 7);
    }
    out.push_str("</tbody></table>");
    if heat && calendar.layout == CalendarLayout::Heat && calendar.heat_max != Some(3) {
        // The plugin lists a day's notes when it is picked; statically,
        // every day's notes follow the grid.
        let days: Vec<Date> = calendar
            .days()
            .into_iter()
            .filter(|day| day.month() == month.month())
            .collect();
        list_html(out, calendar, &days, href);
    }
}

fn days_html(out: &mut String, calendar: &BasesCalendar, href: &dyn Fn(&str) -> Option<String>) {
    let days = calendar.days();
    out.push_str("<table><thead><tr>");
    for day in &days {
        let _ = write!(out, "<th>{}</th>", day.strftime("%a %Y-%m-%d"));
    }
    out.push_str("</tr></thead><tbody><tr>");
    for day in &days {
        out.push_str("<td><ul>");
        for item in calendar.items_on(*day) {
            item_html(out, calendar, item, href);
        }
        out.push_str("</ul></td>");
    }
    out.push_str("</tr></tbody></table>");
}

fn list_html(
    out: &mut String,
    calendar: &BasesCalendar,
    days: &[Date],
    href: &dyn Fn(&str) -> Option<String>,
) {
    for day in days {
        let items: Vec<&CalendarItem> = calendar.items_on(*day).collect();
        if items.is_empty() {
            continue;
        }
        let _ = write!(
            out,
            "<section><h5>{}</h5><ul>",
            day.strftime("%A, %Y-%m-%d")
        );
        for item in items {
            item_html(out, calendar, item, href);
        }
        out.push_str("</ul></section>");
    }
}

/// A calendar as text: a month grid marking the days with items (or the
/// days shown), then each day's items, then how many fall outside.
#[must_use]
pub fn render_calendar_text(calendar: &BasesCalendar) -> String {
    let mut out = String::new();
    let (Some(first), Some(last)) = (calendar.first(), calendar.last()) else {
        return out;
    };
    if matches!(
        calendar.layout,
        CalendarLayout::Month | CalendarLayout::Heat
    ) {
        let month = add_days(first, ((last - first).get_days() / 2).into());
        let _ = writeln!(out, "{}", month.strftime("%B %Y"));
        let mut header = String::new();
        if calendar.week_numbers {
            header.push_str("Wk ");
        }
        for day in calendar.weekday_order() {
            let _ = write!(header, " {:<3}", &WEEKDAY_NAMES[usize::from(day)][..2]);
        }
        let _ = writeln!(out, "{}", header.trim_end());
        let mut week = week_start_of(first, calendar.week_start);
        while week <= last {
            let mut line = String::new();
            if calendar.week_numbers {
                let _ = write!(line, "{:>2} ", add_days(week, 3).iso_week_date().week());
            }
            for offset in 0..7 {
                let day = add_days(week, offset);
                if calendar.hide_weekends && is_weekend(day) {
                    continue;
                }
                let count = calendar.items_on(day).count();
                let mark = match count {
                    0 => ' ',
                    1 => '•',
                    _ => '◆',
                };
                if day.month() == month.month() {
                    let _ = write!(line, " {:>2}{mark}", day.day());
                } else {
                    line.push_str("    ");
                }
            }
            let _ = writeln!(out, "{}", line.trim_end());
            week = add_days(week, 7);
        }
        out.push('\n');
    } else {
        let _ = writeln!(out, "{} – {}", calendar.first_day, calendar.last_day);
    }
    for day in calendar.days() {
        let items: Vec<&CalendarItem> = calendar.items_on(day).collect();
        if items.is_empty() {
            continue;
        }
        let _ = writeln!(out, "{}", day.strftime("%a %Y-%m-%d"));
        for item in items {
            let time = item
                .time()
                .filter(|_| item.start_date() == Some(day))
                .map_or_else(
                    || "     ".to_string(),
                    |time| format!("{:>5}", calendar.clock(time)),
                );
            let kind = match item.kind {
                CalendarItemKind::Note => String::new(),
                kind => format!(" ({})", format!("{kind:?}").to_ascii_lowercase()),
            };
            let state = if item.completed {
                " ✓"
            } else if item.skipped {
                " (skipped)"
            } else if item.overdue {
                " (overdue)"
            } else {
                ""
            };
            let _ = writeln!(out, "  {time}  {}{kind}{state}", item.title);
        }
    }
    let outside = calendar.outside();
    if !outside.is_empty() {
        let _ = writeln!(
            out,
            "{} more outside {} – {}",
            outside.len(),
            calendar.first_day,
            calendar.last_day
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn row(path: &str, cells: Value) -> BasesRow {
        BasesRow {
            document_path: path.to_string(),
            file_name: path.trim_end_matches(".md").to_string(),
            file_ext: "md".to_string(),
            file_mtime: 0,
            properties: json!({}),
            formulas: BTreeMap::new(),
            cells: match cells {
                Value::Object(cells) => cells.into_iter().collect(),
                other => panic!("cells must be an object: {other}"),
            },
            group_value: None,
            wb: None,
        }
    }

    fn calendar(
        plugin: CalendarPlugin,
        config: &Value,
        columns: &[String],
        rows: &[BasesRow],
    ) -> Option<BasesCalendar> {
        calendar_with(plugin, config, columns, rows, &[], &HashMap::new())
    }

    /// A calendar on 2026-12-03 at noon UTC, in UTC+1, with these daily
    /// notes (date, path, frontmatter) and occurrence notes.
    fn calendar_with(
        plugin: CalendarPlugin,
        config: &Value,
        columns: &[String],
        rows: &[BasesRow],
        daily_notes: &[(Date, &str, Value)],
        materialized: &HashMap<String, Vec<String>>,
    ) -> Option<BasesCalendar> {
        let Value::Object(config) = config else {
            panic!("config must be an object")
        };
        let tasknotes = TaskNotesConfig::default();
        let display = |key: &str| key.trim_start_matches("note.").to_string();
        let daily_note = |date: Date| {
            daily_notes
                .iter()
                .find(|(day, _, _)| *day == date)
                .map(|(_, path, frontmatter)| DailyNote {
                    path: (*path).to_string(),
                    frontmatter: frontmatter.clone(),
                })
        };
        let context = CalendarViewContext {
            plugin,
            config,
            columns,
            display_name: &display,
            tasknotes: &tasknotes,
            time_zone: DataviewTimeZone::FixedOffsetMinutes(60),
            today: jiff::civil::date(2026, 12, 3),
            now_ms: 1_796_299_200_000,
            daily_note: &daily_note,
            materialized_occurrences: materialized,
        };
        build_calendar(&context, rows, &mut |_, _| {})
    }

    #[test]
    fn calendar_bases_draws_all_day_entries_with_inclusive_ends() {
        let rows = [
            row(
                "a.md",
                json!({"note.start": "2026-12-08", "note.end": "2026-12-10",
                "note.topic": "Trip", "note.who": "Ana"}),
            ),
            row(
                "b.md",
                json!({"note.start": "2026-12-08T15:00", "note.topic": null}),
            ),
            row("c.md", json!({"note.start": "soon"})),
            row("d.md", json!({"note.start": "2027-02-01"})),
        ];
        let columns = ["note.topic".to_string(), "note.who".to_string()];
        let config =
            json!({"startDate": "note.start", "endDate": "note.end", "weekStartDay": "sunday"});
        let cal = calendar(CalendarPlugin::CalendarBases, &config, &columns, &rows).unwrap();
        assert_eq!(cal.layout, CalendarLayout::Month);
        assert_eq!(
            (cal.first_day.as_str(), cal.last_day.as_str()),
            ("2026-11-29", "2027-01-09")
        );
        assert_eq!(cal.week_start, 0);
        let titles: Vec<&str> = cal.items.iter().map(|item| item.title.as_str()).collect();
        // Longer first on a day; the time of day does not place an item.
        assert_eq!(titles, ["Trip", "b", "d"]);
        assert_eq!(cal.items[0].end.as_deref(), Some("2026-12-10"));
        assert_eq!(
            cal.items[0].details,
            [CalendarDetail {
                name: "who".into(),
                value: "Ana".into()
            }]
        );
        assert!(cal.items.iter().all(|item| item.all_day));
        assert_eq!(cal.items[1].start, "2026-12-08");

        let html = render_calendar_html(&cal, &|path| Some(format!("/{path}")));
        assert_eq!(html.matches(">Trip</a>").count(), 3, "three days: {html}");
        assert!(html.contains("<caption>December 2026</caption>"), "{html}");
        assert!(
            html.contains("1 more outside 2026-11-29 – 2027-01-09"),
            "{html}"
        );
        let text = render_calendar_text(&cal);
        assert!(
            text.contains("Tue 2026-12-08\n         Trip\n         b\n"),
            "{text}"
        );
        assert!(text.contains("  8◆  9•"), "{text}");

        let missing = calendar(CalendarPlugin::CalendarBases, &json!({}), &[], &rows);
        assert!(missing.is_none());
    }

    #[test]
    #[allow(clippy::too_many_lines)] // one scenario, checked in full
    fn tasknotes_tasks_give_scheduled_due_spans_and_entries() {
        let rows = [
            row(
                "t1.md",
                json!({"note.title": "Write", "note.scheduled": "2026-12-04T09:00",
                "note.timeEstimate": 90, "note.due": "2026-12-05", "note.priority": "high",
                "note.status": "open"}),
            ),
            // A date-only due on the scheduled day is not drawn twice.
            row(
                "t2.md",
                json!({"note.scheduled": "2026-12-07", "note.due": "2026-12-07",
                "note.status": "done"}),
            ),
            row(
                "t3.md",
                json!({"note.scheduled": "2026-12-08", "note.due": "2026-12-10",
                "note.timeEntries": [{"startTime": "2026-12-08T08:00:00Z",
                    "endTime": "2026-12-08T09:00:00Z"}, {"startTime": "2026-12-09T08:00:00Z"}]}),
            ),
            row(
                "n.md",
                json!({"note.when": "2026-12-01", "note.until": "2026-12-03"}),
            ),
        ];
        let config = json!({"showTimeEntries": true, "startDateProperty": "note.when",
            "endDateProperty": "note.until"});
        let cal = calendar(CalendarPlugin::TaskNotes, &config, &[], &rows).unwrap();
        assert_eq!(cal.layout, CalendarLayout::Month);
        assert_eq!(
            (cal.first_day.as_str(), cal.last_day.as_str()),
            ("2026-11-30", "2027-01-03")
        );
        let summary: Vec<(String, CalendarItemKind, String, Option<String>)> = cal
            .items
            .iter()
            .map(|item| {
                (
                    item.title.clone(),
                    item.kind,
                    item.start.clone(),
                    item.end.clone(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (
                    "n".into(),
                    CalendarItemKind::Property,
                    "2026-12-01".into(),
                    Some("2026-12-02".into())
                ),
                (
                    "Write".into(),
                    CalendarItemKind::Scheduled,
                    "2026-12-04T09:00".into(),
                    Some("2026-12-04T10:30".into())
                ),
                (
                    "Write".into(),
                    CalendarItemKind::Due,
                    "2026-12-05".into(),
                    None
                ),
                (
                    "t2".into(),
                    CalendarItemKind::Scheduled,
                    "2026-12-07".into(),
                    None
                ),
                (
                    "t3".into(),
                    CalendarItemKind::Scheduled,
                    "2026-12-08".into(),
                    None
                ),
                (
                    "t3".into(),
                    CalendarItemKind::TimeEntry,
                    "2026-12-08T09:00".into(),
                    Some("2026-12-08T10:00".into())
                ),
                (
                    "t3".into(),
                    CalendarItemKind::Due,
                    "2026-12-10".into(),
                    None
                ),
            ]
        );
        assert_eq!(cal.items[1].color.as_deref(), Some("#ff0000"));
        assert!(cal.items[3].completed);

        // With the span on, scheduled and due become one bar.
        let config = json!({"showScheduledToDueSpan": true, "calendarView": "listWeek",
            "initialDate": "2026-12-06", "listDayCount": 5});
        let cal = calendar(CalendarPlugin::TaskNotes, &config, &[], &rows).unwrap();
        assert_eq!(cal.layout, CalendarLayout::List);
        assert_eq!(
            (cal.first_day.as_str(), cal.last_day.as_str()),
            ("2026-12-06", "2026-12-10")
        );
        let span = cal.items.iter().find(|item| item.path == "t3.md").unwrap();
        assert_eq!(
            (span.kind, span.end.as_deref()),
            (CalendarItemKind::Span, Some("2026-12-10"))
        );
        let html = render_calendar_html(&cal, &|_| None);
        assert!(html.contains("<h5>Tuesday, 2026-12-08</h5>"), "{html}");
        assert!(
            html.contains("class=\"done\"") || html.contains("scheduled done"),
            "{html}"
        );
        let text = render_calendar_text(&cal);
        assert!(text.starts_with("2026-12-06 – 2026-12-10\n"), "{text}");
        assert!(text.contains("t3 (span)"), "{text}");
    }

    /// A recurring task shows its next date, the rule's other dates and its
    /// recorded instances; an occurrence note replaces its date; a task's
    /// dates outside the month are listed after it.
    #[test]
    fn tasknotes_recurring_tasks_show_each_occurrence() {
        let rows = [
            // 2026-11-30 and 2026-12-07 are Mondays.
            row(
                "r.md",
                json!({"note.title": "Review", "note.scheduled": "2026-12-07",
                "note.recurrence": "DTSTART:20261130;FREQ=WEEKLY;BYDAY=MO",
                "note.complete_instances": ["2026-11-30"],
                "note.skipped_instances": ["2026-12-14"]}),
            ),
            row(
                "p.md",
                json!({"note.title": "Water", "note.scheduled": "2026-12-01T08:00",
                "note.recurrence": "FREQ=DAILY;COUNT=3"}),
            ),
            row(
                "f.md",
                json!({"note.title": "Later", "note.scheduled": "2027-03-01"}),
            ),
        ];
        let materialized = HashMap::from([("p.md".to_string(), vec!["2026-12-02".to_string()])]);
        let cal = calendar_with(
            CalendarPlugin::TaskNotes,
            &json!({}),
            &[],
            &rows,
            &[],
            &materialized,
        )
        .unwrap();
        let summary: Vec<String> = cal
            .items
            .iter()
            .map(|item| {
                format!(
                    "{} {} {:?} {:?}{}{}",
                    item.start,
                    item.title,
                    item.kind,
                    item.recurring,
                    if item.completed { " done" } else { "" },
                    if item.skipped { " skipped" } else { "" },
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                "2026-11-30 Review Recurring Some(Pattern) done",
                "2026-12-01T08:00 Water Scheduled Some(NextScheduled)",
                "2026-12-03T08:00 Water Recurring Some(Pattern)",
                "2026-12-07 Review Scheduled Some(NextScheduled)",
                "2026-12-14 Review Recurring Some(Pattern) skipped",
                "2026-12-21 Review Recurring Some(Pattern)",
                "2026-12-28 Review Recurring Some(Pattern)",
                "2027-03-01 Later Scheduled None",
            ]
        );
        let html = render_calendar_html(&cal, &|_| None);
        assert!(
            html.contains("<li class=\"recurring skipped pattern\""),
            "{html}"
        );
        assert!(
            html.contains("1 more outside 2026-11-30 – 2027-01-03"),
            "{html}"
        );
        let text = render_calendar_text(&cal);
        assert!(text.contains("Review (recurring) (skipped)"), "{text}");

        // Without recurring tasks, only the recorded instances remain beside
        // the task's own date.
        let cal = calendar_with(
            CalendarPlugin::TaskNotes,
            &json!({"showRecurring": false, "showSkippedRecurringInstances": false}),
            &[],
            &rows[..1],
            &[],
            &HashMap::new(),
        )
        .unwrap();
        let starts: Vec<(&str, CalendarItemKind)> = cal
            .items
            .iter()
            .map(|item| (item.start.as_str(), item.kind))
            .collect();
        assert_eq!(
            starts,
            [
                ("2026-11-30", CalendarItemKind::Recurring),
                ("2026-12-07", CalendarItemKind::Scheduled)
            ]
        );
    }

    /// A drawn timeblock: path, title, start, end, colour.
    type Block<'a> = (&'a str, &'a str, &'a str, Option<&'a str>, Option<&'a str>);

    /// Timeblocks come from the shown days' daily notes.
    #[test]
    fn tasknotes_calendar_draws_timeblocks_from_daily_notes() {
        let daily = [
            (
                jiff::civil::date(2026, 12, 4),
                "Daily/2026-12-04.md",
                json!({"timeblocks": [
                    {"id": "tb-1", "title": "Deep work", "startTime": "09:00",
                     "endTime": "11:00", "color": "#22c55e", "description": "No meetings"},
                    {"id": "tb-2", "title": "Late", "startTime": "22:00", "endTime": "00:00"},
                    {"title": "No id", "startTime": "12:00", "endTime": "13:00"}
                ]}),
            ),
            (
                jiff::civil::date(2027, 2, 1),
                "Daily/2027-02-01.md",
                json!({"timeblocks": [
                    {"id": "tb-3", "title": "Away", "startTime": "09:00", "endTime": "10:00"}
                ]}),
            ),
        ];
        let open = |config: Value| {
            calendar_with(
                CalendarPlugin::TaskNotes,
                &config,
                &[],
                &[],
                &daily,
                &HashMap::new(),
            )
            .unwrap()
        };
        let cal = open(json!({"calendarView": "timeGridWeek"}));
        let blocks: Vec<Block<'_>> = cal
            .items
            .iter()
            .map(|item| {
                (
                    item.path.as_str(),
                    item.title.as_str(),
                    item.start.as_str(),
                    item.end.as_deref(),
                    item.color.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            blocks,
            [
                (
                    "Daily/2026-12-04.md",
                    "Deep work",
                    "2026-12-04T09:00",
                    Some("2026-12-04T11:00"),
                    Some("#22c55e")
                ),
                (
                    "Daily/2026-12-04.md",
                    "Late",
                    "2026-12-04T22:00",
                    Some("2026-12-05T00:00"),
                    Some("#6366f1")
                ),
            ]
        );
        assert_eq!(cal.items[0].kind, CalendarItemKind::Timeblock);
        assert_eq!(cal.items[0].details[0].value, "No meetings");
        let html = render_calendar_html(&cal, &|path| Some(format!("/{path}")));
        assert!(
            html.contains("<li class=\"timeblock\" style=\"--event-color:#22c55e\""),
            "{html}"
        );
        assert!(open(json!({"showTimeblocks": false})).items.is_empty());
    }

    /// An agenda list can copy a passed date onto today.
    #[test]
    fn tasknotes_lists_show_overdue_dates_on_today() {
        let rows = [row(
            "o.md",
            json!({"note.title": "File taxes", "note.scheduled": "2026-11-20"}),
        )];
        let config = json!({"calendarView": "listWeek", "showOverdueOnToday": true});
        let cal = calendar(CalendarPlugin::TaskNotes, &config, &[], &rows).unwrap();
        let items: Vec<(&str, bool)> = cal
            .items
            .iter()
            .map(|item| (item.start.as_str(), item.overdue))
            .collect();
        assert_eq!(items, [("2026-11-20", false), ("2026-12-03", true)]);
        assert!(render_calendar_text(&cal).contains("File taxes (scheduled) (overdue)"));
    }

    #[test]
    fn tasknotes_layouts_open_where_the_view_says() {
        let rows = [row("t.md", json!({"note.scheduled": "2026-12-20T14:30"}))];
        let open =
            |config: Value| calendar(CalendarPlugin::TaskNotes, &config, &[], &rows).unwrap();
        let week = open(json!({"calendarView": "timeGridWeek", "firstDay": "0",
            "initialDateProperty": "note.scheduled", "timeFormat": "12"}));
        assert_eq!(week.layout, CalendarLayout::Days);
        assert_eq!(
            (week.first_day.as_str(), week.last_day.as_str()),
            ("2026-12-20", "2026-12-26")
        );
        assert!(render_calendar_text(&week).contains("2:30pm  t"));
        let days = open(json!({"calendarView": "timeGridCustom", "customDayCount": 2}));
        assert_eq!(
            (days.first_day.as_str(), days.last_day.as_str()),
            ("2026-12-03", "2026-12-04")
        );
        let year = open(json!({"calendarView": "multiMonthYear"}));
        assert_eq!(
            (year.first_day.as_str(), year.last_day.as_str()),
            ("2026-01-01", "2026-12-31")
        );
        let html = render_calendar_html(&year, &|_| None);
        assert_eq!(html.matches("<table>").count(), 12, "{html}");
        let legacy = open(json!({"options": {"calendarView": "timeGridDay"}}));
        assert_eq!(
            (legacy.layout, legacy.first_day.as_str()),
            (CalendarLayout::Days, "2026-12-03")
        );
    }

    #[test]
    fn mini_calendar_shades_days_by_their_notes() {
        let rows = [
            row(
                "2026-12-02 Daily.md",
                json!({"file.ctime": 1_796_169_600_000_i64}),
            ),
            row(
                "a.md",
                json!({"note.day": "2026/12/02", "note.title": "Task A"}),
            ),
            row("b.md", json!({"note.day": "Meeting on 2026-12-15"})),
            row("c.md", json!({"note.day": "2026-12-02T23:30"})),
        ];
        let cal = calendar(
            CalendarPlugin::TaskNotesMini,
            &json!({"dateProperty": "note.day", "heatMapMaxCount": 2}),
            &[],
            &rows,
        )
        .unwrap();
        assert_eq!(cal.layout, CalendarLayout::Heat);
        assert_eq!(cal.heat_max, Some(2));
        assert!(cal.week_numbers);
        let starts: Vec<&str> = cal.items.iter().map(|item| item.start.as_str()).collect();
        assert_eq!(starts, ["2026-12-02", "2026-12-02", "2026-12-15"]);
        let html = render_calendar_html(&cal, &|_| None);
        assert!(
            html.contains("<span class=\"heat\" style=\"opacity:1\" title=\"2 notes: Task A, c\">"),
            "{html}"
        );
        assert!(html.contains("<td class=\"wk\">49</td>"), "{html}");
        let text = render_calendar_text(&cal);
        assert!(text.contains("Wk  Mo  Tu"), "{text}");
        assert!(text.contains("49       1   2◆"), "{text}");

        // Without a date property, the file's creation time places a row.
        let cal = calendar(CalendarPlugin::TaskNotesMini, &json!({}), &[], &rows[..1]).unwrap();
        assert_eq!(cal.items[0].start, "2026-12-02");
    }
}
