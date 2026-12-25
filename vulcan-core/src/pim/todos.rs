//! The instances of each to-do (`VTODO`) of a task list, through the same
//! recurrence engine as events.
//!
//! A to-do recurs from its `DTSTART` (RFC 5545 §3.8.5.3). Many clients write
//! recurring to-dos with only a `DUE`, so without `DTSTART` the set is
//! anchored on `DUE`; a `DTSTART` whose value type (date or date-time)
//! differs from `DUE`'s is ignored with a diagnostic, since the two cannot
//! share one time line. Each instance's due time keeps the master's distance
//! from its start. Overrides (`RECURRENCE-ID`) replace the instance they
//! name as for events, which is how clients that complete one occurrence at a
//! time record it.

use jiff::Timestamp;
use serde::Serialize;

use super::contentline::Diagnostic;
use super::ical::{Calendar, Todo};
use super::occurrences::{occurrences, Occurrence, OccurrenceTime, Window};
use super::tz::ZoneResolver;

/// One instance of a to-do: the to-do itself, or one occurrence of a
/// recurring one.
#[derive(Debug, Clone, Serialize)]
pub struct TaskInstance {
    pub uid: Option<String>,
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `NEEDS-ACTION`, `IN-PROCESS`, `COMPLETED` or `CANCELLED`; `NEEDS-ACTION`
    /// when the to-do has none (`COMPLETED` if it has a completion time).
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    /// The parent task's UID (`RELATED-TO;RELTYPE=PARENT`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<OccurrenceTime>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due: Option<OccurrenceTime>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent_complete: Option<u8>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub recurring: bool,
    /// The instance's original start (its `RECURRENCE-ID`) in a recurring series.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recurrence_id: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub overridden: bool,
    /// Index of the to-do this instance's data came from, in [`Calendar::todos`].
    #[serde(skip)]
    pub todo: usize,
    /// The due instant, else the start instant: what sorting and windows use.
    #[serde(skip)]
    pub at: Option<Timestamp>,
}

impl TaskInstance {
    /// Neither completed nor cancelled.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.status != "COMPLETED" && self.status != "CANCELLED"
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct TaskInstances {
    pub tasks: Vec<TaskInstance>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<Diagnostic>,
}

/// Where an instance's due time comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Due {
    None,
    /// The occurrence's start: anchored on `DUE` (`with_start` false), or
    /// due the day it starts.
    Start {
        with_start: bool,
    },
    /// The occurrence's end: anchored on `DTSTART`, ending at `DUE`.
    End,
}

/// The engine's view of each to-do, in [`Calendar::todos`] order, and where
/// each one's due time comes from.
fn as_events(calendar: &Calendar, diagnostics: &mut Vec<Diagnostic>) -> (Calendar, Vec<Due>) {
    let mut dues = Vec::with_capacity(calendar.todos.len());
    let events = calendar
        .todos
        .iter()
        .map(|todo| {
            let mut event = todo.common.clone();
            event.end = None;
            event.status = Some(status(todo));
            let due = match (&event.start, &todo.due) {
                (None, None) => Due::None,
                (Some(_), None) => {
                    event.duration = None;
                    Due::None
                }
                (None, Some(due)) => {
                    event.start = Some(due.clone());
                    event.duration = None;
                    Due::Start { with_start: false }
                }
                (Some(start), Some(due)) if start.is_date() != due.is_date() => {
                    diagnostics.push(Diagnostic {
                        line: todo.common.line,
                        message: "VTODO's DTSTART and DUE differ in value type; DTSTART is ignored"
                            .to_string(),
                    });
                    event.start = Some(due.clone());
                    event.duration = None;
                    Due::Start { with_start: false }
                }
                (Some(start), Some(due)) if start.is_date() && start == due => {
                    Due::Start { with_start: true }
                }
                (Some(_), Some(due)) => {
                    event.end = Some(due.clone());
                    event.duration = None;
                    Due::End
                }
            };
            dues.push(due);
            event
        })
        .collect();
    let engine = Calendar {
        events,
        todos: Vec::new(),
        ..calendar.clone()
    };
    (engine, dues)
}

fn status(todo: &Todo) -> String {
    todo.common.status.clone().unwrap_or_else(|| {
        if todo.is_completed() {
            "COMPLETED".to_string()
        } else {
            "NEEDS-ACTION".to_string()
        }
    })
}

fn instance(todo: &Todo, index: usize, occurrence: &Occurrence, due: Due) -> TaskInstance {
    let (start, due_time, at) = match due {
        Due::None => (Some(occurrence.start.clone()), None, occurrence.span.0),
        Due::Start { with_start } => (
            with_start.then(|| occurrence.start.clone()),
            Some(occurrence.start.clone()),
            occurrence.span.0,
        ),
        Due::End => (
            Some(occurrence.start.clone()),
            Some(occurrence.end.clone()),
            occurrence.span.1,
        ),
    };
    TaskInstance {
        uid: todo.common.uid.clone(),
        summary: occurrence.summary.clone(),
        description: todo.common.description.clone(),
        status: occurrence
            .status
            .clone()
            .unwrap_or_else(|| "NEEDS-ACTION".to_string()),
        priority: todo.priority,
        categories: todo.common.categories.clone(),
        parent: todo.parent().map(str::to_string),
        start,
        due: due_time,
        completed: todo.completed.as_ref().map(ToString::to_string),
        percent_complete: todo.percent_complete,
        recurring: occurrence.recurrence_id.is_some(),
        recurrence_id: occurrence.recurrence_id.clone(),
        overridden: occurrence.overridden,
        todo: index,
        at: Some(at),
    }
}

fn undated(todo: &Todo, index: usize) -> TaskInstance {
    TaskInstance {
        uid: todo.common.uid.clone(),
        summary: todo.common.summary.clone(),
        description: todo.common.description.clone(),
        status: status(todo),
        priority: todo.priority,
        categories: todo.common.categories.clone(),
        parent: todo.parent().map(str::to_string),
        start: None,
        due: None,
        completed: todo.completed.as_ref().map(ToString::to_string),
        percent_complete: todo.percent_complete,
        recurring: false,
        recurrence_id: None,
        overridden: false,
        todo: index,
        at: None,
    }
}

/// Every instance of a dated to-do in `window` (one whose span overlaps it),
/// in time order. Undated to-dos have no instances.
#[must_use]
pub fn task_instances(calendar: &Calendar, zones: &ZoneResolver, window: &Window) -> TaskInstances {
    let mut result = TaskInstances::default();
    let (engine, dues) = as_events(calendar, &mut result.diagnostics);
    let expanded = occurrences(&engine, zones, window);
    result.diagnostics.extend(expanded.diagnostics);
    result.tasks = expanded
        .occurrences
        .iter()
        .map(|occurrence| {
            let index = occurrence.event;
            instance(&calendar.todos[index], index, occurrence, dues[index])
        })
        .collect();
    sort(&mut result.tasks);
    result
}

/// Each to-do's current state, once per series: a single to-do as it is
/// (undated ones included), and a recurring one as its earliest open
/// instance up to `window.to` (searching from `window.from`), else its last
/// instance there.
#[must_use]
pub fn current_tasks(calendar: &Calendar, zones: &ZoneResolver, window: &Window) -> TaskInstances {
    let mut result = TaskInstances::default();
    let (engine, dues) = as_events(calendar, &mut result.diagnostics);
    let expanded = occurrences(&engine, zones, window);
    result.diagnostics.extend(expanded.diagnostics);
    let mut series: std::collections::BTreeMap<String, Vec<TaskInstance>> =
        std::collections::BTreeMap::new();
    let mut expanded_todos = vec![false; calendar.todos.len()];
    for occurrence in &expanded.occurrences {
        let index = occurrence.event;
        expanded_todos[index] = true;
        let row = instance(&calendar.todos[index], index, occurrence, dues[index]);
        let key = row.uid.clone().unwrap_or_else(|| format!("#{index}"));
        series.entry(key).or_default().push(row);
    }
    for mut rows in series.into_values() {
        sort(&mut rows);
        let pick = rows
            .iter()
            .position(TaskInstance::is_open)
            .unwrap_or(rows.len() - 1);
        result.tasks.push(rows.swap_remove(pick));
    }
    for (index, todo) in calendar.todos.iter().enumerate() {
        let dated = todo.common.start.is_some() || todo.due.is_some();
        // Undated to-dos, and dated ones of a single instance outside the
        // window (an old completed task, a far-off one) still exist.
        if !expanded_todos[index]
            && todo.common.recurrence_id.is_none()
            && (!dated || !todo.common.is_recurring())
        {
            let mut row = undated(todo, index);
            if dated {
                // Expand it alone in an unbounded window for its times.
                let unbounded = Window {
                    from: Timestamp::from_second(-2_208_988_800).unwrap_or(Timestamp::UNIX_EPOCH),
                    to: Timestamp::from_second(7_258_118_400).unwrap_or(Timestamp::MAX),
                    zone: window.zone.clone(),
                    series_limit: 1,
                };
                let single = Calendar {
                    events: vec![engine.events[index].clone()],
                    ..engine.clone()
                };
                if let Some(occurrence) =
                    occurrences(&single, zones, &unbounded).occurrences.first()
                {
                    let mut occurrence = occurrence.clone();
                    occurrence.event = index;
                    row = instance(todo, index, &occurrence, dues[index]);
                }
            }
            result.tasks.push(row);
        }
    }
    sort(&mut result.tasks);
    result
}

/// Marks the to-do `uid` of an iCalendar object completed at `now`:
/// `STATUS:COMPLETED`, `COMPLETED`, `PERCENT-COMPLETE:100`, and fresh
/// `DTSTAMP` and `LAST-MODIFIED`, replacing the lines it has and adding the
/// others before its `END:VTODO`. Every other byte is kept.
///
/// Refuses a recurring to-do (`RRULE`, `RDATE` or an override), which RFC
/// 5545 completes by advancing to the next occurrence instead.
pub fn complete_todo(text: &str, uid: &str, now: Timestamp) -> Result<String, String> {
    use super::contentline::{ContentLine, Document, Edit};
    let document = Document::parse(text);
    let lines = document.lines();
    let mut depth = 0_usize;
    let mut start = None;
    let mut found = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        match line.name.as_str() {
            "BEGIN" => {
                depth += 1;
                if depth == 2 && line.value.trim().eq_ignore_ascii_case("VTODO") {
                    start = Some(index);
                }
            }
            "END" => {
                if let Some(begin) = start.filter(|_| depth == 2) {
                    let own = &lines[begin..index];
                    let ours = own
                        .iter()
                        .any(|line| line.name == "UID" && line.value.trim() == uid);
                    if ours {
                        found.push((begin, index));
                    }
                    start = None;
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    let (begin, end) = match found.as_slice() {
        [] => return Err(format!("the object has no to-do with UID `{uid}`")),
        [one] => *one,
        _ => return Err(format!("to-do `{uid}` recurs (it has overrides)")),
    };
    let component = &lines[begin..end];
    if component
        .iter()
        .any(|line| matches!(line.name.as_str(), "RRULE" | "RDATE" | "RECURRENCE-ID"))
    {
        return Err(format!("to-do `{uid}` recurs"));
    }
    let stamp = now.strftime("%Y%m%dT%H%M%SZ").to_string();
    let wanted = [
        ("STATUS", "COMPLETED".to_string()),
        ("COMPLETED", stamp.clone()),
        ("PERCENT-COMPLETE", "100".to_string()),
        ("DTSTAMP", stamp.clone()),
        ("LAST-MODIFIED", stamp),
    ];
    let mut edits = Vec::new();
    for (name, value) in wanted {
        let existing = component
            .iter()
            .position(|line| line.name == name)
            .map(|offset| begin + offset);
        let line = ContentLine::new(name, value);
        edits.push(match existing {
            Some(index) => Edit::Replace(index, line),
            None => Edit::InsertBefore(end, line),
        });
    }
    Ok(document.apply(&edits))
}

/// Dated instances first, by time; then undated ones by summary.
fn sort(tasks: &mut [TaskInstance]) {
    tasks.sort_by(|left, right| match (left.at, right.at) {
        (Some(a), Some(b)) => a.cmp(&b).then_with(|| left.summary.cmp(&right.summary)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => left.summary.cmp(&right.summary),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pim::contentline::Document;
    use crate::pim::ical::project;
    use jiff::tz::TimeZone;

    #[test]
    fn completing_a_todo_changes_only_its_status_lines() {
        let text = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:milk\r\nDTSTAMP:20261201T000000Z\r\nSUMMARY:Milk\r\nSTATUS:NEEDS-ACTION\r\nX-APPLE-SORT-ORDER:12\r\nEND:VTODO\r\nBEGIN:VTODO\r\nUID:eggs\r\nSUMMARY:Eggs\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let now: Timestamp = "2026-12-25T10:30:00Z".parse().unwrap();
        let done = complete_todo(text, "milk", now).unwrap();
        assert_eq!(
            done,
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:milk\r\nDTSTAMP:20261225T103000Z\r\nSUMMARY:Milk\r\nSTATUS:COMPLETED\r\nX-APPLE-SORT-ORDER:12\r\nCOMPLETED:20261225T103000Z\r\nPERCENT-COMPLETE:100\r\nLAST-MODIFIED:20261225T103000Z\r\nEND:VTODO\r\nBEGIN:VTODO\r\nUID:eggs\r\nSUMMARY:Eggs\r\nEND:VTODO\r\nEND:VCALENDAR\r\n"
        );
        let (calendar, _) = project(&Document::parse(done.as_str()));
        assert!(calendar.todos[0].is_completed());
        assert!(!calendar.todos[1].is_completed());

        assert!(complete_todo(text, "bread", now).is_err());
        let recurring = text.replace("SUMMARY:Milk", "SUMMARY:Milk\r\nRRULE:FREQ=WEEKLY");
        assert!(complete_todo(&recurring, "milk", now)
            .unwrap_err()
            .contains("recurs"));
    }

    const LIST: &str = "BEGIN:VCALENDAR\r
VERSION:2.0\r
BEGIN:VTODO\r
UID:milk\r
SUMMARY:Milk\r
CATEGORIES:Shopping\r
PRIORITY:1\r
END:VTODO\r
BEGIN:VTODO\r
UID:report\r
SUMMARY:Report\r
DTSTART:20261201T090000Z\r
DUE:20261203T170000Z\r
RELATED-TO:project\r
END:VTODO\r
BEGIN:VTODO\r
UID:bins\r
SUMMARY:Bins\r
DUE;VALUE=DATE:20261202\r
RRULE:FREQ=WEEKLY;COUNT=4\r
END:VTODO\r
BEGIN:VTODO\r
UID:bins\r
RECURRENCE-ID;VALUE=DATE:20261202\r
DUE;VALUE=DATE:20261202\r
SUMMARY:Bins\r
STATUS:COMPLETED\r
COMPLETED:20261202T080000Z\r
END:VTODO\r
BEGIN:VTODO\r
UID:old\r
SUMMARY:Old\r
DUE;VALUE=DATE:20250101\r
STATUS:COMPLETED\r
END:VTODO\r
END:VCALENDAR\r
";

    fn window(from: &str, to: &str) -> Window {
        Window {
            from: from.parse().unwrap(),
            to: to.parse().unwrap(),
            zone: TimeZone::UTC,
            series_limit: 1000,
        }
    }

    fn calendar() -> (Calendar, ZoneResolver) {
        let document = Document::parse(LIST);
        let (calendar, roots) = project(&document);
        assert!(
            calendar.diagnostics.is_empty(),
            "{:?}",
            calendar.diagnostics
        );
        let (zones, _) = ZoneResolver::from_calendar(&document, &roots);
        (calendar, zones)
    }

    fn value(time: Option<&OccurrenceTime>) -> String {
        serde_json::to_value(time).unwrap()["value"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    #[test]
    fn todos_are_projected_with_their_task_fields() {
        let (calendar, _) = calendar();
        assert_eq!(calendar.todos.len(), 5);
        let report = &calendar.todos[1];
        assert_eq!(report.parent(), Some("project"));
        assert_eq!(report.related_to[0].kind, "PARENT");
        assert_eq!(calendar.todos[0].priority, Some(1));
        assert!(calendar.todos[3].is_completed());
        assert!(calendar.events.is_empty());
    }

    #[test]
    fn instances_expand_recurring_todos_from_due_and_keep_overrides() {
        let (calendar, zones) = calendar();
        let found = task_instances(
            &calendar,
            &zones,
            &window("2026-12-01T00:00:00Z", "2026-12-17T00:00:00Z"),
        );
        let rows: Vec<(String, String, String)> = found
            .tasks
            .iter()
            .map(|task| {
                (
                    task.summary.clone().unwrap_or_default(),
                    value(task.due.as_ref()),
                    task.status.clone(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("Bins".into(), "2026-12-02".into(), "COMPLETED".into()),
                (
                    "Report".into(),
                    "2026-12-03T17:00:00Z".into(),
                    "NEEDS-ACTION".into()
                ),
                ("Bins".into(), "2026-12-09".into(), "NEEDS-ACTION".into()),
                ("Bins".into(), "2026-12-16".into(), "NEEDS-ACTION".into()),
            ]
        );
        assert!(found.tasks[0].overridden);
        assert!(found.tasks[2].recurring);
        assert!(found.tasks[2].start.is_none());
        assert_eq!(value(found.tasks[1].start.as_ref()), "2026-12-01T09:00:00Z");
    }

    #[test]
    fn current_tasks_list_each_series_once_at_its_first_open_instance() {
        let (calendar, zones) = calendar();
        let found = current_tasks(
            &calendar,
            &zones,
            &window("1970-01-01T00:00:00Z", "2027-12-01T00:00:00Z"),
        );
        let rows: Vec<(String, String)> = found
            .tasks
            .iter()
            .map(|task| {
                (
                    task.summary.clone().unwrap_or_default(),
                    value(task.due.as_ref()),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("Old".into(), "2025-01-01".into()),
                ("Report".into(), "2026-12-03T17:00:00Z".into()),
                ("Bins".into(), "2026-12-09".into()),
                ("Milk".into(), String::new()),
            ]
        );
        assert!(!found.tasks[0].is_open());
    }

    #[test]
    fn single_todos_outside_the_window_keep_their_times() {
        let (calendar, zones) = calendar();
        let found = current_tasks(
            &calendar,
            &zones,
            &window("2026-12-01T00:00:00Z", "2026-12-05T00:00:00Z"),
        );
        let old = found
            .tasks
            .iter()
            .find(|task| task.uid.as_deref() == Some("old"))
            .unwrap();
        assert_eq!(value(old.due.as_ref()), "2025-01-01");
    }

    #[test]
    fn mismatched_start_and_due_anchor_on_due_with_a_diagnostic() {
        let text = "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:x\r\nDTSTART;VALUE=DATE:20261201\r\nDUE:20261203T100000Z\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let document = Document::parse(text);
        let (calendar, roots) = project(&document);
        let (zones, _) = ZoneResolver::from_calendar(&document, &roots);
        let found = task_instances(
            &calendar,
            &zones,
            &window("2026-12-01T00:00:00Z", "2026-12-05T00:00:00Z"),
        );
        assert_eq!(found.diagnostics.len(), 1);
        assert_eq!(value(found.tasks[0].due.as_ref()), "2026-12-03T10:00:00Z");
    }

    #[test]
    fn same_day_start_and_due_dates_are_due_that_day() {
        let text = "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:x\r\nDTSTART;VALUE=DATE:20261201\r\nDUE;VALUE=DATE:20261201\r\nRRULE:FREQ=DAILY;COUNT=2\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let document = Document::parse(text);
        let (calendar, roots) = project(&document);
        let (zones, _) = ZoneResolver::from_calendar(&document, &roots);
        let found = task_instances(
            &calendar,
            &zones,
            &window("2026-12-01T00:00:00Z", "2026-12-05T00:00:00Z"),
        );
        let dues: Vec<String> = found.tasks.iter().map(|t| value(t.due.as_ref())).collect();
        assert_eq!(dues, ["2026-12-01", "2026-12-02"]);
        assert_eq!(value(found.tasks[1].start.as_ref()), "2026-12-02");
    }
}
