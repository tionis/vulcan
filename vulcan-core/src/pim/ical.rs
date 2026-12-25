//! Typed projection of iCalendar (RFC 5545) objects over the lossless content lines.
//!
//! The projection is read-only and derived: the [`Document`] stays the source of
//! truth, and every projected item remembers the content-line indices it came
//! from so a later edit can patch exactly those lines.

use std::fmt;

use jiff::civil::{Date, DateTime, Time};
use jiff::Timestamp;
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};

use super::contentline::{split_unescaped, unescape_text, ContentLine, Diagnostic, Document};

/// A `BEGIN`/`END` block and the property lines directly inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    /// Upper-cased component name, such as `VEVENT`.
    pub name: String,
    /// Index of the `BEGIN` line in [`Document::lines`].
    pub begin: usize,
    /// Index of the matching `END` line, if there was one.
    pub end: Option<usize>,
    /// Indices of the property lines directly inside this component.
    pub properties: Vec<usize>,
    pub children: Vec<Component>,
}

impl Component {
    /// The property lines of this component, in order.
    pub fn property_lines<'a>(
        &'a self,
        document: &'a Document,
    ) -> impl Iterator<Item = (usize, &'a ContentLine)> + 'a {
        self.properties
            .iter()
            .map(move |&index| (index, &document.lines()[index]))
    }

    /// The first property with this name.
    #[must_use]
    pub fn property<'a>(&self, document: &'a Document, name: &str) -> Option<&'a ContentLine> {
        self.properties
            .iter()
            .map(|&index| &document.lines()[index])
            .find(|line| line.name == name)
    }

    /// All properties with this name.
    pub fn properties_named<'a>(
        &'a self,
        document: &'a Document,
        name: &'a str,
    ) -> impl Iterator<Item = &'a ContentLine> + 'a {
        self.properties
            .iter()
            .map(move |&index| &document.lines()[index])
            .filter(move |line| line.name == name)
    }
}

/// Build the component tree. Unbalanced `BEGIN`/`END` lines become diagnostics.
#[must_use]
pub fn components(document: &Document) -> (Vec<Component>, Vec<Diagnostic>) {
    let mut roots = Vec::new();
    let mut stack: Vec<Component> = Vec::new();
    let mut diagnostics = Vec::new();
    for (index, line) in document.lines().iter().enumerate() {
        match line.name.as_str() {
            "BEGIN" => stack.push(Component {
                name: line.value.trim().to_ascii_uppercase(),
                begin: index,
                end: None,
                properties: Vec::new(),
                children: Vec::new(),
            }),
            "END" => {
                let name = line.value.trim().to_ascii_uppercase();
                let Some(position) = stack.iter().rposition(|open| open.name == name) else {
                    diagnostics.push(Diagnostic {
                        line: line.line,
                        message: format!("`END:{name}` without a matching `BEGIN`"),
                    });
                    continue;
                };
                // Close any components left open inside this one.
                while stack.len() > position + 1 {
                    let unclosed = stack.pop().expect("stack is longer than position");
                    diagnostics.push(Diagnostic {
                        line: document.lines()[unclosed.begin].line,
                        message: format!("`BEGIN:{}` is never closed", unclosed.name),
                    });
                    attach(&mut stack, &mut roots, unclosed);
                }
                let mut closed = stack.pop().expect("position is within the stack");
                closed.end = Some(index);
                attach(&mut stack, &mut roots, closed);
            }
            _ => match stack.last_mut() {
                Some(open) => open.properties.push(index),
                None => diagnostics.push(Diagnostic {
                    line: line.line,
                    message: format!("property `{}` outside any component", line.name),
                }),
            },
        }
    }
    while let Some(unclosed) = stack.pop() {
        diagnostics.push(Diagnostic {
            line: document.lines()[unclosed.begin].line,
            message: format!("`BEGIN:{}` is never closed", unclosed.name),
        });
        attach(&mut stack, &mut roots, unclosed);
    }
    (roots, diagnostics)
}

fn attach(stack: &mut [Component], roots: &mut Vec<Component>, component: Component) {
    match stack.last_mut() {
        Some(parent) => parent.children.push(component),
        None => roots.push(component),
    }
}

/// A DATE or DATE-TIME value in one of its three forms (RFC 5545 §3.3.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DateValue {
    /// An all-day date (`VALUE=DATE`).
    Date(Date),
    /// Local time without a time zone ("floating").
    Floating(DateTime),
    /// An absolute UTC instant (trailing `Z`).
    Utc(Timestamp),
    /// Local time in the named zone (`TZID=`); resolved against IANA names,
    /// Windows names or the calendar's `VTIMEZONE` definitions.
    Zoned { datetime: DateTime, tzid: String },
}

impl DateValue {
    /// Parse the value of a DATE or DATE-TIME property line.
    pub fn from_line(line: &ContentLine) -> Result<Self, String> {
        Self::parse(
            line.value.trim(),
            line.param_value("VALUE"),
            line.param_value("TZID"),
        )
    }

    /// Parse one value, honouring an explicit `VALUE=` type and `TZID`.
    pub fn parse(
        value: &str,
        value_type: Option<&str>,
        tzid: Option<&str>,
    ) -> Result<Self, String> {
        let is_date = value_type.is_some_and(|kind| kind.eq_ignore_ascii_case("DATE"))
            || (value.len() == 8 && !value.contains('T'));
        if is_date {
            return parse_date(value).map(Self::Date);
        }
        let (body, utc) = match value.strip_suffix(['Z', 'z']) {
            Some(body) => (body, true),
            None => (value, false),
        };
        let datetime = parse_datetime(body)?;
        if utc {
            let timestamp = datetime
                .to_zoned(jiff::tz::TimeZone::UTC)
                .map_err(|error| format!("invalid UTC date-time `{value}`: {error}"))?
                .timestamp();
            return Ok(Self::Utc(timestamp));
        }
        match tzid {
            Some(tzid) if !tzid.trim().is_empty() => Ok(Self::Zoned {
                datetime,
                tzid: tzid.trim().trim_start_matches('/').to_string(),
            }),
            _ => Ok(Self::Floating(datetime)),
        }
    }

    #[must_use]
    pub fn is_date(&self) -> bool {
        matches!(self, Self::Date(_))
    }

    /// The civil date-time as written (midnight for dates, UTC wall time for instants).
    #[must_use]
    pub fn civil(&self) -> DateTime {
        match self {
            Self::Date(date) => date.to_datetime(Time::midnight()),
            Self::Floating(datetime) | Self::Zoned { datetime, .. } => *datetime,
            Self::Utc(timestamp) => timestamp.to_zoned(jiff::tz::TimeZone::UTC).datetime(),
        }
    }

    /// The `TZID` of a zoned value.
    #[must_use]
    pub fn tzid(&self) -> Option<&str> {
        match self {
            Self::Zoned { tzid, .. } => Some(tzid),
            _ => None,
        }
    }
}

impl fmt::Display for DateValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Date(date) => write!(formatter, "{date}"),
            Self::Floating(datetime) => write!(formatter, "{datetime}"),
            Self::Utc(timestamp) => write!(formatter, "{timestamp}"),
            Self::Zoned { datetime, tzid } => write!(formatter, "{datetime}[{tzid}]"),
        }
    }
}

impl Serialize for DateValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        match self {
            Self::Date(date) => {
                map.serialize_entry("kind", "date")?;
                map.serialize_entry("value", &date.to_string())?;
            }
            Self::Floating(datetime) => {
                map.serialize_entry("kind", "floating")?;
                map.serialize_entry("value", &datetime.to_string())?;
            }
            Self::Utc(timestamp) => {
                map.serialize_entry("kind", "utc")?;
                map.serialize_entry("value", &timestamp.to_string())?;
            }
            Self::Zoned { datetime, tzid } => {
                map.serialize_entry("kind", "zoned")?;
                map.serialize_entry("value", &datetime.to_string())?;
                map.serialize_entry("tzid", tzid)?;
            }
        }
        map.end()
    }
}

fn digits(value: &str, range: std::ops::Range<usize>, what: &str) -> Result<i16, String> {
    value
        .get(range)
        .filter(|part| part.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|part| part.parse::<i16>().ok())
        .ok_or_else(|| format!("invalid {what} in `{value}`"))
}

fn parse_date(value: &str) -> Result<Date, String> {
    if value.len() != 8 {
        return Err(format!("invalid date `{value}`: expected YYYYMMDD"));
    }
    let year = digits(value, 0..4, "year")?;
    let month = i8::try_from(digits(value, 4..6, "month")?).map_err(|error| error.to_string())?;
    let day = i8::try_from(digits(value, 6..8, "day")?).map_err(|error| error.to_string())?;
    Date::new(year, month, day).map_err(|error| format!("invalid date `{value}`: {error}"))
}

fn parse_datetime(value: &str) -> Result<DateTime, String> {
    let (date, time) = value
        .split_once(['T', 't'])
        .ok_or_else(|| format!("invalid date-time `{value}`: expected YYYYMMDDTHHMMSS"))?;
    let date = parse_date(date)?;
    let time = parse_time(time)?;
    Ok(date.to_datetime(time))
}

fn parse_time(value: &str) -> Result<Time, String> {
    if value.len() != 6 {
        return Err(format!("invalid time `{value}`: expected HHMMSS"));
    }
    let hour = i8::try_from(digits(value, 0..2, "hour")?).map_err(|error| error.to_string())?;
    let minute = i8::try_from(digits(value, 2..4, "minute")?).map_err(|error| error.to_string())?;
    // A leap second (60) is accepted and treated as the last second of the minute.
    let second = i8::try_from(digits(value, 4..6, "second")?)
        .map_err(|error| error.to_string())?
        .min(59);
    Time::new(hour, minute, second, 0).map_err(|error| format!("invalid time `{value}`: {error}"))
}

/// A DURATION value (RFC 5545 §3.3.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IcalDuration {
    pub negative: bool,
    pub weeks: i64,
    pub days: i64,
    pub hours: i64,
    pub minutes: i64,
    pub seconds: i64,
}

impl IcalDuration {
    pub fn parse(value: &str) -> Result<Self, String> {
        let invalid = || format!("invalid duration `{value}`");
        let mut rest = value.trim();
        let mut duration = Self::default();
        if let Some(after) = rest.strip_prefix('-') {
            duration.negative = true;
            rest = after;
        } else if let Some(after) = rest.strip_prefix('+') {
            rest = after;
        }
        rest = rest.strip_prefix(['P', 'p']).ok_or_else(invalid)?;
        let mut in_time = false;
        let mut number = String::new();
        let mut any = false;
        for character in rest.chars() {
            match character.to_ascii_uppercase() {
                '0'..='9' => number.push(character),
                'T' if number.is_empty() && !in_time => in_time = true,
                unit @ ('W' | 'D' | 'H' | 'M' | 'S') => {
                    let amount: i64 = number.parse().map_err(|_| invalid())?;
                    number.clear();
                    any = true;
                    match (unit, in_time) {
                        ('W', false) => duration.weeks = amount,
                        ('D', false) => duration.days = amount,
                        ('H', true) => duration.hours = amount,
                        ('M', true) => duration.minutes = amount,
                        ('S', true) => duration.seconds = amount,
                        _ => return Err(invalid()),
                    }
                }
                _ => return Err(invalid()),
            }
        }
        if !number.is_empty() || !any {
            return Err(invalid());
        }
        Ok(duration)
    }

    /// The nominal day part (weeks and days), signed.
    #[must_use]
    pub fn signed_days(&self) -> i64 {
        let days = self.weeks * 7 + self.days;
        if self.negative {
            -days
        } else {
            days
        }
    }

    /// The exact time part in seconds, signed.
    #[must_use]
    pub fn signed_seconds(&self) -> i64 {
        let seconds = self.hours * 3600 + self.minutes * 60 + self.seconds;
        if self.negative {
            -seconds
        } else {
            seconds
        }
    }
}

impl fmt::Display for IcalDuration {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.negative {
            formatter.write_str("-")?;
        }
        formatter.write_str("P")?;
        if self.weeks != 0 {
            write!(formatter, "{}W", self.weeks)?;
        }
        if self.days != 0 {
            write!(formatter, "{}D", self.days)?;
        }
        if self.hours != 0 || self.minutes != 0 || self.seconds != 0 {
            formatter.write_str("T")?;
            if self.hours != 0 {
                write!(formatter, "{}H", self.hours)?;
            }
            if self.minutes != 0 {
                write!(formatter, "{}M", self.minutes)?;
            }
            if self.seconds != 0 {
                write!(formatter, "{}S", self.seconds)?;
            }
        }
        if self.weeks == 0
            && self.days == 0
            && self.hours == 0
            && self.minutes == 0
            && self.seconds == 0
        {
            formatter.write_str("T0S")?;
        }
        Ok(())
    }
}

impl Serialize for IcalDuration {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// An RDATE entry: a single date or date-time, or a period.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecurrenceDate {
    Single { start: DateValue },
    Period { start: DateValue, end: PeriodEnd },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PeriodEnd {
    End(DateValue),
    Duration(IcalDuration),
}

impl RecurrenceDate {
    #[must_use]
    pub fn start(&self) -> &DateValue {
        match self {
            Self::Single { start } | Self::Period { start, .. } => start,
        }
    }
}

/// When an alarm fires.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Trigger {
    /// Relative to the event's start, or to its end with `RELATED=END`.
    Relative {
        offset: IcalDuration,
        related_to_end: bool,
    },
    Absolute {
        at: DateValue,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Alarm {
    pub action: Option<String>,
    pub trigger: Option<Trigger>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Whether the alarm carries `ACKNOWLEDGED` (RFC 9074): a client
    /// dismissed it, so it should not fire again.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub acknowledged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Attendee {
    pub address: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub participation: Option<String>,
}

/// One `VEVENT`: a single event, a recurring master, or an override of one
/// occurrence (`RECURRENCE-ID`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Event {
    /// Index of this event's `BEGIN:VEVENT` line.
    #[serde(skip)]
    pub begin: usize,
    pub line: usize,
    pub uid: Option<String>,
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    pub start: Option<DateValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<DateValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<IcalDuration>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rrule: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rdate: Vec<RecurrenceDate>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exdate: Vec<DateValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recurrence_id: Option<DateValue>,
    /// `RANGE=THISANDFUTURE` on the `RECURRENCE-ID`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub this_and_future: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transparency: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sequence: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organizer: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attendees: Vec<Attendee>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub alarms: Vec<Alarm>,
}

impl Event {
    /// Whether this event has scheduling data, which a `CalDAV` scheduling
    /// server may act on when the event is written.
    #[must_use]
    pub fn has_scheduling(&self) -> bool {
        self.organizer.is_some() || !self.attendees.is_empty()
    }

    #[must_use]
    pub fn is_recurring(&self) -> bool {
        !self.rrule.is_empty() || !self.rdate.is_empty()
    }
}

/// One `RELATED-TO` of a to-do: another component's UID and how it relates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Relation {
    pub uid: String,
    /// `RELTYPE`, upper-cased; `PARENT` when absent.
    pub kind: String,
}

/// One `VTODO`: a task of a task list, a recurring master, or an override.
///
/// The properties it shares with events (UID, SUMMARY, DTSTART, DURATION,
/// RRULE, RDATE, EXDATE, RECURRENCE-ID, STATUS, CATEGORIES, alarms) are
/// projected the same way, into `common`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Todo {
    #[serde(flatten)]
    pub common: Event,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due: Option<DateValue>,
    /// When it was completed (`COMPLETED`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed: Option<DateValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent_complete: Option<u8>,
    /// `PRIORITY`: 1 (highest) to 9 (lowest); 0 means undefined and is left out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub related_to: Vec<Relation>,
}

impl Todo {
    /// The UID of its parent task (the first `RELATED-TO;RELTYPE=PARENT`).
    #[must_use]
    pub fn parent(&self) -> Option<&str> {
        self.related_to
            .iter()
            .find(|relation| relation.kind == "PARENT")
            .map(|relation| relation.uid.as_str())
    }

    /// Whether it is done: `STATUS:COMPLETED`, or a `COMPLETED` time without
    /// a status.
    #[must_use]
    pub fn is_completed(&self) -> bool {
        match self.common.status.as_deref() {
            Some(status) => status == "COMPLETED",
            None => self.completed.is_some(),
        }
    }
}

/// The projection of one iCalendar object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Calendar {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// `X-WR-CALNAME`, the display name many feeds carry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `X-WR-TIMEZONE`, a default zone some feeds use for floating times.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_timezone: Option<String>,
    pub events: Vec<Event>,
    /// The `VTODO`s, in document order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub todos: Vec<Todo>,
    /// TZIDs of the `VTIMEZONE` definitions in the object.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub timezones: Vec<String>,
    /// Counts of other components (`VTODO`, `VJOURNAL`, ...), by name.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub other_components: std::collections::BTreeMap<String, usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<Diagnostic>,
}

/// Project a parsed iCalendar document.
#[must_use]
pub fn project(document: &Document) -> (Calendar, Vec<Component>) {
    let (roots, mut diagnostics) = components(document);
    diagnostics.extend(document.diagnostics().iter().cloned());
    let mut calendar = Calendar {
        product: None,
        version: None,
        name: None,
        default_timezone: None,
        events: Vec::new(),
        todos: Vec::new(),
        timezones: Vec::new(),
        other_components: std::collections::BTreeMap::new(),
        diagnostics: Vec::new(),
    };
    let mut saw_calendar = false;
    for root in &roots {
        if root.name != "VCALENDAR" {
            diagnostics.push(Diagnostic {
                line: document.lines()[root.begin].line,
                message: format!("top-level `{}` outside `VCALENDAR`", root.name),
            });
            continue;
        }
        saw_calendar = true;
        let text = |name: &str| {
            root.property(document, name)
                .map(|line| unescape_text(&line.value))
        };
        calendar.product = calendar.product.take().or_else(|| text("PRODID"));
        calendar.version = calendar.version.take().or_else(|| text("VERSION"));
        calendar.name = calendar.name.take().or_else(|| text("X-WR-CALNAME"));
        calendar.default_timezone = calendar
            .default_timezone
            .take()
            .or_else(|| text("X-WR-TIMEZONE"));
        for child in &root.children {
            match child.name.as_str() {
                "VEVENT" => calendar
                    .events
                    .push(project_event(document, child, &mut diagnostics)),
                "VTODO" => calendar
                    .todos
                    .push(project_todo(document, child, &mut diagnostics)),
                "VTIMEZONE" => {
                    if let Some(tzid) = child.property(document, "TZID") {
                        calendar.timezones.push(tzid.value.trim().to_string());
                    }
                }
                other => {
                    *calendar
                        .other_components
                        .entry(other.to_string())
                        .or_default() += 1;
                }
            }
        }
    }
    if !saw_calendar && !document.lines().is_empty() {
        diagnostics.push(Diagnostic {
            line: document.lines()[0].line,
            message: "no `BEGIN:VCALENDAR` found".to_string(),
        });
    }
    diagnostics.sort_by_key(|diagnostic| diagnostic.line);
    calendar.diagnostics = diagnostics;
    (calendar, roots)
}

fn project_event(
    document: &Document,
    component: &Component,
    diagnostics: &mut Vec<Diagnostic>,
) -> Event {
    let event = project_common(document, component, diagnostics);
    validate_event(&event, diagnostics);
    event
}

fn project_todo(
    document: &Document,
    component: &Component,
    diagnostics: &mut Vec<Diagnostic>,
) -> Todo {
    let mut todo = Todo {
        common: project_common(document, component, diagnostics),
        due: None,
        completed: None,
        percent_complete: None,
        priority: None,
        related_to: Vec::new(),
    };
    let mut report = |line: &ContentLine, message: String| {
        diagnostics.push(Diagnostic {
            line: line.line,
            message,
        });
    };
    for (_, line) in component.property_lines(document) {
        match line.name.as_str() {
            "DUE" | "COMPLETED" => match DateValue::from_line(line) {
                Ok(value) if line.name == "DUE" => todo.due = Some(value),
                Ok(value) => todo.completed = Some(value),
                Err(message) => report(line, message),
            },
            "PERCENT-COMPLETE" => match line.value.trim().parse::<u8>() {
                Ok(percent) if percent <= 100 => todo.percent_complete = Some(percent),
                _ => report(line, format!("invalid PERCENT-COMPLETE `{}`", line.value)),
            },
            "PRIORITY" => match line.value.trim().parse::<u8>() {
                Ok(0) => {}
                Ok(priority) if priority <= 9 => todo.priority = Some(priority),
                _ => report(line, format!("invalid PRIORITY `{}`", line.value)),
            },
            "RELATED-TO" => {
                let uid = line.value.trim();
                if !uid.is_empty() {
                    todo.related_to.push(Relation {
                        uid: uid.to_string(),
                        kind: line
                            .param_value("RELTYPE")
                            .map_or_else(|| "PARENT".to_string(), str::to_ascii_uppercase),
                    });
                }
            }
            _ => {}
        }
    }
    validate_todo(&todo, diagnostics);
    todo
}

fn validate_todo(todo: &Todo, diagnostics: &mut Vec<Diagnostic>) {
    let line = todo.common.line;
    let mut push = |message: &str| {
        diagnostics.push(Diagnostic {
            line,
            message: message.to_string(),
        });
    };
    if todo.common.uid.is_none() {
        push("VTODO has no UID");
    }
    if todo.due.is_some() && todo.common.duration.is_some() {
        push("VTODO has both DUE and DURATION");
    }
    if todo.common.duration.is_some() && todo.common.start.is_none() {
        push("VTODO has DURATION without DTSTART");
    }
    if todo.common.is_recurring() && todo.common.start.is_none() && todo.due.is_none() {
        push("recurring VTODO has neither DTSTART nor DUE");
    }
}

/// The properties events and to-dos share.
fn project_common(
    document: &Document,
    component: &Component,
    diagnostics: &mut Vec<Diagnostic>,
) -> Event {
    let mut event = Event::empty(component.begin, document.lines()[component.begin].line);
    let mut report = |line: &ContentLine, message: String| {
        diagnostics.push(Diagnostic {
            line: line.line,
            message,
        });
    };
    for (_, line) in component.property_lines(document) {
        match line.name.as_str() {
            "UID" => event.uid = Some(line.value.trim().to_string()),
            "SUMMARY" => event.summary = Some(unescape_text(&line.value)),
            "DESCRIPTION" => event.description = Some(unescape_text(&line.value)),
            "LOCATION" => event.location = Some(unescape_text(&line.value)),
            "STATUS" => event.status = Some(line.value.trim().to_ascii_uppercase()),
            "TRANSP" => event.transparency = Some(line.value.trim().to_ascii_uppercase()),
            "SEQUENCE" => match line.value.trim().parse() {
                Ok(sequence) => event.sequence = Some(sequence),
                Err(_) => report(line, format!("invalid SEQUENCE `{}`", line.value)),
            },
            "DTSTART" | "DTEND" | "RECURRENCE-ID" => match DateValue::from_line(line) {
                Ok(value) => match line.name.as_str() {
                    "DTSTART" => event.start = Some(value),
                    "DTEND" => event.end = Some(value),
                    _ => {
                        event.this_and_future = line
                            .param_value("RANGE")
                            .is_some_and(|range| range.eq_ignore_ascii_case("THISANDFUTURE"));
                        event.recurrence_id = Some(value);
                    }
                },
                Err(message) => report(line, message),
            },
            "DURATION" => match IcalDuration::parse(&line.value) {
                Ok(duration) => event.duration = Some(duration),
                Err(message) => report(line, message),
            },
            "RRULE" => event.rrule.push(line.value.trim().to_string()),
            "RDATE" => {
                for parsed in recurrence_dates(line) {
                    match parsed {
                        Ok(date) => event.rdate.push(date),
                        Err(message) => report(line, message),
                    }
                }
            }
            "EXDATE" => {
                for parsed in exception_dates(line) {
                    match parsed {
                        Ok(date) => event.exdate.push(date),
                        Err(message) => report(line, message),
                    }
                }
            }
            "ORGANIZER" => event.organizer = Some(line.value.trim().to_string()),
            "ATTENDEE" => event.attendees.push(Attendee {
                address: line.value.trim().to_string(),
                name: line.param_value("CN").map(str::to_string),
                participation: line.param_value("PARTSTAT").map(str::to_ascii_uppercase),
            }),
            "CATEGORIES" => event.categories.extend(
                split_unescaped(&line.value, ',')
                    .into_iter()
                    .map(unescape_text)
                    .filter(|category| !category.is_empty()),
            ),
            _ => {}
        }
    }
    for child in &component.children {
        if child.name == "VALARM" {
            event
                .alarms
                .push(project_alarm(document, child, diagnostics));
        }
    }
    event
}

impl Event {
    fn empty(begin: usize, line: usize) -> Self {
        Self {
            begin,
            line,
            uid: None,
            summary: None,
            description: None,
            location: None,
            start: None,
            end: None,
            duration: None,
            rrule: Vec::new(),
            rdate: Vec::new(),
            exdate: Vec::new(),
            recurrence_id: None,
            this_and_future: false,
            status: None,
            transparency: None,
            sequence: None,
            organizer: None,
            attendees: Vec::new(),
            categories: Vec::new(),
            alarms: Vec::new(),
        }
    }
}

fn validate_event(event: &Event, diagnostics: &mut Vec<Diagnostic>) {
    if event.uid.is_none() {
        diagnostics.push(Diagnostic {
            line: event.line,
            message: "VEVENT has no UID".to_string(),
        });
    }
    if event.start.is_none() {
        diagnostics.push(Diagnostic {
            line: event.line,
            message: "VEVENT has no DTSTART".to_string(),
        });
    }
    if event.end.is_some() && event.duration.is_some() {
        diagnostics.push(Diagnostic {
            line: event.line,
            message: "VEVENT has both DTEND and DURATION".to_string(),
        });
    }
}

/// The dates or periods of one `RDATE` line.
fn recurrence_dates(line: &ContentLine) -> Vec<Result<RecurrenceDate, String>> {
    let is_period = line
        .param_value("VALUE")
        .is_some_and(|kind| kind.eq_ignore_ascii_case("PERIOD"));
    line.value
        .split(',')
        .filter(|part| !part.trim().is_empty())
        .map(|part| {
            if is_period || part.contains('/') {
                parse_period(part.trim(), line.param_value("TZID"))
            } else {
                DateValue::parse(
                    part.trim(),
                    line.param_value("VALUE"),
                    line.param_value("TZID"),
                )
                .map(|start| RecurrenceDate::Single { start })
            }
        })
        .collect()
}

/// The dates of one `EXDATE` line.
fn exception_dates(line: &ContentLine) -> Vec<Result<DateValue, String>> {
    line.value
        .split(',')
        .filter(|part| !part.trim().is_empty())
        .map(|part| {
            DateValue::parse(
                part.trim(),
                line.param_value("VALUE"),
                line.param_value("TZID"),
            )
        })
        .collect()
}

fn parse_period(value: &str, tzid: Option<&str>) -> Result<RecurrenceDate, String> {
    let (start, end) = value
        .split_once('/')
        .ok_or_else(|| format!("invalid period `{value}`"))?;
    let start = DateValue::parse(start, None, tzid)?;
    let end = if end.starts_with(['P', 'p', '+', '-']) {
        PeriodEnd::Duration(IcalDuration::parse(end)?)
    } else {
        PeriodEnd::End(DateValue::parse(end, None, tzid)?)
    };
    Ok(RecurrenceDate::Period { start, end })
}

fn project_alarm(
    document: &Document,
    component: &Component,
    diagnostics: &mut Vec<Diagnostic>,
) -> Alarm {
    let mut alarm = Alarm {
        action: None,
        trigger: None,
        description: None,
        acknowledged: false,
    };
    for (_, line) in component.property_lines(document) {
        match line.name.as_str() {
            "ACTION" => alarm.action = Some(line.value.trim().to_ascii_uppercase()),
            "DESCRIPTION" => alarm.description = Some(unescape_text(&line.value)),
            "ACKNOWLEDGED" => alarm.acknowledged = true,
            "TRIGGER" => {
                let absolute = line
                    .param_value("VALUE")
                    .is_some_and(|kind| kind.eq_ignore_ascii_case("DATE-TIME"));
                let parsed = if absolute {
                    DateValue::from_line(line).map(|at| Trigger::Absolute { at })
                } else {
                    IcalDuration::parse(&line.value).map(|offset| Trigger::Relative {
                        offset,
                        related_to_end: line
                            .param_value("RELATED")
                            .is_some_and(|related| related.eq_ignore_ascii_case("END")),
                    })
                };
                match parsed {
                    Ok(trigger) => alarm.trigger = Some(trigger),
                    Err(message) => diagnostics.push(Diagnostic {
                        line: line.line,
                        message,
                    }),
                }
            }
            _ => {}
        }
    }
    alarm
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEED: &str = "BEGIN:VCALENDAR\r
VERSION:2.0\r
PRODID:-//Example//Feed//EN\r
X-WR-CALNAME:Holidays\\, Bavaria\r
BEGIN:VTIMEZONE\r
TZID:Europe/Berlin\r
BEGIN:STANDARD\r
DTSTART:19701025T030000\r
TZOFFSETFROM:+0200\r
TZOFFSETTO:+0100\r
END:STANDARD\r
END:VTIMEZONE\r
BEGIN:VEVENT\r
UID:weekly@example.com\r
DTSTART;TZID=Europe/Berlin:20261201T090000\r
DURATION:PT1H30M\r
RRULE:FREQ=WEEKLY;BYDAY=TU\r
EXDATE;TZID=Europe/Berlin:20261208T090000,20261215T090000\r
RDATE;VALUE=PERIOD:20261224T100000Z/PT2H\r
SUMMARY:Standup\r
ORGANIZER;CN=Boss:mailto:boss@example.com\r
ATTENDEE;CN=Jane;PARTSTAT=accepted:mailto:jane@example.com\r
CATEGORIES:Work,Daily\\, short\r
BEGIN:VALARM\r
ACTION:DISPLAY\r
TRIGGER;RELATED=END:-PT15M\r
END:VALARM\r
END:VEVENT\r
BEGIN:VEVENT\r
UID:weekly@example.com\r
RECURRENCE-ID;TZID=Europe/Berlin;RANGE=THISANDFUTURE:20261222T090000\r
DTSTART;TZID=Europe/Berlin:20261222T100000\r
DTEND;TZID=Europe/Berlin:20261222T110000\r
SUMMARY:Standup (moved)\r
END:VEVENT\r
BEGIN:VEVENT\r
UID:holiday@example.com\r
DTSTART;VALUE=DATE:20261225\r
DTEND;VALUE=DATE:20261226\r
SUMMARY:Christmas\r
END:VEVENT\r
BEGIN:VTODO\r
UID:todo@example.com\r
END:VTODO\r
END:VCALENDAR\r
";

    #[test]
    fn acknowledged_alarms_are_marked() {
        let text = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:a\r\nDTSTART:20261201T090000Z\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT5M\r\nACKNOWLEDGED:20261201T085600Z\r\nEND:VALARM\r\nBEGIN:VALARM\r\nACTION:AUDIO\r\nTRIGGER;VALUE=DATE-TIME:20261201T080000Z\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let (calendar, _) = project(&Document::parse(text));
        let alarms = &calendar.events[0].alarms;
        assert!(alarms[0].acknowledged);
        assert!(!alarms[1].acknowledged);
        assert!(matches!(
            alarms[1].trigger,
            Some(Trigger::Absolute {
                at: DateValue::Utc(_)
            })
        ));
    }

    #[test]
    fn projects_events_overrides_and_alarms() {
        let document = Document::parse(FEED);
        let (calendar, _) = project(&document);
        assert!(
            calendar.diagnostics.is_empty(),
            "{:?}",
            calendar.diagnostics
        );
        assert_eq!(calendar.name.as_deref(), Some("Holidays, Bavaria"));
        assert_eq!(calendar.timezones, ["Europe/Berlin"]);
        assert!(calendar.other_components.is_empty());
        assert_eq!(calendar.todos.len(), 1);
        assert_eq!(calendar.events.len(), 3);

        let master = &calendar.events[0];
        assert_eq!(master.rrule, ["FREQ=WEEKLY;BYDAY=TU"]);
        assert_eq!(master.exdate.len(), 2);
        assert_eq!(master.duration.unwrap().signed_seconds(), 5400);
        assert!(master.has_scheduling());
        assert_eq!(
            master.attendees[0].participation.as_deref(),
            Some("ACCEPTED")
        );
        assert_eq!(master.categories, ["Work", "Daily, short"]);
        assert!(matches!(
            &master.rdate[0],
            RecurrenceDate::Period { end: PeriodEnd::Duration(duration), .. } if duration.hours == 2
        ));
        assert_eq!(
            master.alarms[0].trigger,
            Some(Trigger::Relative {
                offset: IcalDuration::parse("-PT15M").unwrap(),
                related_to_end: true
            })
        );
        assert_eq!(master.start.as_ref().unwrap().tzid(), Some("Europe/Berlin"));

        let moved = &calendar.events[1];
        assert!(moved.this_and_future);
        assert_eq!(
            moved.recurrence_id.as_ref().unwrap().to_string(),
            "2026-12-22T09:00:00[Europe/Berlin]"
        );

        let holiday = &calendar.events[2];
        assert!(holiday.start.as_ref().unwrap().is_date());
    }

    #[test]
    fn date_values_in_all_forms() {
        assert_eq!(
            DateValue::parse("20261225", None, None)
                .unwrap()
                .to_string(),
            "2026-12-25"
        );
        assert_eq!(
            DateValue::parse("20261225T080000Z", None, Some("Ignored/Zone"))
                .unwrap()
                .to_string(),
            "2026-12-25T08:00:00Z"
        );
        assert!(matches!(
            DateValue::parse("20261225T080000", None, None).unwrap(),
            DateValue::Floating(_)
        ));
        assert!(DateValue::parse("20261332", None, None).is_err());
        assert!(DateValue::parse("2026122", Some("DATE"), None).is_err());
        // Leap seconds clamp to :59.
        assert_eq!(
            DateValue::parse("20161231T235960Z", None, None)
                .unwrap()
                .to_string(),
            "2016-12-31T23:59:59Z"
        );
        // Some producers write `TZID=/mozilla.org/...`-style leading slashes.
        assert_eq!(
            DateValue::parse("20261225T080000", None, Some("/Europe/Berlin"))
                .unwrap()
                .tzid(),
            Some("Europe/Berlin")
        );
    }

    #[test]
    fn durations_parse_and_display() {
        for (text, days, seconds) in [
            ("P1W", 7, 0),
            ("-P2DT3H", -2, -10800),
            ("PT45M30S", 0, 2730),
            ("+P1D", 1, 0),
        ] {
            let duration = IcalDuration::parse(text).unwrap();
            assert_eq!(duration.signed_days(), days, "{text}");
            assert_eq!(duration.signed_seconds(), seconds, "{text}");
        }
        assert_eq!(
            IcalDuration::parse("-P2DT3H").unwrap().to_string(),
            "-P2DT3H"
        );
        for invalid in ["", "P", "PT", "P1H", "PT1D", "1D", "P1.5D", "PT5"] {
            assert!(IcalDuration::parse(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn structural_problems_become_diagnostics() {
        let document = Document::parse(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nDTSTART:2026BAD\r\nEND:VTODO\r\nEND:VCALENDAR\r\nSUMMARY:stray\r\n",
        );
        let (calendar, _) = project(&document);
        let messages: Vec<_> = calendar
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.as_str())
            .collect();
        assert!(messages.iter().any(|m| m.contains("END:VTODO")));
        assert!(messages.iter().any(|m| m.contains("never closed")));
        assert!(messages.iter().any(|m| m.contains("invalid date")));
        assert!(messages.iter().any(|m| m.contains("no UID")));
        assert!(messages.iter().any(|m| m.contains("outside any component")));
        assert_eq!(calendar.events.len(), 1);
    }

    #[test]
    fn serializes_to_json() {
        let document = Document::parse(FEED);
        let (calendar, _) = project(&document);
        let json = serde_json::to_value(&calendar).unwrap();
        assert_eq!(json["events"][2]["start"]["kind"], "date");
        assert_eq!(json["events"][0]["start"]["tzid"], "Europe/Berlin");
        assert_eq!(json["events"][0]["duration"], "PT1H30M");
        assert_eq!(json["events"][0]["rdate"][0]["kind"], "period");
    }
}
