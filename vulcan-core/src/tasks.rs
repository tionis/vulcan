mod ast;
mod dates;
mod eval;
mod global_filter;
mod parse;
mod priority;
mod recurrence;
mod reminder;
mod toggle;

use std::fmt::{Display, Formatter};

use serde::Serialize;

use crate::cache::CacheDatabase;
use crate::paths::VaultPaths;
use crate::properties::PropertyError;
use crate::resolve_note_reference;

pub use ast::{
    TasksDateField, TasksDateRelation, TasksFilter, TasksPriorityRelation, TasksQuery,
    TasksQueryCommand, TasksTextField,
};
pub use eval::evaluate_tasks_query_with_note_index;
pub(crate) use eval::TaskRow;
pub use eval::{
    evaluate_parsed_tasks_query, evaluate_parsed_tasks_query_with_filter, evaluate_tasks_query,
    evaluate_tasks_query_with_filter, shape_tasks_query_result, TaskRowIndex, TasksQueryGroup,
    TasksQueryResult,
};
pub use global_filter::{strip_global_filter_from_output, tasks_query_source};
pub use parse::parse_tasks_query;
pub use priority::TasksPriorities;
pub(crate) use recurrence::{inject_task_recurrence_fields, task_recurrence_properties};
pub use recurrence::{
    next_recurrence_occurrence, parse_recurrence_text, parse_task_recurrence,
    task_recurrence_anchor, task_upcoming_occurrences, with_recurrence_start, TaskRecurrence,
};
pub use reminder::{
    extract_inline_reminder, inline_task_block_id, inline_task_title, parse_inline_reminder_value,
    set_inline_reminder, InlineReminderTime, INLINE_REMINDER_MARKER, INLINE_REMINDER_PROPERTY,
};
pub use toggle::{
    apply_inline_task_toggle, complete_inline_task_line, days_between, task_line_due_date,
    toggle_inline_task_line, InlineTaskToggle, RecurrencePlacement,
};

#[derive(Debug)]
pub enum TasksError {
    Parse(String),
    Property(PropertyError),
    Message(String),
}

impl Display for TasksError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Parse(message) | Self::Message(message) => f.write_str(message),
            Self::Property(error) => Display::fmt(error, f),
        }
    }
}

impl std::error::Error for TasksError {}

impl From<PropertyError> for TasksError {
    fn from(error: PropertyError) -> Self {
        Self::Property(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TasksBlockRecord {
    pub file: String,
    pub block_index: usize,
    pub line_number: i64,
    pub source: String,
}

pub fn load_tasks_blocks(
    paths: &VaultPaths,
    file: &str,
    block: Option<usize>,
) -> Result<Vec<TasksBlockRecord>, TasksError> {
    let resolved = resolve_note_reference(paths, file)
        .map_err(|error| TasksError::Message(error.to_string()))?;
    load_tasks_blocks_for_path(paths, &resolved.path, block)
}

pub fn load_tasks_blocks_with_guard(
    paths: &VaultPaths,
    file: &str,
    block: Option<usize>,
    guard: &dyn crate::PermissionGuard,
) -> Result<Vec<TasksBlockRecord>, TasksError> {
    let resolved = crate::graph::resolve_note_reference_with_guard(paths, file, guard)
        .map_err(|error| TasksError::Message(error.to_string()))?;
    load_tasks_blocks_for_path(paths, &resolved.path, block)
}

fn load_tasks_blocks_for_path(
    paths: &VaultPaths,
    path: &str,
    block: Option<usize>,
) -> Result<Vec<TasksBlockRecord>, TasksError> {
    let database =
        CacheDatabase::open(paths).map_err(|error| TasksError::Message(error.to_string()))?;
    let connection = database.connection();
    let mut statement = connection
        .prepare(
            "SELECT tasks_blocks.block_index, tasks_blocks.line_number, tasks_blocks.raw_text
             FROM tasks_blocks
             JOIN documents ON documents.id = tasks_blocks.document_id
             WHERE documents.path = ?1
             ORDER BY tasks_blocks.block_index",
        )
        .map_err(|error| TasksError::Message(error.to_string()))?;
    let rows = statement
        .query_map([path], |row| {
            let block_index = row.get::<_, i64>(0)?;
            Ok(TasksBlockRecord {
                file: path.to_string(),
                block_index: usize::try_from(block_index).unwrap_or_default(),
                line_number: row.get(1)?,
                source: row.get(2)?,
            })
        })
        .map_err(|error| TasksError::Message(error.to_string()))?;

    let mut blocks = Vec::new();
    for row in rows {
        blocks.push(row.map_err(|error| TasksError::Message(error.to_string()))?);
    }

    if let Some(requested_block) = block {
        return blocks
            .into_iter()
            .find(|candidate| candidate.block_index == requested_block)
            .map(|candidate| vec![candidate])
            .ok_or_else(|| {
                TasksError::Message(format!("no tasks block {requested_block} found in {path}"))
            });
    }

    if blocks.is_empty() {
        return Err(TasksError::Message(format!(
            "no tasks blocks found in {path}"
        )));
    }

    Ok(blocks)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use crate::{scan_vault, ScanMode};

    use super::*;

    #[test]
    fn guarded_tasks_blocks_resolve_only_readable_sources() {
        let temp = TempDir::new().unwrap();
        let paths = VaultPaths::new(temp.path());
        fs::create_dir_all(paths.vulcan_dir()).unwrap();
        fs::write(paths.config_file(), "[permissions.profiles.scoped]\nread = { allow = [\"tag:visible\"], deny = [\"tag:secret\"] }\n").unwrap();
        for (folder, tags, source) in [
            ("Public", "[visible]", "not done"),
            ("Private", "[visible, secret]", "hidden sentinel"),
        ] {
            fs::create_dir_all(temp.path().join(folder)).unwrap();
            fs::write(
                temp.path().join(folder).join("Dashboard.md"),
                format!("---\ntags: {tags}\naliases: [Review]\n---\n```tasks\n{source}\n```\n"),
            )
            .unwrap();
        }
        scan_vault(&paths, ScanMode::Full).unwrap();
        let guard = crate::ProfilePermissionGuard::new(
            &paths,
            crate::resolve_permission_profile(&paths, Some("scoped")).unwrap(),
        );
        for identifier in ["Dashboard", "Review", "Public/Dashboard.md"] {
            let blocks = load_tasks_blocks_with_guard(&paths, identifier, Some(0), &guard).unwrap();
            assert_eq!(blocks.len(), 1);
            assert_eq!(blocks[0].file, "Public/Dashboard.md");
            assert_eq!(blocks[0].source, "not done");
        }
        for block in [None, Some(0), Some(42)] {
            let error = load_tasks_blocks_with_guard(&paths, "Private/Dashboard.md", block, &guard)
                .unwrap_err();
            assert!(error.to_string().contains("note not found"));
            assert!(!error.to_string().contains("hidden sentinel"));
        }
    }

    #[test]
    fn load_tasks_blocks_reads_indexed_query_blocks() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
        fs::write(
            vault_root.join("Tasks.md"),
            concat!(
                "```tasks\n",
                "not done\n",
                "sort by due\n",
                "```\n\n",
                "```tasks\n",
                "done\n",
                "limit 3\n",
                "```\n"
            ),
        )
        .expect("note should be written");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let blocks = load_tasks_blocks(&paths, "Tasks", None).expect("tasks blocks should load");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].file, "Tasks.md");
        assert_eq!(blocks[0].block_index, 0);
        assert_eq!(blocks[0].line_number, 1);
        assert_eq!(blocks[0].source, "not done\nsort by due");
        assert_eq!(blocks[1].block_index, 1);
        assert_eq!(blocks[1].line_number, 6);
        assert_eq!(blocks[1].source, "done\nlimit 3");
    }

    #[test]
    fn load_tasks_blocks_filters_to_requested_block() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
        fs::write(
            vault_root.join("Tasks.md"),
            "```tasks\nnot done\n```\n\n```tasks\ndone\n```\n",
        )
        .expect("note should be written");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let blocks = load_tasks_blocks(&paths, "Tasks", Some(1)).expect("block should load");
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].block_index, 1);
        assert_eq!(blocks[0].source, "done");
    }

    #[test]
    fn load_tasks_blocks_errors_when_note_has_no_tasks_blocks() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
        fs::write(vault_root.join("Home.md"), "# Home\n").expect("note should be written");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let error = load_tasks_blocks(&paths, "Home", None).expect_err("loading should fail");
        assert_eq!(error.to_string(), "no tasks blocks found in Home.md");
    }
}
