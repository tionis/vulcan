//! Canvas Bases 0.1 (`canvas-bases`) boards, laid out from a view's rows
//! and stored positions and drawn statically.
//!
//! The plugin keeps each card's geometry in the `.base` view under
//! `canvasBasesNodePositions`, keyed by a node id hashed from the note's
//! path; cards without a stored position take the plugin's automatic
//! layout. `docs/specs/bases-plugin-views.md` §7 is the contract.

use crate::bases::BasesRow;
use crate::bases_charts::value_text;
use crate::config::TaskNotesConfig;
use crate::tasknotes::{
    extract_tasknote, parse_tasknote_time_entries, tasknotes_status_definition,
};
use jiff::civil::Date;
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

const HEADER: f64 = 42.0;
const PADDING: f64 = 18.0;
const GAP: f64 = 16.0;
const GROUP_GAP: f64 = 48.0;
const GRID_COLUMNS: usize = 4;

/// The plugin's node colours `1` to `6`.
const NODE_COLORS: [&str; 6] = [
    "#e93147", "#ec7500", "#e0ac00", "#08b94e", "#00bfbc", "#8b5cf6",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CanvasNodeKind {
    /// A note.
    File,
    /// A frame around a group's cards.
    Group,
    /// A board-local text card.
    Text,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CanvasProperty {
    pub name: String,
    /// `Empty` when the note has no value.
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CanvasNode {
    /// The plugin's node id (`canvas-bases-file-…`).
    pub id: String,
    pub kind: CanvasNodeKind,
    /// The note, for a file card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// A card's title, a frame's label, or a text card's text.
    pub title: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub properties: Vec<CanvasProperty>,
    /// A frame: how many cards its group has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
    /// Whether the position came from the view rather than the layout.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stored: bool,
    /// A card pinned to the board (`canvasBasesManualNotePaths`) rather
    /// than one of the view's rows.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// A frame that is an assignment zone (`canvasBasesZones`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub zone: bool,
    /// A zone's colour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone_color: Option<String>,
    /// A `TaskNotes` task card's status, badges, and state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<CanvasTaskCard>,
}

/// What a `TaskNotes` task badge shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskBadgeKind {
    ActiveTimeTracking,
    Due,
    HasSubtasks,
    IsBlocked,
    IsBlocking,
    Priority,
    Recurrence,
    Scheduled,
    Status,
    TimeEstimate,
    TotalTrackedTime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BadgeTone {
    Danger,
    Muted,
    Success,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CanvasBadge {
    pub kind: TaskBadgeKind,
    pub label: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<BadgeTone>,
}

/// A `TaskNotes` task as the plugin reads it for its cards and edges.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::struct_excessive_bools)] // the plugin's task card flags
pub struct CanvasTask {
    pub title: String,
    pub status: CanvasBadge,
    pub priority: CanvasBadge,
    /// The detail badges, in the plugin's order.
    pub badges: Vec<CanvasBadge>,
    pub completed: bool,
    pub archived: bool,
    pub blocked: bool,
    pub blocking: bool,
    pub tracking: bool,
    /// The notes this task depends on (`blockedBy`), resolved.
    pub depends_on: Vec<String>,
    /// The tasks its `projects` name, resolved.
    pub parents: Vec<String>,
}

/// What a task card shows: the badges for the properties the view shows
/// (status and priority first) and the task's state.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[allow(clippy::struct_excessive_bools)] // the plugin's task card flags
pub struct CanvasTaskCard {
    pub badges: Vec<CanvasBadge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_color: Option<String>,
    pub completed: bool,
    pub archived: bool,
    pub blocked: bool,
    pub blocking: bool,
    pub tracking: bool,
}

/// A link from one card to another.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CanvasEdge {
    pub from: String,
    pub to: String,
    /// The property a property edge comes from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BasesCanvas {
    /// Frames first, then cards, as drawn from back to front.
    pub nodes: Vec<CanvasNode>,
    pub edges: Vec<CanvasEdge>,
}

/// What a board needs from its view.
pub struct CanvasViewContext<'a> {
    pub view_name: Option<&'a str>,
    pub config: &'a Map<String, Value>,
    pub columns: &'a [String],
    /// The property the view groups by.
    pub group_by: Option<&'a str>,
    pub display_name: &'a dyn Fn(&str) -> String,
    /// The pinned notes that are not among the rows, as rows (see
    /// [`pinned_note_paths`]).
    pub pinned: &'a [BasesRow],
    /// `TaskNotes` tasks by path (see [`canvas_tasks`]); empty when the view
    /// turns `TaskNotes` off.
    pub tasks: &'a HashMap<String, CanvasTask>,
    pub tasknotes: &'a TaskNotesConfig,
    /// The notes each card's body links to or embeds, by card path, as
    /// paths (see [`crate::NoteRecord::body_links`]); read when
    /// [`draws_link_edges`].
    pub body_links: &'a HashMap<String, Vec<String>>,
}

/// Whether a view type is a Canvas Bases board.
#[must_use]
pub fn is_canvas_view_type(view_type: &str) -> bool {
    view_type.eq_ignore_ascii_case("canvas-bases")
}

/// Whether a board draws edges for the links in its notes' bodies, which
/// the plugin reads from Obsidian's `links` and `embeds`: frontmatter links
/// are not among them.
#[must_use]
pub fn draws_link_edges(config: &Map<String, Value>) -> bool {
    matches!(edge_mode(config), "wikilinks" | "all")
}

/// The property ids a board reads from each row: its card properties and
/// the link properties its edges come from.
#[must_use]
pub fn canvas_value_keys(config: &Map<String, Value>, columns: &[String]) -> Vec<String> {
    let mut keys: Vec<String> = columns.to_vec();
    let mode = edge_mode(config);
    if matches!(mode, "properties" | "all") {
        keys.extend(edge_properties(config));
    }
    let mut seen = HashSet::new();
    keys.retain(|key| seen.insert(key.clone()));
    keys
}

fn edge_mode(config: &Map<String, Value>) -> &str {
    config
        .get("canvasBasesEdgeMode")
        .and_then(Value::as_str)
        .unwrap_or("none")
}

/// `canvasBasesEdgeProperties` as property ids.
fn edge_properties(config: &Map<String, Value>) -> Vec<String> {
    let names: Vec<String> = match config.get("canvasBasesEdgeProperties") {
        Some(Value::String(text)) => text
            .split(',')
            .map(|name| name.trim().to_string())
            .collect(),
        Some(Value::Array(names)) => names
            .iter()
            .filter_map(Value::as_str)
            .map(ToOwned::to_owned)
            .collect(),
        _ => Vec::new(),
    };
    names
        .into_iter()
        .filter(|name| !name.is_empty())
        .map(|name| {
            if ["note.", "file.", "formula."]
                .iter()
                .any(|prefix| name.starts_with(prefix))
            {
                name
            } else {
                format!("note.{name}")
            }
        })
        .collect()
}

/// `canvasBasesManualNotePaths`: a list, or text split on commas and
/// newlines, trimmed and without repeats.
#[must_use]
pub fn pinned_note_paths(config: &Map<String, Value>) -> Vec<String> {
    let paths: Vec<&str> = match config.get("canvasBasesManualNotePaths") {
        Some(Value::String(text)) => text.split([',', '\n']).collect(),
        Some(Value::Array(paths)) => paths.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .map(str::trim)
        .filter(|path| !path.is_empty() && seen.insert(*path))
        .map(ToOwned::to_owned)
        .collect()
}

fn config_flag(config: &Map<String, Value>, key: &str, default: bool) -> bool {
    match config.get(key) {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => match text.trim() {
            "true" => true,
            "false" => false,
            _ => default,
        },
        _ => default,
    }
}

/// Whether the view reads `TaskNotes` tasks: `canvasBasesTaskNotesMode` is
/// `auto` unless set to `off`.
#[must_use]
pub fn tasknotes_on(config: &Map<String, Value>) -> bool {
    config
        .get("canvasBasesTaskNotesMode")
        .and_then(Value::as_str)
        .is_none_or(|mode| mode != "off")
}

/// `canvasBasesTaskNotesRelationships`: `none`, `dependencies` (the
/// default), or `all`.
fn task_relationships(config: &Map<String, Value>) -> &str {
    match config
        .get("canvasBasesTaskNotesRelationships")
        .and_then(Value::as_str)
    {
        Some(mode @ ("none" | "all")) => mode,
        _ => "dependencies",
    }
}

/// A note the `TaskNotes` model reads.
pub struct TaskSource<'a> {
    pub path: &'a str,
    pub file_name: &'a str,
    pub frontmatter: &'a Value,
}

fn format_minutes(minutes: i64) -> String {
    if minutes < 60 {
        return format!("{minutes}m");
    }
    let (hours, rest) = (minutes / 60, minutes % 60);
    if rest == 0 {
        format!("{hours}h")
    } else {
        format!("{hours}h {rest}m")
    }
}

fn badge(kind: TaskBadgeKind, label: &str, value: String, tone: Option<BadgeTone>) -> CanvasBadge {
    CanvasBadge {
        kind,
        label: label.to_string(),
        value,
        color: None,
        tone,
    }
}

/// The vault's `TaskNotes` tasks as the plugin's task cards read them: status
/// and priority from the configured catalogue, detail badges, blocked and
/// blocking state from dependencies on incomplete notes, and the
/// dependencies and parent tasks relationship edges come from. `resolve`
/// finds the note a link written in a note names.
#[must_use]
#[allow(clippy::too_many_lines)] // the plugin's task card, field by field
pub fn canvas_tasks<'a>(
    config: &TaskNotesConfig,
    notes: impl Iterator<Item = TaskSource<'a>>,
    resolve: &dyn Fn(&str, &str) -> Option<String>,
    today: Date,
    now_ms: i64,
) -> HashMap<String, CanvasTask> {
    let mut indexed = Vec::new();
    for note in notes {
        if let Some(task) = extract_tasknote(note.path, note.file_name, note.frontmatter, config) {
            indexed.push((note.path.to_string(), task));
        }
    }
    let status_completed = |status: &str| {
        tasknotes_status_definition(config, status).is_some_and(|status| status.is_completed)
    };
    let completed: HashMap<&str, bool> = indexed
        .iter()
        .map(|(path, task)| {
            (
                path.as_str(),
                status_completed(&task.status) || task.completed_date.is_some(),
            )
        })
        .collect();
    let references = |path: &str, values: Vec<&str>| -> Vec<String> {
        let mut seen = HashSet::new();
        values
            .into_iter()
            .map(crate::tasknotes_calendar::link_path)
            .filter(|target| !target.is_empty())
            .filter_map(|target| resolve(path, &target))
            .filter(|target| seen.insert(target.clone()))
            .collect()
    };
    let mut tasks: HashMap<String, CanvasTask> = HashMap::new();
    let mut blocking = HashSet::new();
    let mut with_subtasks = HashSet::new();
    for (path, task) in &indexed {
        let uids: Vec<&str> = task
            .blocked_by
            .iter()
            .filter_map(|entry| match entry {
                Value::String(uid) => Some(uid.as_str()),
                Value::Object(entry) => entry.get("uid").and_then(Value::as_str),
                _ => None,
            })
            .collect();
        let depends_on = references(path, uids);
        let parents: Vec<String> =
            references(path, task.projects.iter().map(String::as_str).collect())
                .into_iter()
                .filter(|parent| completed.contains_key(parent.as_str()))
                .collect();
        // Only an incomplete dependency blocks.
        let active: Vec<&String> = depends_on
            .iter()
            .filter(|dependency| !completed.get(dependency.as_str()).copied().unwrap_or(false))
            .collect();
        for dependency in &active {
            blocking.insert((*dependency).clone());
        }
        with_subtasks.extend(parents.iter().cloned());
        let status = tasknotes_status_definition(config, &task.status);
        let priority = config
            .priorities
            .iter()
            .find(|priority| priority.value.eq_ignore_ascii_case(&task.priority));
        let entries = parse_tasknote_time_entries(&task.time_entries, now_ms);
        let tracking = entries.iter().any(|entry| entry.is_active);
        let tracked: i64 = entries
            .iter()
            .filter(|entry| !entry.is_active)
            .map(|entry| entry.duration_minutes)
            .sum();
        let mut badges = Vec::new();
        if tracking {
            badges.push(badge(
                TaskBadgeKind::ActiveTimeTracking,
                "Tracking",
                "Active".into(),
                Some(BadgeTone::Success),
            ));
        }
        if let Some(due) = &task.due {
            let past = due.parse::<Date>().is_ok_and(|due| due < today);
            badges.push(badge(
                TaskBadgeKind::Due,
                "Due",
                due.clone(),
                past.then_some(BadgeTone::Danger),
            ));
        }
        if let Some(scheduled) = &task.scheduled {
            badges.push(badge(
                TaskBadgeKind::Scheduled,
                "Scheduled",
                scheduled.clone(),
                None,
            ));
        }
        if task.recurrence.is_some() {
            badges.push(badge(
                TaskBadgeKind::Recurrence,
                "Repeats",
                "Recurring".into(),
                Some(BadgeTone::Muted),
            ));
        }
        if !active.is_empty() {
            badges.push(badge(
                TaskBadgeKind::IsBlocked,
                "Blocked",
                "Blocked".into(),
                Some(BadgeTone::Warning),
            ));
        }
        if let Some(estimate) = task.time_estimate.filter(|estimate| *estimate > 0.0) {
            #[allow(clippy::cast_possible_truncation)]
            badges.push(badge(
                TaskBadgeKind::TimeEstimate,
                "Estimate",
                format_minutes(estimate.round() as i64),
                None,
            ));
        }
        if tracked > 0 {
            badges.push(badge(
                TaskBadgeKind::TotalTrackedTime,
                "Tracked",
                format_minutes(tracked),
                None,
            ));
        }
        let is_completed = completed.get(path.as_str()).copied().unwrap_or(false);
        tasks.insert(
            path.clone(),
            CanvasTask {
                title: task.title.clone(),
                status: CanvasBadge {
                    kind: TaskBadgeKind::Status,
                    label: status
                        .map_or_else(|| task.status.clone(), |status| status.label.clone()),
                    value: task.status.clone(),
                    color: status.map(|status| status.color.clone()),
                    tone: status
                        .filter(|status| status.is_completed)
                        .map(|_| BadgeTone::Success),
                },
                priority: CanvasBadge {
                    kind: TaskBadgeKind::Priority,
                    label: priority
                        .map_or_else(|| task.priority.clone(), |priority| priority.label.clone()),
                    value: task.priority.clone(),
                    color: priority.map(|priority| priority.color.clone()),
                    tone: None,
                },
                badges,
                completed: is_completed,
                archived: task.archived,
                blocked: !active.is_empty(),
                blocking: false,
                tracking,
                depends_on,
                parents,
            },
        );
    }
    // Blocking and subtask badges follow the blocked and subtask ones.
    for (path, task) in &mut tasks {
        if blocking.contains(path) && !task.completed {
            task.blocking = true;
            let at = task
                .badges
                .iter()
                .position(|badge| {
                    matches!(
                        badge.kind,
                        TaskBadgeKind::TimeEstimate | TaskBadgeKind::TotalTrackedTime
                    )
                })
                .unwrap_or(task.badges.len());
            task.badges.insert(
                at,
                badge(
                    TaskBadgeKind::IsBlocking,
                    "Blocking",
                    "Blocking".into(),
                    Some(BadgeTone::Warning),
                ),
            );
        }
        if with_subtasks.contains(path) {
            let at = task
                .badges
                .iter()
                .position(|badge| {
                    matches!(
                        badge.kind,
                        TaskBadgeKind::TimeEstimate | TaskBadgeKind::TotalTrackedTime
                    )
                })
                .unwrap_or(task.badges.len());
            task.badges.insert(
                at,
                badge(
                    TaskBadgeKind::HasSubtasks,
                    "Subtasks",
                    "Subtasks".into(),
                    Some(BadgeTone::Muted),
                ),
            );
        }
    }
    tasks
}

/// The task badge a column shows: a property `TaskNotes` maps a task field
/// to, compared as the plugin does (without `note.`, case, or punctuation).
fn column_task_kind(config: &TaskNotesConfig, column: &str) -> Option<TaskBadgeKind> {
    let normalize = |id: &str| -> String {
        let id = id.trim();
        let lower = id.to_lowercase();
        let id = ["note.", "task.", "properties."]
            .iter()
            .find_map(|prefix| lower.strip_prefix(prefix))
            .unwrap_or(&lower);
        id.chars().filter(char::is_ascii_alphanumeric).collect()
    };
    let column = normalize(column);
    let mapping = &config.field_mapping;
    [
        (&mapping.status, TaskBadgeKind::Status),
        (&mapping.priority, TaskBadgeKind::Priority),
        (&mapping.due, TaskBadgeKind::Due),
        (&mapping.scheduled, TaskBadgeKind::Scheduled),
        (&mapping.recurrence, TaskBadgeKind::Recurrence),
        (&mapping.blocked_by, TaskBadgeKind::IsBlocked),
        (&mapping.time_estimate, TaskBadgeKind::TimeEstimate),
        (&mapping.time_entries, TaskBadgeKind::TotalTrackedTime),
    ]
    .into_iter()
    .find(|(key, _)| normalize(key) == column)
    .map(|(_, kind)| kind)
}

/// `canvasBasesZones`: (`bases` zones by property and value, `custom`
/// zones by id), each with its colour.
struct Zones {
    bases: Vec<(String, String, Option<String>)>,
    custom: Vec<(String, String, Option<String>)>,
}

fn zones(config: &Map<String, Value>) -> Zones {
    let mut zones = Zones {
        bases: Vec::new(),
        custom: Vec::new(),
    };
    let Some(Value::Array(entries)) = config.get("canvasBasesZones") else {
        return zones;
    };
    let mut seen = HashSet::new();
    for entry in entries {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let text = |key: &str| entry.get(key).and_then(Value::as_str).map(str::trim);
        let custom = text("origin") == Some("custom");
        let id = text("id").unwrap_or("");
        if custom && id.is_empty() {
            continue;
        }
        let property = text("property").map_or_else(String::new, |property| {
            if property.is_empty()
                || ["note.", "file.", "formula.", "task."]
                    .iter()
                    .any(|prefix| property.to_lowercase().starts_with(prefix))
            {
                property.to_string()
            } else {
                format!("note.{property}")
            }
        });
        let value = match entry.get("value") {
            Some(Value::String(text)) => Some(text.clone()),
            Some(Value::Number(number)) => Some(number.to_string()),
            Some(Value::Bool(flag)) => Some(flag.to_string()),
            None | Some(Value::Null) => Some(String::new()),
            Some(_) => None,
        };
        // A zone that sets a property needs one and a value.
        let action = text("action").unwrap_or("setProperty");
        let sets = !custom || !matches!(action, "completeTask" | "uncompleteTask" | "archiveTask");
        if sets && (property.is_empty() || value.is_none()) {
            continue;
        }
        let value = value.unwrap_or_default();
        let color = text("color").filter(|color| {
            color.len() == 7
                && color.starts_with('#')
                && color[1..].chars().all(|c| c.is_ascii_hexdigit())
        });
        let color = color.map(str::to_lowercase);
        if custom {
            if seen.insert(format!("custom\0{id}")) {
                let label = text("label").filter(|label| !label.is_empty());
                let label = label.unwrap_or("Zone").to_string();
                zones.custom.push((id.to_string(), label, color));
            }
        } else if seen.insert(format!("bases\0{property}\0{value}")) {
            zones.bases.push((property, value, color));
        }
    }
    zones
}

/// FNV-1a over UTF-16 code units, in base 36: the plugin's node id hash.
fn node_hash(value: &str) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for unit in value.encode_utf16() {
        hash ^= u32::from(unit);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    let mut digits = Vec::new();
    loop {
        let digit = u8::try_from(hash % 36).unwrap_or(0);
        digits.push(if digit < 10 {
            b'0' + digit
        } else {
            b'a' + digit - 10
        });
        hash /= 36;
        if hash == 0 {
            break;
        }
    }
    digits.reverse();
    String::from_utf8(digits).unwrap_or_default()
}

fn node_id(scope: &str, value: &str) -> String {
    format!("canvas-bases-{scope}-{}", node_hash(value))
}

fn number(config: &Map<String, Value>, key: &str, default: f64, low: f64, high: f64) -> f64 {
    let value = match config.get(key) {
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::String(text)) => text.trim().parse().ok(),
        _ => None,
    };
    value.unwrap_or(default).clamp(low, high)
}

/// A node colour: `1` to `6` or `#rrggbb`.
fn node_color(value: Option<&Value>) -> Option<String> {
    let text = match value? {
        Value::String(text) => text.trim().to_string(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    if let Ok(index) = text.parse::<usize>() {
        return NODE_COLORS
            .get(index.checked_sub(1)?)
            .map(|color| (*color).to_string());
    }
    let hex = text.strip_prefix('#')?;
    (matches!(hex.len(), 3 | 6) && hex.chars().all(|c| c.is_ascii_hexdigit())).then_some(text)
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

/// The notes a value links to, as link targets (`[[Target|alias]]` and
/// bare text alike).
fn link_targets(value: &Value) -> Vec<String> {
    let texts: Vec<&str> = match value {
        Value::String(text) => vec![text],
        Value::Array(values) => values.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    let mut targets = Vec::new();
    for text in texts {
        let mut rest = text;
        let mut found = false;
        while let Some(start) = rest.find("[[") {
            let after = &rest[start + 2..];
            let Some(end) = after.find("]]") else { break };
            targets.push(after[..end].to_string());
            rest = &after[end + 2..];
            found = true;
        }
        if !found && !text.trim().is_empty() {
            targets.push(text.trim().to_string());
        }
    }
    targets
        .into_iter()
        .map(|target| {
            let target = target.split('|').next().unwrap_or("");
            let target = target.split('#').next().unwrap_or("");
            target.trim().trim_end_matches(".md").to_string()
        })
        .filter(|target| !target.is_empty())
        .collect()
}

/// Lay out a board.
#[allow(clippy::too_many_lines)] // the plugin's layout, step by step
#[must_use]
pub fn build_canvas(context: &CanvasViewContext<'_>, rows: &[BasesRow]) -> BasesCanvas {
    let config = context.config;
    let width = number(config, "canvasBasesNodeWidth", 320.0, 160.0, 520.0);
    let height = number(config, "canvasBasesNodeHeight", 160.0, 80.0, 320.0);
    let layout = config
        .get("canvasBasesLayout")
        .and_then(Value::as_str)
        .unwrap_or("columns");
    let positions = config
        .get("canvasBasesNodePositions")
        .and_then(Value::as_object);
    let view_name = context.view_name.unwrap_or("Canvas Bases");
    let grouped = context.group_by.is_some();
    let zones = zones(config);
    let task_badges = tasknotes_on(config)
        && config_flag(config, "canvasBasesTaskNotesShowBadges", true)
        && !context.tasks.is_empty();

    // Groups in row order, each with its label and value.
    let mut groups: Vec<(String, String, Vec<&BasesRow>)> = Vec::new();
    for row in rows {
        let (label, value) = if grouped {
            let value = match &row.group_value {
                None | Some(Value::Null) => String::new(),
                Some(value) => value_text(value),
            };
            let label = if value.is_empty() {
                "Empty".to_string()
            } else {
                value.clone()
            };
            (label, value)
        } else {
            ("All notes".to_string(), String::new())
        };
        match groups.iter_mut().find(|(name, _, _)| *name == label) {
            Some((_, _, members)) => members.push(row),
            None => groups.push((label, value, vec![row])),
        }
    }

    let properties: Vec<&String> = context
        .columns
        .iter()
        .filter(|column| {
            !matches!(
                column.as_str(),
                "file.name" | "file.basename" | "file.fullname" | "file.path"
            )
        })
        .collect();
    let kinds: Vec<Option<TaskBadgeKind>> = properties
        .iter()
        .map(|column| column_task_kind(context.tasknotes, column))
        .collect();
    let card = |row: &BasesRow, x: f64, y: f64, pinned: bool| {
        let task = task_badges
            .then(|| context.tasks.get(&row.document_path))
            .flatten();
        // A task card shows the badges of the task properties the view
        // shows, in their place, and the tracking badge always.
        let task_card = task.map(|task| {
            let shown = |kind: TaskBadgeKind| kinds.contains(&Some(kind));
            let mut badges = Vec::new();
            if shown(TaskBadgeKind::Status) {
                badges.push(task.status.clone());
            }
            if shown(TaskBadgeKind::Priority) {
                badges.push(task.priority.clone());
            }
            badges.extend(
                task.badges
                    .iter()
                    .filter(|badge| {
                        badge.kind == TaskBadgeKind::ActiveTimeTracking || shown(badge.kind)
                    })
                    .cloned(),
            );
            CanvasTaskCard {
                badges,
                status_color: task.status.color.clone(),
                completed: task.completed,
                archived: task.archived,
                blocked: task.blocked,
                blocking: task.blocking,
                tracking: task.tracking,
            }
        });
        let rendered: HashSet<TaskBadgeKind> = task_card
            .iter()
            .flat_map(|card| card.badges.iter().map(|badge| badge.kind))
            .collect();
        CanvasNode {
            id: node_id("file", &row.document_path),
            kind: CanvasNodeKind::File,
            path: Some(row.document_path.clone()),
            title: task.map_or_else(|| row.file_name.clone(), |task| task.title.clone()),
            x,
            y,
            width,
            height,
            color: None,
            // Pinned cards show no properties.
            properties: if pinned {
                Vec::new()
            } else {
                properties
                    .iter()
                    .zip(&kinds)
                    .filter(|(_, kind)| !kind.is_some_and(|kind| rendered.contains(&kind)))
                    .map(|(key, _)| {
                        let text = value_text(&row_value(row, key));
                        CanvasProperty {
                            name: (context.display_name)(key),
                            value: if text.is_empty() {
                                "Empty".to_string()
                            } else {
                                text
                            },
                        }
                    })
                    .collect()
            },
            count: None,
            stored: false,
            pinned,
            zone: false,
            zone_color: None,
            task: task_card,
        }
    };
    let frame = |id: String, title: String, x: f64, y: f64, size: (f64, f64)| CanvasNode {
        id,
        kind: CanvasNodeKind::Group,
        path: None,
        title,
        x,
        y,
        width: size.0,
        height: size.1,
        color: None,
        properties: Vec::new(),
        count: None,
        stored: false,
        pinned: false,
        zone: false,
        zone_color: None,
        task: None,
    };
    let frame_size = |columns: usize, rows: usize| {
        #[allow(clippy::cast_precision_loss)]
        let (columns, rows) = (columns.max(1) as f64, rows.max(1) as f64);
        (
            columns * width + (columns - 1.0) * GAP + 2.0 * PADDING,
            HEADER + 2.0 * PADDING + rows * height + (rows - 1.0) * GAP,
        )
    };

    let mut frames = Vec::new();
    let mut cards = Vec::new();
    if grouped && layout != "grid" {
        let mut y = 0.0;
        for (index, (label, value, members)) in groups.iter().enumerate() {
            let (columns, frame_x, frame_y) = if layout == "rows" {
                (GRID_COLUMNS.min(members.len()).max(1), 0.0, y)
            } else {
                #[allow(clippy::cast_precision_loss)]
                let x = index as f64 * (width + 2.0 * PADDING + GROUP_GAP);
                (1, x, 0.0)
            };
            let card_rows = members.len().div_ceil(columns);
            if layout == "rows" {
                // The plugin steps by a four-column frame's height.
                let (_, step) = frame_size(GRID_COLUMNS, members.len().div_ceil(GRID_COLUMNS));
                y += step + GROUP_GAP;
            }
            let mut node = frame(
                node_id("group", &format!("{view_name}:{label}")),
                label.clone(),
                frame_x,
                frame_y,
                frame_size(columns, card_rows),
            );
            node.count = Some(members.len());
            // A group is a zone when one names its property and value.
            if let Some((_, _, color)) = zones.bases.iter().find(|(property, zone_value, _)| {
                Some(property.as_str()) == context.group_by && zone_value == value
            }) {
                node.zone = true;
                node.zone_color.clone_from(color);
            }
            frames.push(node);
            for (position, row) in members.iter().enumerate() {
                #[allow(clippy::cast_precision_loss)]
                let (column, line) = ((position % columns) as f64, (position / columns) as f64);
                cards.push(card(
                    row,
                    frame_x + PADDING + column * (width + GAP),
                    frame_y + HEADER + PADDING + line * (height + GAP),
                    false,
                ));
            }
        }
    } else {
        let members: Vec<&BasesRow> = groups
            .iter()
            .flat_map(|(_, _, rows)| rows.iter().copied())
            .collect();
        let count = members.len();
        let columns = match layout {
            "rows" => GRID_COLUMNS.min(count),
            "grid" => {
                #[allow(
                    clippy::cast_precision_loss,
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss
                )]
                let side = (count as f64).sqrt().ceil() as usize;
                GRID_COLUMNS.min(side)
            }
            _ => 1,
        }
        .max(1);
        for (position, row) in members.iter().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let (column, line) = ((position % columns) as f64, (position / columns) as f64);
            cards.push(card(
                row,
                column * (width + GAP),
                line * (height + GAP),
                false,
            ));
        }
    }

    // Below the board, at its left edge: manual frames (a "Pinned notes"
    // frame when notes are pinned and the view lists none, then custom
    // zones), the pinned cards in the first of them, then text cards.
    let below = |nodes: &[&CanvasNode]| {
        if nodes.is_empty() {
            return (0.0, 0.0);
        }
        let left = nodes
            .iter()
            .map(|node| node.x)
            .fold(f64::INFINITY, f64::min);
        let bottom = nodes
            .iter()
            .map(|node| node.y + node.height)
            .fold(f64::NEG_INFINITY, f64::max);
        (left, bottom + GROUP_GAP)
    };
    let mut manual: Vec<(String, String)> = Vec::new();
    match config.get("canvasBasesManualGroups") {
        Some(Value::Array(groups)) => {
            for group in groups {
                let Some(id) = group.get("id").and_then(Value::as_str).map(str::trim) else {
                    continue;
                };
                if id.is_empty() || manual.iter().any(|(seen, _)| seen == id) {
                    continue;
                }
                let label = group
                    .get("label")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|label| !label.is_empty())
                    .unwrap_or("Pinned notes");
                manual.push((id.to_string(), label.to_string()));
            }
        }
        _ if !context.pinned.is_empty() => {
            manual.push(("pinned".to_string(), "Pinned notes".to_string()));
        }
        _ => {}
    }
    for (id, label, _) in &zones.custom {
        match manual.iter_mut().find(|(seen, _)| seen == id) {
            Some(group) => group.1.clone_from(label),
            None => manual.push((id.clone(), label.clone())),
        }
    }
    let data: Vec<&CanvasNode> = frames.iter().chain(&cards).collect();
    let origin = below(&data);
    let manual_size = (
        (width + 2.0 * PADDING).max(320.0),
        HEADER + 2.0 * PADDING + height + GAP,
    );
    let mut extra = Vec::new();
    for (index, (id, label)) in manual.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let y = origin.1 + index as f64 * (manual_size.1 + GROUP_GAP);
        let mut node = frame(
            node_id("manual-group", id),
            label.clone(),
            origin.0,
            y,
            manual_size,
        );
        if let Some((_, _, color)) = zones.custom.iter().find(|(zone, _, _)| zone == id) {
            node.zone = true;
            node.zone_color.clone_from(color);
        }
        extra.push(node);
    }
    let pinned_origin = extra.first().map_or(origin, |first| {
        (first.x + PADDING, first.y + HEADER + PADDING)
    });
    for (index, row) in context.pinned.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let y = pinned_origin.1 + index as f64 * (height + GAP);
        extra.push(card(row, pinned_origin.0, y, true));
    }
    let laid: Vec<&CanvasNode> = frames.iter().chain(&cards).chain(&extra).collect();
    let text_origin = below(&laid);
    if let Some(Value::Array(texts)) = config.get("canvasBasesTextCards") {
        let mut index = 0.0;
        for text in texts {
            let Some(id) = text.get("id").and_then(Value::as_str) else {
                continue;
            };
            let (text_width, text_height) = (width.max(220.0), height.max(120.0));
            let mut node = frame(
                node_id("text", id),
                text.get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                text_origin.0,
                text_origin.1 + index * (text_height + GAP),
                (text_width, text_height),
            );
            node.kind = CanvasNodeKind::Text;
            extra.push(node);
            index += 1.0;
        }
    }

    let mut nodes: Vec<CanvasNode> = frames.into_iter().chain(cards).chain(extra).collect();
    // Stored geometry wins, node by node.
    if let Some(positions) = positions {
        for node in &mut nodes {
            let Some(stored) = positions.get(&node.id).and_then(Value::as_object) else {
                continue;
            };
            let read = |key: &str| stored.get(key).and_then(Value::as_f64);
            if let (Some(x), Some(y)) = (read("x"), read("y")) {
                node.x = x.max(0.0);
                node.y = y.max(0.0);
                node.stored = true;
            }
            if let Some(width) = read("width") {
                node.width = width.max(48.0);
            }
            if let Some(height) = read("height") {
                node.height = height.max(48.0);
            }
            node.color = node_color(stored.get("color"));
        }
    }
    // A manual frame counts the cards inside it.
    let centres: Vec<(f64, f64)> = nodes
        .iter()
        .filter(|node| node.kind == CanvasNodeKind::File)
        .map(|node| (node.x + node.width / 2.0, node.y + node.height / 2.0))
        .collect();
    for node in &mut nodes {
        if node.kind == CanvasNodeKind::Group && node.count.is_none() {
            node.count = Some(
                centres
                    .iter()
                    .filter(|(x, y)| {
                        node.x <= *x
                            && *x <= node.x + node.width
                            && node.y <= *y
                            && *y <= node.y + node.height
                    })
                    .count(),
            );
        }
    }
    // Groups behind cards.
    nodes.sort_by_key(|node| node.kind != CanvasNodeKind::Group);

    let mut edges = canvas_edges(config, rows, context.pinned, context.body_links);
    let mut seen: HashSet<(String, String, Option<String>)> = edges
        .iter()
        .map(|edge| (edge.from.clone(), edge.to.clone(), edge.label.clone()))
        .collect();
    for edge in task_edges(context, rows) {
        if seen.insert((edge.from.clone(), edge.to.clone(), edge.label.clone())) {
            edges.push(edge);
        }
    }
    BasesCanvas { nodes, edges }
}

/// `TaskNotes` relationship edges between the board's cards: from each
/// dependency to the task it blocks, and with `all` from a subtask to its
/// parent task.
fn task_edges(context: &CanvasViewContext<'_>, rows: &[BasesRow]) -> Vec<CanvasEdge> {
    let mode = task_relationships(context.config);
    if mode == "none" || !tasknotes_on(context.config) {
        return Vec::new();
    }
    let visible: HashSet<&str> = rows
        .iter()
        .chain(context.pinned)
        .map(|row| row.document_path.as_str())
        .collect();
    let mut edges = Vec::new();
    for row in rows.iter().chain(context.pinned) {
        let Some(task) = context.tasks.get(&row.document_path) else {
            continue;
        };
        let path = row.document_path.as_str();
        for dependency in &task.depends_on {
            if dependency != path && visible.contains(dependency.as_str()) {
                edges.push(CanvasEdge {
                    from: node_id("file", dependency),
                    to: node_id("file", path),
                    label: Some("blocks".to_string()),
                });
            }
        }
        if mode == "all" {
            for parent in &task.parents {
                if parent != path && visible.contains(parent.as_str()) {
                    edges.push(CanvasEdge {
                        from: node_id("file", path),
                        to: node_id("file", parent),
                        label: Some("subtask".to_string()),
                    });
                }
            }
        }
    }
    edges
}

/// Edges between the board's cards from body links or link properties, one
/// per source, target, and label; self-links are dropped.
fn canvas_edges(
    config: &Map<String, Value>,
    rows: &[BasesRow],
    pinned: &[BasesRow],
    body_links: &HashMap<String, Vec<String>>,
) -> Vec<CanvasEdge> {
    let mode = edge_mode(config);
    if mode == "none" {
        return Vec::new();
    }
    // A link target names a card by path or by file name.
    let mut by_name: HashMap<String, Option<&str>> = HashMap::new();
    let mut by_path: HashMap<String, &str> = HashMap::new();
    for row in rows.iter().chain(pinned) {
        let path = row.document_path.trim_end_matches(".md").to_string();
        by_path.insert(path.to_lowercase(), &row.document_path);
        by_name
            .entry(row.file_name.to_lowercase())
            .and_modify(|found| *found = None)
            .or_insert(Some(&row.document_path));
    }
    let resolve = |target: &str| -> Option<&str> {
        let key = target.to_lowercase();
        by_path
            .get(&key)
            .copied()
            .or_else(|| by_name.get(&key).copied().flatten())
    };
    let mut sources: Vec<(String, Option<String>)> = Vec::new();
    if matches!(mode, "properties" | "all") {
        for key in edge_properties(config) {
            let label = key.strip_prefix("note.").unwrap_or(&key).to_string();
            sources.push((key, Some(label)));
        }
    }
    let cards: HashSet<&str> = rows
        .iter()
        .chain(pinned)
        .map(|row| row.document_path.as_str())
        .collect();
    let mut seen = HashSet::new();
    let mut edges = Vec::new();
    let mut push = |edge: CanvasEdge| {
        if seen.insert((edge.from.clone(), edge.to.clone(), edge.label.clone())) {
            edges.push(edge);
        }
    };
    for row in rows.iter().chain(pinned) {
        if draws_link_edges(config) {
            let targets = body_links.get(&row.document_path).into_iter().flatten();
            for target in targets {
                if target != &row.document_path && cards.contains(target.as_str()) {
                    push(CanvasEdge {
                        from: node_id("file", &row.document_path),
                        to: node_id("file", target),
                        label: None,
                    });
                }
            }
        }
        for (key, label) in &sources {
            for target in link_targets(&row_value(row, key)) {
                let Some(target) = resolve(&target) else {
                    continue;
                };
                if target == row.document_path {
                    continue;
                }
                push(CanvasEdge {
                    from: node_id("file", &row.document_path),
                    to: node_id("file", target),
                    label: label.clone(),
                });
            }
        }
    }
    edges
}

// ── Drawing ──────────────────────────────────────────────────────────────────

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn clip(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(chars.saturating_sub(1)).collect();
    clipped.push('…');
    clipped
}

const CANVAS_CSS: &str = ".cb-frame{fill:var(--background-secondary,var(--bg,#f6f6f6));stroke:var(--background-modifier-border,var(--border-strong,#ccc))}.cb-card{fill:var(--background-primary,var(--bg,#fff));stroke:var(--background-modifier-border,var(--border-strong,#bbb))}.cb-text{fill:var(--background-primary-alt,var(--bg,#fffbe6));stroke:var(--background-modifier-border,var(--border-strong,#ccc))}.cb-title{fill:var(--text-normal,var(--text,#222));font-weight:600}.cb-body{fill:var(--text-normal,var(--text,#222))}.cb-muted{fill:var(--text-muted,var(--muted,#666))}.cb-edge{stroke:var(--text-muted,var(--muted,#888))}.cb-arrow{fill:var(--text-muted,var(--muted,#888))}";

/// A board as a static SVG: frames, cards (linked to their notes where
/// `href` knows them), text cards, and edges.
#[must_use]
#[allow(clippy::too_many_lines)] // one drawing pass: frames, edges, cards
pub fn render_canvas_svg(canvas: &BasesCanvas, href: &dyn Fn(&str) -> Option<String>) -> String {
    const MARGIN: f64 = 20.0;
    let right = canvas
        .nodes
        .iter()
        .map(|node| node.x + node.width)
        .fold(0.0_f64, f64::max);
    let bottom = canvas
        .nodes
        .iter()
        .map(|node| node.y + node.height)
        .fold(0.0_f64, f64::max);
    let (width, height) = (right + 2.0 * MARGIN, bottom + 2.0 * MARGIN);
    let marker = format!(
        "cb{}",
        node_hash(&serde_json::to_string(canvas).unwrap_or_default())
    );
    let mut out = format!(
        "<figure class=\"bases-canvas\"><svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"{x} {y} {width} {height}\" style=\"max-width:100%;height:auto\" width=\"{width}\" role=\"img\" aria-label=\"Canvas\" font-family=\"sans-serif\" font-size=\"13\"><style>{CANVAS_CSS}</style><defs><marker id=\"{marker}\" viewBox=\"0 0 10 10\" refX=\"10\" refY=\"5\" markerWidth=\"8\" markerHeight=\"8\" orient=\"auto-start-reverse\"><path d=\"M0,0L10,5L0,10z\" class=\"cb-arrow\" fill=\"#888\"/></marker></defs>",
        x = -MARGIN,
        y = -MARGIN,
    );
    let nodes: BTreeMap<&str, &CanvasNode> = canvas
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node))
        .collect();
    for node in canvas
        .nodes
        .iter()
        .filter(|node| node.kind == CanvasNodeKind::Group)
    {
        let stroke = node
            .color
            .as_deref()
            .map_or_else(String::new, |color| format!(" style=\"stroke:{color}\""));
        let _ = write!(
            out,
            "<g><rect x=\"{:.0}\" y=\"{:.0}\" width=\"{:.0}\" height=\"{:.0}\" rx=\"10\" class=\"cb-frame\" fill=\"#f6f6f6\" stroke=\"#ccc\"{stroke}/>",
            node.x, node.y, node.width, node.height,
        );
        // A zone is tinted with its colour, or the accent colour.
        let count = node.count.unwrap_or(0).to_string();
        let count_x = node.x + node.width - PADDING;
        if node.zone {
            let tint = node
                .zone_color
                .as_deref()
                .map_or_else(String::new, |color| {
                    format!(" style=\"fill:{color};stroke:{color}\"")
                });
            let _ = write!(
                out,
                "<rect x=\"{:.0}\" y=\"{:.0}\" width=\"{:.0}\" height=\"{:.0}\" rx=\"10\" class=\"cb-zone\" fill=\"#7f6df2\" stroke=\"#7f6df2\" fill-opacity=\"0.12\" stroke-opacity=\"0.6\"{tint}/>",
                node.x, node.y, node.width, node.height,
            );
            #[allow(clippy::cast_precision_loss)]
            let right = count_x - 7.0 * count.chars().count() as f64 - 8.0;
            pill(
                &mut out,
                right - pill_width("Zone"),
                node.y + 27.0,
                "Zone",
                node.zone_color.as_deref(),
                true,
            );
        }
        let _ = write!(
            out,
            "<text x=\"{:.0}\" y=\"{:.0}\" class=\"cb-title\" fill=\"#222\">{}</text><text x=\"{count_x:.0}\" y=\"{:.0}\" text-anchor=\"end\" class=\"cb-muted\" fill=\"#666\">{count}</text></g>",
            node.x + PADDING,
            node.y + 27.0,
            escape(&clip(&node.title, 40)),
            node.y + 27.0,
        );
    }
    // Edges between the same two cards, either way, are spread apart.
    let mut pairs: HashMap<(&str, &str), usize> = HashMap::new();
    for edge in &canvas.edges {
        let key = if edge.from < edge.to {
            (edge.from.as_str(), edge.to.as_str())
        } else {
            (edge.to.as_str(), edge.from.as_str())
        };
        *pairs.entry(key).or_default() += 1;
    }
    let mut drawn: HashMap<(&str, &str), usize> = HashMap::new();
    for edge in &canvas.edges {
        let (Some(from), Some(to)) = (nodes.get(edge.from.as_str()), nodes.get(edge.to.as_str()))
        else {
            continue;
        };
        let key = if edge.from < edge.to {
            (edge.from.as_str(), edge.to.as_str())
        } else {
            (edge.to.as_str(), edge.from.as_str())
        };
        let count = pairs.get(&key).copied().unwrap_or(1);
        let index = drawn.entry(key).or_default();
        #[allow(clippy::cast_precision_loss)]
        let offset = (*index as f64 - (count as f64 - 1.0) / 2.0) * 10.0;
        *index += 1;
        let ((mut x1, mut y1), (mut x2, mut y2)) = edge_ends(from, to);
        let length = (x2 - x1).hypot(y2 - y1);
        if length > 0.0 {
            // Perpendicular, the same side whichever way the edge runs.
            let sign = if edge.from < edge.to { 1.0 } else { -1.0 };
            let (nx, ny) = (-(y2 - y1) / length * sign, (x2 - x1) / length * sign);
            x1 += nx * offset;
            x2 += nx * offset;
            y1 += ny * offset;
            y2 += ny * offset;
        }
        let from_title = from.title.as_str();
        let to_title = to.title.as_str();
        let tooltip = match &edge.label {
            Some(label) => format!("{from_title} → {to_title} ({label})"),
            None => format!("{from_title} → {to_title}"),
        };
        let _ = write!(
            out,
            "<g><title>{}</title><line x1=\"{x1:.0}\" y1=\"{y1:.0}\" x2=\"{x2:.0}\" y2=\"{y2:.0}\" class=\"cb-edge\" stroke=\"#888\" stroke-width=\"1.5\" marker-end=\"url(#{marker})\"/>",
            escape(&tooltip)
        );
        // A label only where the edge has room for it.
        if let Some(label) = edge.label.as_ref().filter(|_| length >= 80.0) {
            let _ = write!(
                out,
                "<text x=\"{:.0}\" y=\"{:.0}\" text-anchor=\"middle\" class=\"cb-muted\" fill=\"#666\" font-size=\"11\">{}</text>",
                f64::midpoint(x1, x2),
                f64::midpoint(y1, y2) - 4.0,
                escape(label)
            );
        }
        out.push_str("</g>");
    }
    for node in canvas
        .nodes
        .iter()
        .filter(|node| node.kind != CanvasNodeKind::Group)
    {
        let class = if node.kind == CanvasNodeKind::Text {
            "cb-text"
        } else {
            "cb-card"
        };
        let task = node.task.as_ref();
        // A tracked task's card is outlined green unless it has a colour.
        let stroke = node
            .color
            .as_deref()
            .or_else(|| task.filter(|task| task.tracking).map(|_| "#08b94e"))
            .map_or_else(String::new, |color| {
                format!(" style=\"stroke:{color};stroke-width:3\"")
            });
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let chars = ((node.width - 24.0) / 7.0).max(4.0) as usize;
        let mut body = format!(
            "<rect x=\"{:.0}\" y=\"{:.0}\" width=\"{:.0}\" height=\"{:.0}\" rx=\"8\" class=\"{class}\" fill=\"#fff\" stroke=\"#bbb\"{stroke}/>",
            node.x, node.y, node.width, node.height
        );
        let text_x = node.x + 12.0;
        if node.kind == CanvasNodeKind::File {
            let title_chars = if node.pinned {
                chars.saturating_sub(9)
            } else {
                chars
            };
            // A completed task's title is struck through.
            let (title_class, title_style) = if task.is_some_and(|task| task.completed) {
                (
                    "cb-muted",
                    " fill=\"#666\" font-weight=\"600\" text-decoration=\"line-through\"",
                )
            } else {
                ("cb-title", " fill=\"#222\"")
            };
            let _ = write!(
                body,
                "<text x=\"{text_x:.0}\" y=\"{:.0}\" class=\"{title_class}\"{title_style}>{}</text>",
                node.y + 22.0,
                escape(&clip(&node.title, title_chars))
            );
            if node.pinned {
                pill(
                    &mut body,
                    node.x + node.width - 12.0 - pill_width("Pinned"),
                    node.y + 22.0,
                    "Pinned",
                    None,
                    false,
                );
            }
            let path = node.path.as_deref().unwrap_or("");
            let _ = write!(
                    body,
                    "<text x=\"{text_x:.0}\" y=\"{:.0}\" class=\"cb-muted\" fill=\"#666\" font-size=\"11\">{}</text>",
                    node.y + 38.0,
                    escape(&clip(path, chars + 2))
                );
            // Task badges, wrapped, then the properties.
            let mut top = node.y + 58.0;
            if let Some(task) = task.filter(|task| !task.badges.is_empty()) {
                let mut x = text_x;
                for badge in &task.badges {
                    let text = if badge.value == badge.label {
                        badge.label.clone()
                    } else {
                        format!("{} {}", badge.label, badge.value)
                    };
                    let text = clip(&text, chars.saturating_sub(2));
                    let width = pill_width(&text);
                    if x > text_x && x + width > node.x + node.width - 12.0 {
                        x = text_x;
                        top += 20.0;
                    }
                    let color = badge.color.as_deref().unwrap_or(match badge.tone {
                        Some(BadgeTone::Danger) => "#e93147",
                        Some(BadgeTone::Muted) => "#999999",
                        Some(BadgeTone::Success) => "#08b94e",
                        Some(BadgeTone::Warning) => "#e0ac00",
                        None => "#888888",
                    });
                    pill(&mut body, x, top, &text, Some(color), false);
                    x += width + 5.0;
                }
                top += 22.0;
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let lines = ((node.y + node.height - top + 8.0) / 17.0).max(0.0) as usize;
            for (index, property) in node.properties.iter().take(lines).enumerate() {
                #[allow(clippy::cast_precision_loss)]
                let y = top + 17.0 * index as f64;
                let _ = write!(
                        body,
                        "<text x=\"{text_x:.0}\" y=\"{y:.0}\" font-size=\"12\"><tspan class=\"cb-muted\" fill=\"#666\">{}: </tspan><tspan class=\"cb-body\" fill=\"#222\">{}</tspan></text>",
                        escape(&property.name),
                        escape(&clip(&property.value, chars.saturating_sub(property.name.chars().count() + 2)))
                    );
            }
            let card = format!("<g><title>{}</title>{body}</g>", escape(path));
            match node.path.as_deref().and_then(href) {
                Some(url) => {
                    let _ = write!(out, "<a href=\"{}\">{card}</a>", escape(&url));
                }
                None => out.push_str(&card),
            }
        } else {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let lines = ((node.height - 50.0) / 17.0).max(0.0) as usize;
            for (index, line) in node.title.lines().take(lines + 2).enumerate() {
                #[allow(clippy::cast_precision_loss)]
                let y = node.y + 24.0 + 17.0 * index as f64;
                let _ = write!(
                        body,
                        "<text x=\"{text_x:.0}\" y=\"{y:.0}\" class=\"cb-body\" fill=\"#222\">{}</text>",
                        escape(&clip(line, chars))
                    );
            }
            let _ = write!(out, "<g>{body}</g>");
        }
    }
    out.push_str("</svg></figure>");
    out
}

/// A pill's width for `text` at 11px.
fn pill_width(text: &str) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let chars = text.chars().count() as f64;
    chars * 6.2 + 16.0
}

/// A rounded badge with a coloured dot, its text's baseline at `y`.
fn pill(out: &mut String, x: f64, y: f64, text: &str, color: Option<&str>, zone: bool) {
    let width = pill_width(text);
    let color = color.unwrap_or(if zone { "#7f6df2" } else { "#888888" });
    let _ = write!(
        out,
        "<g class=\"cb-pill\"><rect x=\"{x:.0}\" y=\"{:.0}\" width=\"{width:.0}\" height=\"16\" rx=\"8\" fill=\"{color}\" fill-opacity=\"0.12\" stroke=\"{color}\" stroke-opacity=\"0.4\"/><circle cx=\"{:.0}\" cy=\"{:.0}\" r=\"3\" fill=\"{color}\"/><text x=\"{:.0}\" y=\"{:.0}\" font-size=\"11\" class=\"cb-body\" fill=\"#222\">{}</text></g>",
        y - 12.0,
        x + 7.0,
        y - 4.0,
        x + 13.0,
        y,
        escape(text)
    );
}

/// An edge's ends: the facing sides' midpoints, left and right when the
/// cards are further apart across than down, else top and bottom.
fn edge_ends(from: &CanvasNode, to: &CanvasNode) -> ((f64, f64), (f64, f64)) {
    let center = |node: &CanvasNode| (node.x + node.width / 2.0, node.y + node.height / 2.0);
    let ((fx, fy), (tx, ty)) = (center(from), center(to));
    if (tx - fx).abs() >= (ty - fy).abs() {
        let (from_x, to_x) = if tx >= fx {
            (from.x + from.width, to.x)
        } else {
            (from.x, to.x + to.width)
        };
        ((from_x, fy), (to_x, ty))
    } else {
        let (from_y, to_y) = if ty >= fy {
            (from.y + from.height, to.y)
        } else {
            (from.y, to.y + to.height)
        };
        ((fx, from_y), (tx, to_y))
    }
}

/// A board as text: each frame's cards with their properties, the cards
/// outside frames, text cards, then the edges.
#[must_use]
pub fn render_canvas_text(canvas: &BasesCanvas) -> String {
    let mut out = String::new();
    let titles: HashMap<&str, &str> = canvas
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node.title.as_str()))
        .collect();
    let inside = |frame: &CanvasNode, node: &CanvasNode| {
        let (x, y) = (node.x + node.width / 2.0, node.y + node.height / 2.0);
        frame.x <= x && x <= frame.x + frame.width && frame.y <= y && y <= frame.y + frame.height
    };
    let frames: Vec<&CanvasNode> = canvas
        .nodes
        .iter()
        .filter(|node| node.kind == CanvasNodeKind::Group)
        .collect();
    let cards: Vec<&CanvasNode> = canvas
        .nodes
        .iter()
        .filter(|node| node.kind != CanvasNodeKind::Group)
        .collect();
    let write_card = |out: &mut String, node: &CanvasNode, indent: &str| {
        let mut line = match node.kind {
            CanvasNodeKind::Text => format!("[text] {}", node.title.lines().next().unwrap_or("")),
            _ => node.title.clone(),
        };
        if node.pinned {
            line.push_str(" [pinned]");
        }
        if let Some(task) = &node.task {
            if task.completed {
                line.push_str(" [done]");
            }
            for badge in &task.badges {
                if badge.value == badge.label
                    || matches!(badge.kind, TaskBadgeKind::Status | TaskBadgeKind::Priority)
                {
                    let _ = write!(line, " [{}]", badge.label);
                } else {
                    let _ = write!(line, " [{}: {}]", badge.label, badge.value);
                }
            }
        }
        let properties: Vec<String> = node
            .properties
            .iter()
            .map(|property| format!("{}: {}", property.name, property.value))
            .collect();
        if properties.is_empty() {
            let _ = writeln!(out, "{indent}- {line}");
        } else {
            let _ = writeln!(out, "{indent}- {line} ({})", properties.join(", "));
        }
    };
    let mut placed = HashSet::new();
    for frame in &frames {
        let zone = if frame.zone { " [zone]" } else { "" };
        let _ = writeln!(out, "{} ({}){zone}", frame.title, frame.count.unwrap_or(0));
        for card in cards.iter().filter(|card| inside(frame, card)) {
            if placed.insert(card.id.as_str()) {
                write_card(&mut out, card, "  ");
            }
        }
    }
    for card in cards
        .iter()
        .filter(|card| !placed.contains(card.id.as_str()))
    {
        write_card(&mut out, card, "");
    }
    if !canvas.edges.is_empty() {
        out.push_str("Links:\n");
        for edge in &canvas.edges {
            let from = titles.get(edge.from.as_str()).copied().unwrap_or("?");
            let to = titles.get(edge.to.as_str()).copied().unwrap_or("?");
            match &edge.label {
                Some(label) => {
                    let _ = writeln!(out, "  {from} → {to} ({label})");
                }
                None => {
                    let _ = writeln!(out, "  {from} → {to}");
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(path: &str, cells: Value, group: Option<Value>) -> BasesRow {
        BasesRow {
            document_path: path.to_string(),
            file_name: path
                .rsplit('/')
                .next()
                .unwrap_or(path)
                .trim_end_matches(".md")
                .to_string(),
            file_ext: "md".to_string(),
            file_mtime: 0,
            properties: json!({}),
            formulas: BTreeMap::new(),
            cells: match cells {
                Value::Object(cells) => cells.into_iter().collect(),
                other => panic!("cells must be an object: {other}"),
            },
            group_value: group,
            wb: None,
        }
    }

    fn board(config: &Value, columns: &[String], grouped: bool, rows: &[BasesRow]) -> BasesCanvas {
        board_with(config, columns, grouped, rows, &[], &HashMap::new())
    }

    fn board_with(
        config: &Value,
        columns: &[String],
        grouped: bool,
        rows: &[BasesRow],
        pinned: &[BasesRow],
        tasks: &HashMap<String, CanvasTask>,
    ) -> BasesCanvas {
        let Value::Object(config) = config else {
            panic!("config must be an object")
        };
        let display = |key: &str| key.trim_start_matches("note.").to_string();
        // A test row lists its body links' paths in a `body_links` cell.
        let body_links = rows
            .iter()
            .chain(pinned)
            .filter_map(|row| {
                let links = row.cells.get("body_links")?.as_array()?;
                let paths = links.iter().filter_map(Value::as_str).map(String::from);
                Some((row.document_path.clone(), paths.collect()))
            })
            .collect();
        build_canvas(
            &CanvasViewContext {
                view_name: Some("Board"),
                config,
                columns,
                group_by: grouped.then_some("note.status"),
                display_name: &display,
                pinned,
                tasks,
                tasknotes: &TaskNotesConfig::default(),
                body_links: &body_links,
            },
            rows,
        )
    }

    #[test]
    fn node_ids_hash_paths_as_the_plugin_does() {
        // The plugin's starter board.
        assert_eq!(
            node_id("file", "Canvas Bases/Demo/Arrange the board.md"),
            "canvas-bases-file-1l8qzm"
        );
        assert_eq!(node_hash(""), "ztntfp");
    }

    #[test]
    fn grouped_columns_get_frames_and_stored_positions_win() {
        let rows = [
            row("a.md", json!({"note.status": "todo"}), Some(json!("todo"))),
            row("b.md", json!({"note.status": "todo"}), Some(json!("todo"))),
            row("c.md", json!({"note.status": null}), Some(json!("doing"))),
        ];
        let columns = ["file.name".to_string(), "note.status".to_string()];
        let c_id = node_id("file", "c.md");
        let config = json!({"canvasBasesNodePositions": {
            c_id.clone(): {"x": 900, "y": 40, "width": 200, "height": 100, "color": "4"}}});
        let canvas = board(&config, &columns, true, &rows);
        let frames: Vec<(&str, f64, f64, f64, f64)> = canvas
            .nodes
            .iter()
            .filter(|node| node.kind == CanvasNodeKind::Group)
            .map(|node| (node.title.as_str(), node.x, node.y, node.width, node.height))
            .collect();
        // Side by side: 320 + 36 wide, 42 + 36 + two 160 cards + 16 high.
        assert_eq!(
            frames,
            [
                ("todo", 0.0, 0.0, 356.0, 414.0),
                ("doing", 404.0, 0.0, 356.0, 238.0)
            ]
        );
        let b = canvas
            .nodes
            .iter()
            .find(|node| node.path.as_deref() == Some("b.md"))
            .unwrap();
        assert_eq!((b.x, b.y), (18.0, 236.0));
        assert_eq!(
            b.properties,
            [CanvasProperty {
                name: "status".into(),
                value: "todo".into()
            }]
        );
        let c = canvas.nodes.iter().find(|node| node.id == c_id).unwrap();
        assert_eq!((c.x, c.y, c.width, c.height), (900.0, 40.0, 200.0, 100.0));
        assert!(c.stored);
        assert_eq!(c.color.as_deref(), Some("#08b94e"));
        assert_eq!(c.properties[0].value, "Empty");

        let text = render_canvas_text(&canvas);
        assert!(text.starts_with("todo (2)\n  - a (status: todo)\n  - b (status: todo)\ndoing (1)\n- c (status: Empty)\n"), "{text}");
    }

    #[test]
    fn ungrouped_layouts_and_extra_cards() {
        let rows: Vec<BasesRow> = (0..5)
            .map(|n| row(&format!("n{n}.md"), json!({}), None))
            .collect();
        let at = |canvas: &BasesCanvas, path: &str| {
            let node = canvas
                .nodes
                .iter()
                .find(|node| node.path.as_deref() == Some(path))
                .unwrap();
            (node.x, node.y)
        };
        let column = board(&json!({}), &[], false, &rows);
        assert_eq!(at(&column, "n4.md"), (0.0, 704.0));
        let grid = board(
            &json!({"canvasBasesLayout": "grid", "canvasBasesNodeWidth": 200}),
            &[],
            false,
            &rows,
        );
        assert_eq!(at(&grid, "n4.md"), (216.0, 176.0));
        let rows_layout = board(&json!({"canvasBasesLayout": "rows"}), &[], false, &rows);
        assert_eq!(at(&rows_layout, "n4.md"), (0.0, 176.0));
        assert!(column
            .nodes
            .iter()
            .all(|node| node.kind == CanvasNodeKind::File));

        let config = json!({"canvasBasesTextCards": [{"id": "t1", "text": "Remember\nthis"}],
            "canvasBasesManualGroups": [{"id": "g", "label": "Later"}]});
        let canvas = board(&config, &[], false, &rows[..1]);
        let text = canvas
            .nodes
            .iter()
            .find(|node| node.kind == CanvasNodeKind::Text)
            .unwrap();
        let group = canvas
            .nodes
            .iter()
            .find(|node| node.kind == CanvasNodeKind::Group)
            .unwrap();
        // Manual frames hold one card and the gap below it.
        assert_eq!(
            (group.title.as_str(), group.y, group.width, group.height),
            ("Later", 208.0, 356.0, 254.0)
        );
        assert_eq!(group.count, Some(0));
        assert_eq!(
            (text.y, text.width, text.height),
            (208.0 + 254.0 + 48.0, 320.0, 160.0)
        );
        assert_eq!(text.id, node_id("text", "t1"));
    }

    #[test]
    fn edges_come_from_links_and_properties() {
        let rows = [
            row(
                "Board/Plan.md",
                json!({"body_links": ["Board/Ship.md", "Board/Design.md", "Board/Ship.md", "Board/Plan.md", "Elsewhere.md"],
                "note.blocks": "[[Board/Ship]]"}),
                None,
            ),
            row("Board/Design.md", json!({"body_links": []}), None),
            row("Board/Ship.md", json!({"note.blocks": ["Design"]}), None),
        ];
        let config = json!({"canvasBasesEdgeMode": "all", "canvasBasesEdgeProperties": "blocks"});
        let keys = canvas_value_keys(config.as_object().unwrap(), &[]);
        assert_eq!(keys, ["note.blocks"]);
        let canvas = board(&config, &[], false, &rows);
        let text = render_canvas_text(&canvas);
        assert!(text.ends_with("Links:\n  Plan → Ship\n  Plan → Design\n  Plan → Ship (blocks)\n  Ship → Design (blocks)\n"), "{text}");

        let svg = render_canvas_svg(&canvas, &|path| Some(format!("/{path}")));
        assert!(
            svg.starts_with("<figure class=\"bases-canvas\"><svg"),
            "{svg}"
        );
        assert_eq!(svg.matches("<line ").count(), 4, "{svg}");
        assert!(
            svg.contains("<a href=\"/Board/Plan.md\"><g><title>Board/Plan.md</title>"),
            "{svg}"
        );
        assert!(
            svg.contains(">blocks</text>"),
            "a long edge is labelled: {svg}"
        );
        assert!(
            svg.contains("<title>Ship → Design (blocks)</title>"),
            "{svg}"
        );
        assert_eq!(
            svg.matches(">blocks</text>").count(),
            1,
            "a short one is not: {svg}"
        );
        // Stacked in one column, so the edges run bottom to top.
        let none = board(&json!({}), &[], false, &rows);
        assert!(none.edges.is_empty());
    }

    #[test]
    fn pinned_notes_and_zones_join_the_board() {
        assert_eq!(
            pinned_note_paths(
                json!({"canvasBasesManualNotePaths": "p.md, a.md\np.md,"})
                    .as_object()
                    .unwrap()
            ),
            ["p.md", "a.md"]
        );
        let rows = [
            row("a.md", json!({}), Some(json!("todo"))),
            row("b.md", json!({}), Some(json!("todo"))),
            row("c.md", json!({}), Some(json!("doing"))),
        ];
        let pinned = [row("p.md", json!({"body_links": ["a.md"]}), None)];
        let config = json!({
            "canvasBasesEdgeMode": "wikilinks",
            "canvasBasesZones": [
                {"origin": "bases", "property": "status", "value": "todo", "color": "#FF0000"},
                {"origin": "custom", "id": "review", "action": "completeTask", "color": "#00ff00"},
                {"origin": "custom", "action": "completeTask"}
            ]
        });
        let canvas = board_with(
            &config,
            &["note.status".to_string()],
            true,
            &rows,
            &pinned,
            &HashMap::new(),
        );
        let frame = |title: &str| {
            canvas
                .nodes
                .iter()
                .find(|node| node.kind == CanvasNodeKind::Group && node.title == title)
                .unwrap_or_else(|| panic!("no frame {title}"))
        };
        assert!(frame("todo").zone);
        assert_eq!(frame("todo").zone_color.as_deref(), Some("#ff0000"));
        assert!(!frame("doing").zone);
        // Below the tallest frame (414): the default pinned frame, then the
        // custom zone, labelled "Zone" without a label of its own.
        let pins = frame("Pinned notes");
        assert_eq!((pins.x, pins.y, pins.count), (0.0, 462.0, Some(1)));
        assert!(!pins.zone);
        let review = frame("Zone");
        assert_eq!((review.y, review.count), (462.0 + 254.0 + 48.0, Some(0)));
        assert_eq!(review.zone_color.as_deref(), Some("#00ff00"));
        let card = canvas
            .nodes
            .iter()
            .find(|node| node.path.as_deref() == Some("p.md"))
            .unwrap();
        assert_eq!((card.x, card.y, card.pinned), (18.0, 522.0, true));
        assert!(card.properties.is_empty());
        assert_eq!(
            canvas.edges,
            [CanvasEdge {
                from: node_id("file", "p.md"),
                to: node_id("file", "a.md"),
                label: None
            }]
        );
        let text = render_canvas_text(&canvas);
        assert!(text.starts_with("todo (2) [zone]\n"), "{text}");
        assert!(
            text.contains("Pinned notes (1)\n  - p [pinned]\nZone (0) [zone]\n"),
            "{text}"
        );
        let svg = render_canvas_svg(&canvas, &|_| None);
        assert_eq!(
            svg.matches(">Zone</text>").count(),
            3,
            "two zone badges and a title: {svg}"
        );
        assert!(svg.contains(">Pinned</text>"), "{svg}");
        assert!(
            svg.contains("style=\"fill:#ff0000;stroke:#ff0000\""),
            "{svg}"
        );

        // Listing manual frames replaces the default one.
        let config = json!({"canvasBasesManualGroups": [{"id": "later", "label": " "}]});
        let canvas = board_with(&config, &[], false, &rows[..1], &pinned, &HashMap::new());
        let frames: Vec<&str> = canvas
            .nodes
            .iter()
            .filter(|node| node.kind == CanvasNodeKind::Group)
            .map(|node| node.title.as_str())
            .collect();
        assert_eq!(frames, ["Pinned notes"]);
        assert_eq!(canvas.nodes[0].id, node_id("manual-group", "later"));
    }

    fn tasks() -> HashMap<String, CanvasTask> {
        let notes = [
            (
                "t/a.md",
                json!({"tags": ["task"], "status": "in-progress", "priority": "high",
                "due": "2026-01-01", "blockedBy": ["[[b]]"], "projects": ["[[p]]"],
                "timeEntries": [{"startTime": "2026-06-01T08:00:00Z"},
                    {"startTime": "2026-05-01T08:00:00Z", "endTime": "2026-05-01T09:30:00Z"}]}),
            ),
            (
                "t/b.md",
                json!({"tags": ["task"], "status": "open", "priority": "normal",
                "title": "Bee task", "timeEstimate": 45}),
            ),
            (
                "t/p.md",
                json!({"tags": ["task"], "status": "done", "priority": "low"}),
            ),
            (
                "t/c.md",
                json!({"tags": ["task"], "status": "open", "priority": "low",
                "blockedBy": [{"uid": "[[p]]", "reltype": "FINISHTOSTART"}]}),
            ),
            ("notes/n.md", json!({"status": "open"})),
        ];
        let sources: Vec<(String, String, Value)> = notes
            .iter()
            .map(|(path, frontmatter)| {
                let name = path.rsplit('/').next().unwrap().trim_end_matches(".md");
                ((*path).to_string(), name.to_string(), frontmatter.clone())
            })
            .collect();
        let resolve = |_: &str, target: &str| {
            sources
                .iter()
                .find(|(_, name, _)| name == target)
                .map(|(path, _, _)| path.clone())
        };
        canvas_tasks(
            &TaskNotesConfig::default(),
            sources.iter().map(|(path, name, frontmatter)| TaskSource {
                path,
                file_name: name,
                frontmatter,
            }),
            &resolve,
            Date::constant(2026, 6, 1),
            1_780_311_600_000, // 2026-06-01T11:00:00Z
        )
    }

    #[test]
    fn tasknotes_tasks_read_state_from_the_vault() {
        let tasks = tasks();
        assert_eq!(tasks.len(), 4, "only task notes");
        let a = &tasks["t/a.md"];
        assert!(a.blocked && a.tracking && !a.completed);
        assert_eq!(
            (a.status.label.as_str(), a.status.color.as_deref()),
            ("In progress", Some("#0066cc"))
        );
        assert_eq!(a.priority.label, "High");
        let kinds: Vec<(TaskBadgeKind, &str, Option<BadgeTone>)> = a
            .badges
            .iter()
            .map(|badge| (badge.kind, badge.value.as_str(), badge.tone))
            .collect();
        assert_eq!(
            kinds,
            [
                (
                    TaskBadgeKind::ActiveTimeTracking,
                    "Active",
                    Some(BadgeTone::Success)
                ),
                (TaskBadgeKind::Due, "2026-01-01", Some(BadgeTone::Danger)),
                (
                    TaskBadgeKind::IsBlocked,
                    "Blocked",
                    Some(BadgeTone::Warning)
                ),
                (TaskBadgeKind::TotalTrackedTime, "1h 30m", None),
            ]
        );
        assert_eq!(a.depends_on, ["t/b.md"]);
        assert_eq!(a.parents, ["t/p.md"]);
        let b = &tasks["t/b.md"];
        assert_eq!(b.title, "Bee task");
        assert!(b.blocking && !b.blocked);
        assert_eq!(
            b.badges.iter().map(|badge| badge.kind).collect::<Vec<_>>(),
            [TaskBadgeKind::IsBlocking, TaskBadgeKind::TimeEstimate]
        );
        assert_eq!(b.badges[1].value, "45m");
        let p = &tasks["t/p.md"];
        assert!(p.completed && !p.blocking);
        assert_eq!(p.status.tone, Some(BadgeTone::Success));
        assert_eq!(p.badges[0].kind, TaskBadgeKind::HasSubtasks);
        // A completed dependency does not block.
        assert!(!tasks["t/c.md"].blocked);
    }

    #[test]
    fn tasknotes_cards_show_badges_in_place_of_their_properties() {
        let tasks = tasks();
        let rows = [
            row(
                "t/a.md",
                json!({"note.status": "in-progress", "note.due": "2026-01-01", "note.other": "x"}),
                None,
            ),
            row(
                "t/b.md",
                json!({"note.status": "open", "note.due": null, "note.other": "y"}),
                None,
            ),
            row("t/p.md", json!({"note.status": "done"}), None),
            row("notes/n.md", json!({"note.status": "open"}), None),
        ];
        let columns = [
            "note.status".to_string(),
            "note.due".to_string(),
            "note.other".to_string(),
        ];
        let canvas = board_with(&json!({}), &columns, false, &rows, &[], &tasks);
        let text = render_canvas_text(&canvas);
        assert!(
            text.starts_with(concat!(
                "- a [In progress] [Tracking: Active] [Due: 2026-01-01] (other: x)\n",
                "- Bee task [Open] (due: Empty, other: y)\n",
                "- p [done] [Done] (due: Empty, other: Empty)\n",
                "- n (status: open, due: Empty, other: Empty)\n",
            )),
            "{text}"
        );
        // Dependencies by default: the blocking task points at the blocked one.
        assert!(
            text.ends_with("Links:\n  Bee task → a (blocks)\n"),
            "{text}"
        );
        let all = board_with(
            &json!({"canvasBasesTaskNotesRelationships": "all"}),
            &columns,
            false,
            &rows,
            &[],
            &tasks,
        );
        assert!(render_canvas_text(&all).ends_with("  Bee task → a (blocks)\n  a → p (subtask)\n"));
        let svg = render_canvas_svg(&canvas, &|_| None);
        assert!(svg.contains("text-decoration=\"line-through\""), "{svg}");
        assert!(svg.contains(">Due 2026-01-01</text>"), "{svg}");
        assert!(
            svg.contains("style=\"stroke:#08b94e;stroke-width:3\""),
            "tracking: {svg}"
        );

        // Off: plain cards, no task edges.
        let off = board_with(
            &json!({"canvasBasesTaskNotesMode": "off"}),
            &columns,
            false,
            &rows,
            &[],
            &tasks,
        );
        assert!(off.edges.is_empty());
        assert!(off.nodes.iter().all(|node| node.task.is_none()));
        let no_badges = board_with(
            &json!({"canvasBasesTaskNotesShowBadges": false}),
            &columns,
            false,
            &rows,
            &[],
            &tasks,
        );
        assert!(no_badges.nodes.iter().all(|node| node.task.is_none()));
        assert_eq!(no_badges.edges.len(), 1);
    }
}
