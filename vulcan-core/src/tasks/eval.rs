use std::cmp::Ordering;
use std::collections::HashMap;
use std::hash::BuildHasher;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::dates::{iso_day, TasksDateExpr};
use crate::config::load_vault_config;
use crate::expression::eval::compare_values;
use crate::file_metadata::FileMetadataResolver;
use crate::paths::VaultPaths;
use crate::permissions::PermissionFilter;
use crate::properties::{load_task_note_index, NoteIndexReadScope, NoteRecord};

use super::priority::TasksPriorities;
use super::{
    parse_tasks_query, TasksDateRelation, TasksError, TasksFilter, TasksQuery, TasksQueryCommand,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TasksQueryResult {
    pub tasks: Vec<Value>,
    pub groups: Vec<TasksQueryGroup>,
    pub result_count: usize,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub hidden_fields: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub shown_fields: Vec<String>,
    pub short_mode: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<TasksQuery>,
    /// The note plan that loaded the tasks, reported with the Tasks
    /// `explain` instruction (QRY.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_plan: Option<crate::plan::QueryPlanExplain>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TasksQueryGroup {
    pub field: String,
    pub key: Value,
    pub tasks: Vec<Value>,
}

#[derive(Debug, Clone)]
pub(crate) struct TaskRow {
    task: Map<String, Value>,
    path: String,
    line: i64,
}

impl TaskRow {
    fn value(&self) -> Value {
        Value::Object(self.task.clone())
    }

    fn field(&self, field: &str) -> &Value {
        static NULL: Value = Value::Null;
        let key = match field {
            "source" => "taskSource",
            // The Tasks plugin calls a task's text its description, as the
            // `description includes` filter does.
            "description" => "text",
            "status.name" => "statusName",
            "status.type" => "statusType",
            "status.next" | "status.nextSymbol" => "statusNext",
            // The Tasks plugin's done date; the index stores it as
            // `completion` for inline and file tasks alike.
            "done" => "completion",
            other => other,
        };
        self.task.get(key).unwrap_or(&NULL)
    }
}

pub fn evaluate_tasks_query(
    paths: &VaultPaths,
    source: &str,
) -> Result<TasksQueryResult, TasksError> {
    evaluate_tasks_query_with_filter(paths, source, None)
}

pub fn evaluate_tasks_query_with_filter(
    paths: &VaultPaths,
    source: &str,
    filter: Option<&PermissionFilter>,
) -> Result<TasksQueryResult, TasksError> {
    let query = parse_tasks_query(source).map_err(TasksError::Parse)?;
    evaluate_parsed_tasks_query_with_filter(paths, &query, filter)
}

pub fn evaluate_parsed_tasks_query(
    paths: &VaultPaths,
    query: &TasksQuery,
) -> Result<TasksQueryResult, TasksError> {
    evaluate_parsed_tasks_query_with_filter(paths, query, None)
}

pub fn evaluate_parsed_tasks_query_with_filter(
    paths: &VaultPaths,
    query: &TasksQuery,
    filter: Option<&PermissionFilter>,
) -> Result<TasksQueryResult, TasksError> {
    let priorities = TasksPriorities::from_config(&load_vault_config(paths).config.tasknotes);
    priorities.validate(query).map_err(TasksError::Message)?;
    let note_index = load_task_note_index(paths, NoteIndexReadScope::Filter(filter))?;
    evaluate_parsed_tasks_query_with_note_index(query, &note_index, &priorities)
}

/// Evaluate against an already authorized note universe, reusing its policy
/// decisions for task selection and any subsequent expression evaluation.
///
/// `priorities` are the vault's priority levels
/// ([`TasksPriorities::from_config`]) that `priority is` filters rank by.
pub fn evaluate_tasks_query_with_note_index(
    source: &str,
    note_index: &HashMap<String, NoteRecord, impl BuildHasher>,
    priorities: &TasksPriorities,
) -> Result<TasksQueryResult, TasksError> {
    let query = parse_tasks_query(source).map_err(TasksError::Parse)?;
    evaluate_parsed_tasks_query_with_note_index(&query, note_index, priorities)
}

pub(crate) fn evaluate_parsed_tasks_query_with_note_index(
    query: &TasksQuery,
    note_index: &HashMap<String, NoteRecord, impl BuildHasher>,
    priorities: &TasksPriorities,
) -> Result<TasksQueryResult, TasksError> {
    priorities.validate(query).map_err(TasksError::Message)?;
    Ok(TaskRowIndex::from_note_index(note_index).evaluate_parsed(query, priorities))
}

#[must_use]
pub fn shape_tasks_query_result(tasks: Vec<Value>, query: &TasksQuery) -> TasksQueryResult {
    let rows = task_rows_from_values(tasks);
    let completion_by_id = task_completion_by_id(&rows);
    build_tasks_query_result(
        rows.iter().collect(),
        &completion_by_id,
        query,
        false,
        &local_today,
        &TasksPriorities::default(),
    )
}

/// A vault's task rows, built once from its note index so that a host can
/// answer many Tasks queries without rebuilding them: each query filters,
/// sorts, and limits borrowed rows and copies only the tasks it returns.
pub struct TaskRowIndex {
    /// Each note's rows, in path order; shared with the notes' records.
    rows: Vec<Arc<Vec<TaskRow>>>,
    completion_by_id: HashMap<String, bool>,
}

impl TaskRowIndex {
    #[must_use]
    pub fn from_note_index(note_index: &HashMap<String, NoteRecord, impl BuildHasher>) -> Self {
        Self::from_notes(note_index.values())
    }

    /// The rows of `notes`' tasks; notes without tasks are skipped.
    #[must_use]
    pub fn from_notes<'n>(notes: impl IntoIterator<Item = &'n NoteRecord>) -> Self {
        let rows = task_rows(notes);
        let completion_by_id = task_completion_by_id(rows.iter().flat_map(|rows| rows.iter()));
        Self {
            rows,
            completion_by_id,
        }
    }

    /// How many tasks the index holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.rows.iter().map(|rows| rows.len()).sum()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.iter().all(|rows| rows.is_empty())
    }

    /// Evaluate the Tasks query `source` over the indexed rows, as
    /// [`evaluate_tasks_query_with_note_index`] would over the note index.
    pub fn evaluate(
        &self,
        source: &str,
        priorities: &TasksPriorities,
    ) -> Result<TasksQueryResult, TasksError> {
        let query = parse_tasks_query(source).map_err(TasksError::Parse)?;
        priorities.validate(&query).map_err(TasksError::Message)?;
        Ok(self.evaluate_parsed(&query, priorities))
    }

    fn evaluate_parsed(
        &self,
        query: &TasksQuery,
        priorities: &TasksPriorities,
    ) -> TasksQueryResult {
        build_tasks_query_result(
            self.rows.iter().flat_map(|rows| rows.iter()).collect(),
            &self.completion_by_id,
            query,
            true,
            &local_today,
            priorities,
        )
    }
}

fn task_rows<'n>(notes: impl IntoIterator<Item = &'n NoteRecord>) -> Vec<Arc<Vec<TaskRow>>> {
    // Only notes with tasks yield rows; an index also holds every other
    // note of the vault, which cloning cost more than reading the tasks.
    let mut notes = notes
        .into_iter()
        .filter(|note| !note.tasks.is_empty())
        .collect::<Vec<_>>();
    notes.sort_by(|left, right| left.document_path.cmp(&right.document_path));
    // A note's rows are kept with its record, so a host's retained notes
    // build them once.
    notes
        .into_iter()
        .map(|note| crate::properties::NoteDerived::task_rows(note, || note_task_rows(note)))
        .collect()
}

/// One note's rows, in line order.
fn note_task_rows(note: &NoteRecord) -> Vec<TaskRow> {
    let tasks = FileMetadataResolver::tasks(note);
    let mut rows = Vec::new();
    for (task_record, task_value) in note.tasks.iter().zip(tasks.iter()) {
        let Value::Object(task) = task_value else {
            continue;
        };
        let mut task = task.clone();
        if let Some(heading) = &task_record.section_heading {
            task.insert("heading".to_string(), Value::String(heading.clone()));
        }
        rows.push(TaskRow {
            task,
            path: note.document_path.clone(),
            line: task_record.line_number,
        });
    }
    rows.sort_by_key(|row| row.line);
    rows
}

fn task_rows_from_values(tasks: Vec<Value>) -> Vec<TaskRow> {
    let mut rows = Vec::new();

    for task in tasks {
        let Value::Object(task) = task else {
            continue;
        };
        let path = task
            .get("path")
            .and_then(Value::as_str)
            .map_or_else(String::new, ToOwned::to_owned);
        let line = task.get("line").and_then(Value::as_i64).unwrap_or_default();
        rows.push(TaskRow { task, path, line });
    }

    rows.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then_with(|| left.line.cmp(&right.line))
    });
    rows
}

fn build_tasks_query_result(
    mut rows: Vec<&TaskRow>,
    completion_by_id: &HashMap<String, bool>,
    query: &TasksQuery,
    apply_filters: bool,
    today: &dyn Fn() -> i64,
    priorities: &TasksPriorities,
) -> TasksQueryResult {
    let mut hidden_fields = Vec::new();
    let mut shown_fields = Vec::new();
    let mut short_mode = false;
    let mut group_field: Option<(String, bool)> = None;
    let mut limit_groups = None;
    let mut explain = false;

    let context = FilterContext {
        completion_by_id,
        priorities,
        dates: if apply_filters {
            resolve_filter_dates(query, today)
        } else {
            HashMap::new()
        },
    };
    for command in &query.commands {
        match command {
            TasksQueryCommand::Filter { filter } if apply_filters => {
                rows.retain(|row| task_matches_filter(row, filter, &context));
            }
            TasksQueryCommand::Filter { .. } => {}
            TasksQueryCommand::Sort { field, reverse } => {
                rows.sort_by(|left, right| compare_task_rows(left, right, field, *reverse));
            }
            TasksQueryCommand::Group { field, reverse } => {
                group_field = Some((field.clone(), *reverse));
            }
            TasksQueryCommand::Limit { value } => rows.truncate(*value),
            TasksQueryCommand::LimitGroups { value } => limit_groups = Some(*value),
            TasksQueryCommand::Hide { field } => hidden_fields.push(field.clone()),
            TasksQueryCommand::Show { field } => shown_fields.push(field.clone()),
            TasksQueryCommand::ShortMode => short_mode = true,
            TasksQueryCommand::Explain => explain = true,
        }
    }

    let groups = group_field
        .map_or_default(|(field, reverse)| build_groups(&rows, &field, reverse, limit_groups));
    let tasks = rows.into_iter().map(TaskRow::value).collect::<Vec<_>>();

    TasksQueryResult {
        result_count: tasks.len(),
        tasks,
        groups,
        hidden_fields,
        shown_fields,
        short_mode,
        plan: explain.then(|| query.clone()),
        note_plan: None,
    }
}

fn task_completion_by_id<'r>(rows: impl IntoIterator<Item = &'r TaskRow>) -> HashMap<String, bool> {
    let mut completion_by_id = HashMap::new();
    for row in rows {
        if let Some(id) = non_empty_string(row.field("id")) {
            completion_by_id.insert(id.to_string(), bool_field(row.field("completed")));
        }
    }
    completion_by_id
}

/// What filters need besides the row: task completion by ID for `is
/// blocked`, and each date filter's value resolved to an inclusive day range.
struct FilterContext<'a> {
    completion_by_id: &'a HashMap<String, bool>,
    priorities: &'a TasksPriorities,
    dates: HashMap<String, (i64, i64)>,
}

/// The day ranges of the query's date filters, resolved against today once
/// per query; today is read only when a filter has a date.
fn resolve_filter_dates(
    query: &TasksQuery,
    today: &dyn Fn() -> i64,
) -> HashMap<String, (i64, i64)> {
    fn collect<'a>(filter: &'a TasksFilter, values: &mut Vec<&'a str>) {
        match filter {
            TasksFilter::Date { value, .. } => values.push(value),
            TasksFilter::Not { filter } => collect(filter, values),
            TasksFilter::And { filters } | TasksFilter::Or { filters } => {
                for filter in filters {
                    collect(filter, values);
                }
            }
            _ => {}
        }
    }
    let mut values = Vec::new();
    for command in &query.commands {
        if let TasksQueryCommand::Filter { filter } = command {
            collect(filter, &mut values);
        }
    }
    if values.is_empty() {
        return HashMap::new();
    }
    let today = today();
    values
        .into_iter()
        .filter_map(|value| {
            // The parser accepted every value, so none fails here.
            let range = TasksDateExpr::parse(value).ok()?.resolve(today);
            Some((value.to_string(), range))
        })
        .collect()
}

/// Today on the device's local calendar, in days since 1970-01-01, as the
/// Tasks plugin counts relative dates from the local day.
fn local_today() -> i64 {
    crate::render_inputs::record_clock(crate::render_inputs::ClockRead::Date);
    crate::expression::value::DataviewTimeZone::System
        .localize_utc_ms(crate::current_utc_timestamp_ms())
        .div_euclid(86_400_000)
}

/// A task's date for one field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TaskDate {
    Missing,
    /// Present but naming no real day (`📅 2022-02-30`).
    Invalid,
    /// Days since 1970-01-01.
    Day(i64),
}

impl TaskDate {
    fn day(self) -> Option<i64> {
        match self {
            Self::Day(day) => Some(day),
            Self::Missing | Self::Invalid => None,
        }
    }
}

fn task_day(row: &TaskRow, name: &str) -> TaskDate {
    let value = row.field(name);
    let Some(text) = non_empty_string(value) else {
        return TaskDate::Missing;
    };
    // A date may carry a time after it, never other text.
    let separated = matches!(text.as_bytes().get(10), None | Some(b'T' | b' '));
    match text.get(..10).and_then(iso_day) {
        Some(day) if separated => TaskDate::Day(day),
        _ => TaskDate::Invalid,
    }
}

fn date_matches(
    row: &TaskRow,
    field: super::TasksDateField,
    relation: TasksDateRelation,
    (start, end): (i64, i64),
) -> bool {
    let in_relation = |day: i64| match relation {
        TasksDateRelation::Before => day < start,
        TasksDateRelation::After => day > end,
        TasksDateRelation::On => (start..=end).contains(&day),
        TasksDateRelation::OnOrBefore => day <= end,
        TasksDateRelation::OnOrAfter => day >= start,
    };
    match field {
        // Tasks without a start date match start date filters.
        super::TasksDateField::Start => match task_day(row, "start") {
            TaskDate::Missing => true,
            date => date.day().is_some_and(in_relation),
        },
        // For `happens`, any one of the dates may match; invalid dates never
        // match.
        _ => date_field_names(field)
            .iter()
            .any(|name| task_day(row, name).day().is_some_and(in_relation)),
    }
}

fn task_matches_filter(row: &TaskRow, filter: &TasksFilter, context: &FilterContext<'_>) -> bool {
    let completion_by_id = context.completion_by_id;
    match filter {
        TasksFilter::Done { value } => bool_field(row.field("completed")) == *value,
        TasksFilter::StatusIs { value } => task_status_matches(row, value),
        TasksFilter::StatusNameIncludes { value } => {
            string_contains(row.field("statusName"), value)
        }
        TasksFilter::StatusTypeIs { value } => row
            .field("statusType")
            .as_str()
            .is_some_and(|status| status.eq_ignore_ascii_case(value)),
        TasksFilter::Date {
            field,
            relation,
            value,
        } => context
            .dates
            .get(value)
            .is_some_and(|range| date_matches(row, *field, *relation, *range)),
        TasksFilter::HasDate { field, value } => {
            let has_value = date_field_names(*field)
                .iter()
                .any(|name| non_empty_string(row.field(name)).is_some());
            has_value == *value
        }
        TasksFilter::DateInvalid { field } => date_field_names(*field)
            .iter()
            .any(|name| task_day(row, name) == TaskDate::Invalid),
        TasksFilter::TextIncludes {
            field: super::TasksTextField::Filename,
            value,
        } => text_contains(row.path.rsplit('/').next().unwrap_or(&row.path), value),
        TasksFilter::TextIncludes { field, value } => {
            string_contains(row.field(text_field_name(*field)), value)
        }
        TasksFilter::TagIncludes { value } => row
            .field("tags")
            .as_array()
            .is_some_and(|tags| tags.iter().any(|tag| tag_matches(tag, value))),
        TasksFilter::ContextIncludes { value } => row
            .field("contexts")
            .as_array()
            .is_some_and(|values| values.iter().any(|item| tag_matches(item, value))),
        TasksFilter::ProjectIncludes { value } => row
            .field("projects")
            .as_array()
            .is_some_and(|values| values.iter().any(|item| tag_matches(item, value))),
        TasksFilter::PriorityIs { relation, value } => context.priorities.matches(
            row.field("source").as_str(),
            row.field("priority"),
            *relation,
            value,
        ),
        TasksFilter::SourceIs { value } => row
            .field("source")
            .as_str()
            .is_some_and(|source| source.eq_ignore_ascii_case(value)),
        TasksFilter::Archived { value } => bool_field(row.field("archived")) == *value,
        TasksFilter::Recurring { value } => {
            let recurring = non_empty_string(row.field("recurrence")).is_some();
            recurring == *value
        }
        TasksFilter::Blocked { value } => task_is_blocked(row, completion_by_id) == *value,
        TasksFilter::HasId => non_empty_string(row.field("id")).is_some(),
        TasksFilter::Not { filter } => !task_matches_filter(row, filter, context),
        TasksFilter::And { filters } => filters
            .iter()
            .all(|filter| task_matches_filter(row, filter, context)),
        TasksFilter::Or { filters } => filters
            .iter()
            .any(|filter| task_matches_filter(row, filter, context)),
    }
}

fn task_is_blocked(row: &TaskRow, completion_by_id: &HashMap<String, bool>) -> bool {
    let blocker_ids = dependency_ids(row.field("blocked-by"));
    if blocker_ids.is_empty() {
        return false;
    }

    blocker_ids
        .into_iter()
        .any(|blocker_id| match completion_by_id.get(&blocker_id) {
            Some(completed) => !completed,
            None => true,
        })
}

fn compare_task_rows(left: &TaskRow, right: &TaskRow, field: &str, reverse: bool) -> Ordering {
    let left_value = left.field(field);
    let right_value = right.field(field);
    let ordering = compare_values(left_value, right_value)
        .unwrap_or_else(|| stringify_value(left_value).cmp(&stringify_value(right_value)));
    let ordering = if reverse {
        ordering.reverse()
    } else {
        ordering
    };
    ordering.then_with(|| {
        left.path
            .cmp(&right.path)
            .then_with(|| left.line.cmp(&right.line))
    })
}

fn build_groups(
    rows: &[&TaskRow],
    field: &str,
    reverse: bool,
    limit_groups: Option<usize>,
) -> Vec<TasksQueryGroup> {
    let mut buckets: Vec<(Value, Vec<Value>)> = Vec::new();

    for row in rows {
        let key = row.field(field).clone();
        if let Some((_, tasks)) = buckets.iter_mut().find(|(existing, _)| existing == &key) {
            tasks.push(row.value());
        } else {
            buckets.push((key, vec![row.value()]));
        }
    }

    buckets.sort_by(|left, right| {
        let ordering = compare_values(&left.0, &right.0)
            .unwrap_or_else(|| stringify_value(&left.0).cmp(&stringify_value(&right.0)));
        if reverse {
            ordering.reverse()
        } else {
            ordering
        }
    });

    if let Some(limit) = limit_groups {
        buckets.truncate(limit);
    }

    buckets
        .into_iter()
        .map(|(key, tasks)| TasksQueryGroup {
            field: field.to_string(),
            key,
            tasks,
        })
        .collect()
}

/// The task fields a date filter reads: one, or for `happens` the start,
/// scheduled, and due dates.
fn date_field_names(field: super::TasksDateField) -> &'static [&'static str] {
    match field {
        super::TasksDateField::Due => &["due"],
        super::TasksDateField::Created => &["created"],
        super::TasksDateField::Start => &["start"],
        super::TasksDateField::Scheduled => &["scheduled"],
        super::TasksDateField::Done => &["done"],
        super::TasksDateField::Cancelled => &["cancelled"],
        super::TasksDateField::Happens => &["start", "scheduled", "due"],
    }
}

fn text_field_name(field: super::TasksTextField) -> &'static str {
    match field {
        super::TasksTextField::Description => "text",
        super::TasksTextField::Path => "path",
        super::TasksTextField::Heading => "heading",
        super::TasksTextField::Filename => "filename",
    }
}

fn bool_field(value: &Value) -> bool {
    value.as_bool().unwrap_or(false)
}

fn non_empty_string(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}

fn string_contains(haystack: &Value, needle: &str) -> bool {
    haystack
        .as_str()
        .is_some_and(|value| text_contains(value, needle))
}

fn text_contains(haystack: &str, needle: &str) -> bool {
    haystack
        .to_ascii_lowercase()
        .contains(&needle.to_ascii_lowercase())
}

fn task_status_matches(row: &TaskRow, needle: &str) -> bool {
    let normalized = normalize_status_value(needle);
    [
        row.field("status"),
        row.field("statusName"),
        row.field("statusType"),
    ]
    .iter()
    .any(|value| {
        value.as_str().is_some_and(|status| {
            status.eq_ignore_ascii_case(needle) || normalize_status_value(status) == normalized
        })
    })
}

fn normalize_status_value(value: &str) -> String {
    value
        .chars()
        .filter(|ch| !ch.is_whitespace() && !matches!(ch, '-' | '_'))
        .collect::<String>()
        .to_ascii_lowercase()
}

fn tag_matches(tag: &Value, needle: &str) -> bool {
    let Some(tag) = tag.as_str() else {
        return false;
    };
    let normalized_tag = tag.trim_start_matches('#');
    let normalized_needle = needle.trim_start_matches('#');
    normalized_tag.eq_ignore_ascii_case(normalized_needle)
}

fn stringify_value(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn dependency_ids(value: &Value) -> Vec<String> {
    let mut ids = Vec::new();
    collect_dependency_ids(value, &mut ids);
    ids
}

fn collect_dependency_ids(value: &Value, ids: &mut Vec<String>) {
    match value {
        Value::String(text) => {
            let text = text.trim();
            if !text.is_empty() {
                ids.push(text.to_string());
            }
        }
        Value::Array(values) => {
            for value in values {
                collect_dependency_ids(value, ids);
            }
        }
        Value::Object(object) => {
            if let Some(uid) = object.get("uid").and_then(Value::as_str).map(str::trim) {
                if !uid.is_empty() {
                    ids.push(uid.to_string());
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use tempfile::TempDir;

    use crate::properties::load_note_index;
    use crate::{scan_vault, ScanMode, VaultPaths};

    use super::*;

    fn write_eval_fixture(vault_root: &std::path::Path) {
        fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
        fs::write(
            vault_root.join("Tasks.md"),
            concat!(
                "# Sprint Board\n\n",
                "- [ ] Alpha task #work 🗓️ 2026-04-02 ➕ 2026-04-01 🔼 🆔 ALPHA-1\n",
                "- [ ] Beta blocked #ops 🗓️ 2026-04-03 🔺 ⛔ ALPHA-1\n",
                "- [x] Gamma done #ops ✅ 2026-04-04 ⏬\n",
                "- [/] Delta recurring #work 🔼 🔁 every week\n",
            ),
        )
        .expect("fixture note should be written");
    }

    /// `sort by description` and `group by description` read the task's
    /// text; they used to read a missing field and keep file order.
    #[test]
    fn sorts_and_groups_by_description() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        write_eval_fixture(&vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let sorted =
            evaluate_tasks_query(&paths, "sort by description").expect("sort query should succeed");
        let texts = task_texts(&sorted);
        let mut expected = texts.clone();
        expected.sort();
        assert_eq!(texts, expected);
        assert!(texts[0].starts_with("Alpha") && texts[3].starts_with("Gamma"));
        let reversed = evaluate_tasks_query(&paths, "sort by description reverse")
            .expect("reverse sort query should succeed");
        expected.reverse();
        assert_eq!(task_texts(&reversed), expected);

        let grouped = evaluate_tasks_query(&paths, "group by description")
            .expect("group query should succeed");
        assert_eq!(grouped.groups.len(), 4);
        assert!(grouped
            .groups
            .iter()
            .all(|group| group.key.as_str().is_some_and(|key| !key.is_empty())));
    }

    #[test]
    fn evaluates_status_and_property_filters() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        write_eval_fixture(&vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let done = evaluate_tasks_query(&paths, "status.name includes done")
            .expect("done query should succeed");
        assert_eq!(
            task_texts(&done),
            vec!["Gamma done #ops ✅ 2026-04-04 ⏬".to_string()]
        );

        let recurring = evaluate_tasks_query(
            &paths,
            "not done\nis recurring\npath includes Tasks\nheading includes Sprint\n\
             tag includes #work\npriority is medium",
        )
        .expect("recurring query should succeed");
        assert_eq!(
            task_texts(&recurring),
            vec!["Delta recurring #work 🔼 🔁 every week".to_string()]
        );
    }

    /// The Tasks plugin's `does not include` negations and `filename`.
    #[test]
    fn evaluates_negated_text_and_tag_filters() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        write_eval_fixture(&vault_root);
        fs::create_dir_all(vault_root.join("Archive")).expect("archive dir");
        fs::write(vault_root.join("Archive/Old.md"), "- [ ] Old chore #ops\n")
            .expect("archive note should be written");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let texts = |source: &str| {
            let result = evaluate_tasks_query(&paths, source)
                .unwrap_or_else(|error| panic!("{source}: {error}"));
            task_texts(&result)
                .into_iter()
                .map(|text| text.split(' ').next().unwrap_or_default().to_string())
                .collect::<Vec<_>>()
        };

        assert_eq!(texts("path does not include Tasks"), vec!["Old"]);
        assert_eq!(texts("filename includes old.md"), vec!["Old"]);
        assert_eq!(
            texts("filename does not include Old"),
            vec!["Alpha", "Beta", "Gamma", "Delta"]
        );
        assert_eq!(texts("heading does not include Sprint"), vec!["Old"]);
        assert_eq!(
            texts("description does not include a\nnot done"),
            vec!["Old"]
        );
        assert_eq!(
            texts("tag does not include #work"),
            vec!["Old", "Beta", "Gamma"]
        );
        assert_eq!(texts("tags do not include #ops"), vec!["Alpha", "Delta"]);
        assert_eq!(texts("tags include #work"), vec!["Alpha", "Delta"]);
        assert!(parse_tasks_query("tags does not include #ops").is_err());
        assert!(parse_tasks_query("path does not include").is_err());
    }

    #[test]
    fn evaluates_date_dependency_and_id_filters() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        write_eval_fixture(&vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let due = evaluate_tasks_query(&paths, "due before 2026-04-03")
            .expect("date query should succeed");
        assert_eq!(
            task_texts(&due),
            vec!["Alpha task #work 🗓️ 2026-04-02 ➕ 2026-04-01 🔼 🆔 ALPHA-1".to_string()]
        );

        let blocked =
            evaluate_tasks_query(&paths, "is blocked").expect("blocked query should succeed");
        assert_eq!(
            task_texts(&blocked),
            vec!["Beta blocked #ops 🗓️ 2026-04-03 🔺 ⛔ ALPHA-1".to_string()]
        );

        let has_id = evaluate_tasks_query(&paths, "has id").expect("id query should succeed");
        assert_eq!(
            task_texts(&has_id),
            vec!["Alpha task #work 🗓️ 2026-04-02 ➕ 2026-04-01 🔼 🆔 ALPHA-1".to_string()]
        );
    }

    /// Date filters as the Tasks plugin documents them, with today fixed
    /// to Wednesday 2024-03-13.
    #[test]
    fn date_filters_follow_the_tasks_plugin() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::write(
            vault_root.join("Dates.md"),
            concat!(
                "- [ ] Due monday 📅 2024-03-11\n",
                "- [ ] Due today 📅 2024-03-13 ⏳ 2024-03-20\n",
                "- [ ] Due next month 📅 2024-04-02\n",
                "- [ ] Starts tomorrow 🛫 2024-03-14\n",
                "- [ ] No dates\n",
                "- [-] Cancelled ❌ 2024-03-12\n",
                "- [ ] Bad date 📅 2024-02-30\n",
            ),
        )
        .expect("note should be written");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let index = TaskRowIndex::from_note_index(&load_note_index(&paths).expect("index"));
        let today = iso_day("2024-03-13").expect("day");
        let run = |source: &str| {
            let query =
                parse_tasks_query(source).unwrap_or_else(|error| panic!("{source}: {error}"));
            let result = build_tasks_query_result(
                index.rows.iter().flat_map(|rows| rows.iter()).collect(),
                &index.completion_by_id,
                &query,
                true,
                &|| today,
                &TasksPriorities::default(),
            );
            task_texts(&result)
                .into_iter()
                .map(|text| {
                    let end = text.find(['📅', '⏳', '🛫', '❌']).unwrap_or(text.len());
                    text[..end].trim().to_string()
                })
                .collect::<Vec<_>>()
        };

        assert_eq!(run("due before today"), ["Due monday"]);
        assert_eq!(run("due today"), ["Due today"]);
        assert_eq!(run("due on today"), ["Due today"]);
        assert_eq!(run("due this week"), ["Due monday", "Due today"]);
        assert_eq!(run("due in this week"), ["Due monday", "Due today"]);
        assert_eq!(
            run("due on or before 2024-03-13"),
            ["Due monday", "Due today"]
        );
        assert_eq!(run("due in or after next month"), ["Due next month"]);
        assert_eq!(run("due after this week"), ["Due next month"]);
        assert_eq!(run("due 2024-03-12 2024-03-31"), ["Due today"]);
        assert_eq!(run("due 2024-W11"), ["Due monday", "Due today"]);
        assert_eq!(run("due in two weeks"), Vec::<String>::new());
        assert_eq!(run("due 2 days ago"), ["Due monday"]);
        // Tasks without a start date match start date filters.
        assert_eq!(
            run("starts before tomorrow"),
            [
                "Due monday",
                "Due today",
                "Due next month",
                "No dates",
                "Cancelled",
                "Bad date"
            ]
        );
        assert_eq!(
            run("(starts before tomorrow) AND (has start date)"),
            Vec::<String>::new()
        );
        assert_eq!(
            run("(starts tomorrow) AND (has start date)"),
            ["Starts tomorrow"]
        );
        assert_eq!(run("starts tomorrow").len(), 7);
        // `happens` matches any of the start, scheduled, and due dates.
        assert_eq!(run("happens on 2024-03-20"), ["Due today"]);
        assert_eq!(
            run("happens in this week"),
            ["Due monday", "Due today", "Starts tomorrow"]
        );
        assert_eq!(run("no happens date"), ["No dates", "Cancelled"]);
        assert_eq!(run("cancelled yesterday"), ["Cancelled"]);
        assert_eq!(run("has cancelled date"), ["Cancelled"]);
        assert_eq!(run("due date is invalid"), ["Bad date"]);
        assert_eq!(run("done"), Vec::<String>::new());

        // chrono's weekday and month-name dates, as Tasks reads them.
        assert_eq!(run("due on monday"), ["Due monday"]);
        assert_eq!(run("due on last monday"), Vec::<String>::new());
        assert_eq!(run("due on April 2nd"), ["Due next month"]);
        // A month alone is its first day in chrono, not the whole month.
        assert_eq!(run("due in April"), Vec::<String>::new());

        for unsupported in [
            "due before monday next week",
            "due on twenty first of October",
            "happens date is invalid",
        ] {
            assert!(parse_tasks_query(unsupported).is_err(), "{unsupported}");
        }
    }

    #[test]
    fn done_dates_filter_and_sort_by_the_completion_date() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        std::fs::write(
            vault_root.join("Done.md"),
            "- [x] Early ✅ 2026-04-01\n- [x] Late ✅ 2026-04-03\n- [ ] Open\n",
        )
        .expect("note should be written");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let on = evaluate_tasks_query(&paths, "done on 2026-04-03").expect("query");
        assert_eq!(task_texts(&on), vec!["Late ✅ 2026-04-03".to_string()]);
        let before = evaluate_tasks_query(&paths, "done before 2026-04-02").expect("query");
        assert_eq!(task_texts(&before), vec!["Early ✅ 2026-04-01".to_string()]);
        let has = evaluate_tasks_query(&paths, "has done date").expect("query");
        assert_eq!(has.tasks.len(), 2);
        let sorted = evaluate_tasks_query(&paths, "done\nsort by done reverse").expect("query");
        assert_eq!(
            task_texts(&sorted),
            vec![
                "Late ✅ 2026-04-03".to_string(),
                "Early ✅ 2026-04-01".to_string()
            ]
        );
    }

    #[test]
    fn sorts_groups_limits_and_explains_queries() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        write_eval_fixture(&vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let result = evaluate_tasks_query(
            &paths,
            "not done\nsort by due reverse\ngroup by status.type reverse\nlimit 3\n\
             limit groups 1\nhide backlink\nshow urgency\nshort mode\nexplain",
        )
        .expect("query should succeed");

        assert_eq!(
            task_texts(&result),
            vec![
                "Beta blocked #ops 🗓️ 2026-04-03 🔺 ⛔ ALPHA-1".to_string(),
                "Alpha task #work 🗓️ 2026-04-02 ➕ 2026-04-01 🔼 🆔 ALPHA-1".to_string(),
                "Delta recurring #work 🔼 🔁 every week".to_string(),
            ]
        );
        assert_eq!(result.groups.len(), 1);
        assert_eq!(result.groups[0].field, "status.type");
        assert_eq!(result.groups[0].key, Value::String("TODO".to_string()));
        assert_eq!(result.hidden_fields, vec!["backlink".to_string()]);
        assert_eq!(result.shown_fields, vec!["urgency".to_string()]);
        assert!(result.short_mode);
        assert!(result.plan.is_some());
    }

    #[test]
    fn evaluates_tasknotes_file_tasks_through_the_shared_query_engine() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("tasknotes", &vault_root);
        fs::write(
            vault_root.join("TaskNotes/Tasks/Archived Flag.md"),
            concat!(
                "---\n",
                "title: \"Archived flag\"\n",
                "status: \"done\"\n",
                "priority: \"low\"\n",
                "tags: [\"task\", \"archived\"]\n",
                "---\n"
            ),
        )
        .expect("archived tasknote should be written");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let in_progress = evaluate_tasks_query(&paths, "status.type is in_progress")
            .expect("status query should succeed");
        assert_eq!(task_texts(&in_progress), vec!["Write docs".to_string()]);

        let recurring =
            evaluate_tasks_query(&paths, "is recurring").expect("recurring query should succeed");
        assert_eq!(task_texts(&recurring), vec!["Write docs".to_string()]);

        let blocked =
            evaluate_tasks_query(&paths, "is blocked").expect("blocked query should succeed");
        assert!(task_texts(&blocked).is_empty());

        let has_id = evaluate_tasks_query(&paths, "has id").expect("id query should succeed");
        assert_eq!(
            task_texts(&has_id),
            vec![
                "Archived flag".to_string(),
                "Prep outline".to_string(),
                "Write docs".to_string()
            ]
        );

        let source =
            evaluate_tasks_query(&paths, "source is file").expect("source query should succeed");
        assert_eq!(
            task_texts(&source),
            vec![
                "Archived flag".to_string(),
                "Prep outline".to_string(),
                "Write docs".to_string()
            ]
        );

        let archived =
            evaluate_tasks_query(&paths, "is archived").expect("archived query should succeed");
        assert_eq!(task_texts(&archived), vec!["Archived flag".to_string()]);

        let scoped = evaluate_tasks_query(
            &paths,
            "status is in progress\ncontext includes @desk\nproject includes [[Projects/Website]]",
        )
        .expect("scoped query should succeed");
        assert_eq!(task_texts(&scoped), vec!["Write docs".to_string()]);
    }

    #[test]
    fn shapes_prefiltered_results_with_sorts_and_groups() {
        let query = parse_tasks_query("sort by source reverse\ngroup by source")
            .expect("query should parse");
        let result = shape_tasks_query_result(
            vec![
                serde_json::json!({
                    "text": "Inline task",
                    "path": "Inbox.md",
                    "line": 3,
                    "taskSource": "inline"
                }),
                serde_json::json!({
                    "text": "File task",
                    "path": "TaskNotes/Tasks/Write Docs.md",
                    "line": 1,
                    "taskSource": "file"
                }),
            ],
            &query,
        );

        assert_eq!(
            task_texts(&result),
            vec!["Inline task".to_string(), "File task".to_string()]
        );
        assert_eq!(result.groups.len(), 2);
        assert_eq!(result.groups[0].field, "source");
        assert_eq!(result.groups[0].key, Value::String("file".to_string()));
    }

    #[test]
    fn cached_tasks_context_matches_one_shot_evaluation() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        write_eval_fixture(&vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let source = "not done\nsort by due reverse\ngroup by status.type\nlimit 2\nshow urgency";
        let note_index = load_note_index(&paths).expect("note index should load");

        let one_shot =
            evaluate_tasks_query(&paths, source).expect("one-shot tasks query should succeed");
        let cached =
            evaluate_tasks_query_with_note_index(source, &note_index, &TasksPriorities::default())
                .expect("cached tasks query should succeed");

        assert_eq!(cached, one_shot);
    }

    #[test]
    fn task_scoped_index_matches_full_index() {
        let queries = [
            "not done",
            "done",
            "path includes Tasks\ngroup by path",
            "not done\nsort by due reverse\ngroup by status.type\nlimit 2\nshow urgency",
            "is blocked",
            "is not blocked\nsort by priority",
            "tags include #work",
            "description includes a\ngroup by heading",
            "has due date\nsort by due",
            "(not done) OR (is recurring)",
        ];
        let temp_dir = TempDir::new().expect("temp dir should be created");
        for fixture in ["tasknotes", "dataview", "eval"] {
            let vault_root = temp_dir.path().join(fixture);
            std::fs::create_dir_all(vault_root.join(".vulcan")).unwrap();
            if fixture == "eval" {
                write_eval_fixture(&vault_root);
            } else {
                copy_fixture_vault(fixture, &vault_root);
            }
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
            let full = load_note_index(&paths).unwrap();
            let scoped = crate::properties::load_task_note_index(
                &paths,
                crate::properties::NoteIndexReadScope::Filter(None),
            )
            .unwrap();
            let mut compared = 0;
            for source in queries {
                let expected = evaluate_tasks_query_with_note_index(
                    source,
                    &full,
                    &TasksPriorities::default(),
                );
                let actual = evaluate_tasks_query_with_note_index(
                    source,
                    &scoped,
                    &TasksPriorities::default(),
                );
                match (expected, actual) {
                    (Ok(expected), Ok(actual)) => {
                        compared += expected.tasks.len();
                        assert_eq!(actual, expected, "{fixture}: {source}");
                    }
                    (Err(expected), Err(actual)) => {
                        assert_eq!(actual.to_string(), expected.to_string());
                    }
                    (expected, actual) => panic!("{fixture}: {source}: {expected:?} vs {actual:?}"),
                }
            }
            assert!(compared > 0, "{fixture}");
            // The task index holds the notes that carry tasks, and only
            // those: the rest of the vault is not loaded into it.
            let config = crate::load_vault_config(&paths).config;
            let mut carrying = full
                .iter()
                .filter(|(_, note)| {
                    !note.tasks.is_empty()
                        || crate::tasknotes::extract_tasknote(
                            &note.document_path,
                            &note.file_name,
                            &note.properties,
                            &config.tasknotes,
                        )
                        .is_some()
                })
                .map(|(key, _)| key.clone())
                .collect::<Vec<_>>();
            let mut loaded = scoped.keys().cloned().collect::<Vec<_>>();
            carrying.sort();
            loaded.sort();
            assert_eq!(loaded, carrying, "{fixture}");
        }
    }

    /// The candidate prefilter finds exactly the `TaskNotes` tasks the full
    /// check finds, for every identification setting, including tags that
    /// differ in case or arrive as a delimited string, near misses, keys
    /// without values, excluded folders, and text the prefilter cannot
    /// search for.
    #[test]
    fn tasknote_prefilter_finds_what_checking_every_note_finds() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).unwrap();
        fs::create_dir_all(vault_root.join("Archive")).unwrap();
        for (name, text) in [
            ("Upper.md", "---\ntags: [Task, other]\n---\nbody\n"),
            ("Delimited.md", "---\ntags: \"#task, other\"\n---\n"),
            ("NearMiss.md", "---\ntags: [tasks]\ntitle: task\n---\n"),
            ("Kind.md", "---\nkind: Task\n---\n"),
            ("KindOther.md", "---\nkind: note\n---\n"),
            (
                "StatusPriority.md",
                "---\nstatus: open\npriority: high\n---\n",
            ),
            ("StatusOnly.md", "---\nstatus: open\n---\n"),
            ("Markdown.md", "- [ ] a checkbox task\n"),
            (
                "Archive/Excluded.md",
                "---\ntags: [task]\nkind: task\n---\n",
            ),
            ("Quoted.md", "---\ntags: ['ta\"sk']\n---\n"),
            ("Plain.md", "no properties\n"),
        ] {
            fs::write(vault_root.join(name), text).unwrap();
        }
        let paths = VaultPaths::new(&vault_root);
        for (config, narrows) in [
            ("", true),
            ("[tasknotes]\ntask_tag = \"#Task\"\n", true),
            ("[tasknotes]\nexcluded_folders = [\"Archive\"]\n", true),
            (
                "[tasknotes]\nidentification_method = \"property\"\ntask_property_name = \"kind\"\ntask_property_value = \"task\"\n",
                true,
            ),
            (
                "[tasknotes]\nidentification_method = \"property\"\ntask_property_name = \"kind\"\n",
                true,
            ),
            ("[tasknotes]\nidentification_method = \"property\"\n", true),
            ("[tasknotes]\ntask_tag = \"ta\\\"sk\"\n", false),
        ] {
            fs::write(vault_root.join(".vulcan/config.toml"), config).unwrap();
            scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
            let store = crate::note_store::DirectNoteStore::new(&paths);
            let load = |prefilter| {
                let mut keys = crate::properties::load_task_note_index_prefiltered(
                    &store,
                    &paths,
                    crate::properties::NoteIndexReadScope::Filter(None),
                    prefilter,
                )
                .unwrap()
                .0
                .into_keys()
                .collect::<Vec<_>>();
                keys.sort();
                keys
            };
            let checked = load(false);
            assert_eq!(load(true), checked, "{config}");
            assert!(checked.len() > 1, "{config}: {checked:?}");
            let database = crate::CacheDatabase::open(&paths).unwrap();
            let tasknotes = crate::load_vault_config(&paths).config.tasknotes;
            assert_eq!(
                crate::properties::tasknote_candidate_paths(database.connection(), &tasknotes)
                    .unwrap()
                    .is_some(),
                narrows,
                "{config}"
            );
        }
    }

    fn task_texts(result: &TasksQueryResult) -> Vec<String> {
        result
            .tasks
            .iter()
            .map(|task| task["text"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    fn copy_fixture_vault(name: &str, destination: &Path) {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/vaults")
            .join(name);

        copy_dir_recursive(&source, destination);
        fs::create_dir_all(destination.join(".vulcan")).expect(".vulcan dir should be created");
    }

    fn copy_dir_recursive(source: &Path, destination: &Path) {
        fs::create_dir_all(destination).expect("destination directory should be created");

        for entry in fs::read_dir(source).expect("source directory should be readable") {
            let entry = entry.expect("directory entry should be readable");
            let file_type = entry.file_type().expect("file type should be readable");
            let target = destination.join(entry.file_name());

            if file_type.is_dir() {
                copy_dir_recursive(&entry.path(), &target);
            } else if file_type.is_file() {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).expect("parent directory should exist");
                }
                fs::copy(entry.path(), target).expect("file should be copied");
            }
        }
    }

    /// Task rows are built once per note record and shared by every index
    /// over it, as a host's retained notes are (QRY.10); a copy of a record,
    /// whose fields may change, builds its own.
    #[test]
    fn task_rows_are_kept_with_their_note_record() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect("vault dir should exist");
        fs::write(
            vault_root.join("Tasks.md"),
            "## Today\n- [ ] One 📅 2024-03-11\n- [x] Two\n",
        )
        .expect("note should be written");
        fs::write(vault_root.join("Plain.md"), "No tasks.\n").expect("note should be written");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let index = load_note_index(&paths).expect("index");
        let notes = index
            .values()
            .map(|note| Arc::new(note.clone()))
            .collect::<Vec<_>>();
        let first = TaskRowIndex::from_notes(notes.iter().map(AsRef::as_ref));
        let second = TaskRowIndex::from_notes(notes.iter().map(AsRef::as_ref));
        assert_eq!(first.len(), 2);
        assert_eq!(first.rows.len(), 1, "notes without tasks have no rows");
        assert!(Arc::ptr_eq(&first.rows[0], &second.rows[0]));

        let copies = notes
            .iter()
            .map(|note| (**note).clone())
            .collect::<Vec<_>>();
        let from_copies = TaskRowIndex::from_notes(&copies);
        assert!(!Arc::ptr_eq(&first.rows[0], &from_copies.rows[0]));
        let answer = |index: &TaskRowIndex| {
            serde_json::to_value(
                index
                    .evaluate("not done\ngroup by heading", &TasksPriorities::default())
                    .expect("query"),
            )
            .expect("json")
        };
        assert_eq!(answer(&from_copies), answer(&first));
        assert_eq!(
            answer(&first),
            answer(&TaskRowIndex::from_note_index(&index))
        );

        // A record whose tasks are not loaded yet keeps nothing, so loading
        // them later is seen.
        let mut stored: NoteRecord = notes
            .iter()
            .find(|note| !note.tasks.is_empty())
            .map(|note| (**note).clone())
            .expect("a note with tasks");
        let tasks = std::mem::take(&mut stored.tasks);
        assert!(FileMetadataResolver::tasks(&stored).is_empty());
        stored.tasks = tasks;
        assert_eq!(FileMetadataResolver::tasks(&stored).len(), 2);
    }
}
