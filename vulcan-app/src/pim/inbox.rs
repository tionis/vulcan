//! The task inbox of a `CalDAV` task-list source (`task_inbox` on its
//! route): on the route's owner device, each new open task of the list
//! becomes a `TaskNote` once, bound to the server task with a `reference`
//! binding, and the server task is then completed or deleted
//! (`docs/specs/calendars-and-contacts.md`, "Task lists").
//!
//! Order and idempotency:
//!
//! 1. A device-local ledger, keyed by the task's UID, records the note's
//!    planned path (`creating`) before the note is written, and `noted` once
//!    it is. A retry finds the note there (or, through its binding, in the
//!    vault) instead of writing a second one.
//! 2. The server write waits until the note is committed: in a Git vault the
//!    note must be tracked and unchanged against `HEAD` (auto-commit, batched
//!    or not, or a manual commit); outside Git, written is enough.
//! 3. The write is conditional on the replica's `ETag`. A 412 leaves the
//!    entry `noted` for the next run after a refresh; a task already gone
//!    counts as done. Only then is the entry `done`.
//!
//! The ledger lives in the operational state directory, outside the vault
//! and the rebuildable cache, so deleting the replica or `cache.db` never
//! makes a task come in twice.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::Timestamp;
use rusqlite::{params, Connection};
use serde::Serialize;
use vulcan_core::bindings::{BindingRelation, ExternalBinding};
use vulcan_core::config::{IntegrationConnectorConfig, TaskInboxAfterConfig, VaultConfig};
use vulcan_core::pim::contentline::Document;
use vulcan_core::pim::ical::{project, DateValue, Todo};
use vulcan_core::{PermissionGuard, ProfilePermissionGuard, VaultPaths};
use yaml_serde::Value as YamlValue;

use super::replica::{replica_path, Replica};
use crate::commit::{commit_outcome, head_revision, record_commit_failure, CommitOutcome};
use crate::tasks::{apply_task_add_in_folder, TaskAddRequest, TaskFieldAssignment};
use crate::AppError;

/// Writes to the server tasks of one source; the `CalDAV` client in
/// production, a fake in tests.
pub trait TaskServer {
    /// Marks the task at `href` completed with `body` if its `ETag` is still
    /// `etag`.
    fn complete(&self, href: &str, etag: Option<&str>, body: &str)
        -> Result<ServerWrite, AppError>;
    /// Deletes the task at `href` if its `ETag` is still `etag`.
    fn delete(&self, href: &str, etag: Option<&str>) -> Result<ServerWrite, AppError>;
}

/// What a conditional write to a server task came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerWrite {
    Applied,
    /// The task is no longer on the server.
    Gone,
    /// The task changed since the replica's `ETag` (412).
    Changed,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct InboxOptions {
    pub dry_run: bool,
    pub no_commit: bool,
}

/// What became of one server task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InboxItem {
    pub uid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// The task's note, once known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub note_action: NoteAction,
    pub server: ServerAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteAction {
    /// Created by this run (or planned, in a dry run).
    Created,
    /// A note bound to the task was already in the vault.
    Adopted,
    /// An earlier run created it.
    Existing,
    /// No note: the task was skipped or its note could not be written.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerAction {
    Completed,
    Deleted,
    /// It had already gone from the server.
    Gone,
    /// A dry run: would complete or delete it.
    Planned,
    /// The note is not committed yet; the next run writes the server task.
    WaitingForCommit,
    /// The server task changed since the last refresh; the next run after a
    /// refresh retries.
    Changed,
    Failed,
    /// Nothing to do on the server (skipped tasks).
    None,
}

/// The task inbox's run after a refresh (`RefreshReport::task_inbox`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum TaskInboxRun {
    Ran(TaskInboxReport),
    /// The run could not start (credentials, permissions, the ledger).
    Failed {
        error: String,
    },
}

/// The outcome of [`run_task_inbox`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskInboxReport {
    pub source: String,
    pub dry_run: bool,
    pub after: TaskInboxAfterConfig,
    /// The folder notes are created in.
    pub folder: String,
    pub items: Vec<InboxItem>,
    /// What became of the new notes; absent when nothing was written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<CommitOutcome>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
}

impl TaskInboxReport {
    /// Whether some item failed and needs attention.
    #[must_use]
    pub fn has_failures(&self) -> bool {
        self.items
            .iter()
            .any(|item| item.server == ServerAction::Failed)
    }
}

/// One open, non-recurring server task.
struct ServerTask {
    uid: String,
    href: String,
    etag: Option<String>,
    body: String,
    todo: Todo,
}

/// Runs the task inbox of source `name` once over its replica (refresh it
/// first). `guard` must read and write the source and write the folder;
/// `permission_profile` names it for commits. Live runs refuse anywhere but
/// the route's `owner_device`; dry runs write nothing and contact nobody.
#[allow(clippy::too_many_lines)]
pub fn run_task_inbox(
    paths: &VaultPaths,
    config: &VaultConfig,
    name: &str,
    guard: &ProfilePermissionGuard,
    permission_profile: Option<&str>,
    server: &dyn TaskServer,
    options: InboxOptions,
) -> Result<TaskInboxReport, AppError> {
    let route = config
        .integrations
        .routes
        .get(name)
        .filter(|route| route.connector == IntegrationConnectorConfig::Caldav)
        .ok_or_else(|| AppError::operation(format!("no CalDAV source named `{name}`")))?;
    let inbox = route.task_inbox.as_ref().ok_or_else(|| {
        AppError::operation(format!("source `{name}` has no `task_inbox` configured"))
    })?;
    if !options.dry_run {
        crate::integrations::ensure_route_owner(name, route)?;
    }
    guard.check_source_read(name).map_err(AppError::operation)?;
    guard
        .check_source_write(name)
        .map_err(AppError::operation)?;
    let folder = inbox.folder.as_deref().map_or_else(
        || {
            config
                .tasknotes
                .tasks_folder
                .trim_end_matches('/')
                .to_string()
        },
        |folder| folder.trim().trim_matches('/').to_string(),
    );
    let mut report = TaskInboxReport {
        source: name.to_string(),
        dry_run: options.dry_run,
        after: inbox.after,
        folder: folder.clone(),
        items: Vec::new(),
        commit: None,
        diagnostics: Vec::new(),
    };
    let Some(replica) = Replica::open_read_only(&replica_path(paths, name)) else {
        report.diagnostics.push(format!(
            "source `{name}` has not been refreshed on this device"
        ));
        return Ok(report);
    };
    let tasks = server_tasks(&replica, &mut report.diagnostics)?;
    let ledger = if options.dry_run {
        Ledger::open_read_only(paths, name)?
    } else {
        Some(Ledger::open(paths, name)?)
    };
    let entries = ledger
        .as_ref()
        .map(Ledger::entries)
        .transpose()?
        .unwrap_or_default();

    // Notes first.
    let before = head_revision(paths.vault_root());
    let mut written = Vec::new();
    let mut pending = Vec::new();
    for task in &tasks {
        let summary = task.todo.common.summary.clone();
        let entry = entries.get(&task.uid);
        if entry.is_some_and(|entry| entry.state == State::Done) {
            continue;
        }
        if task.todo.is_completed() && entry.is_none() {
            continue;
        }
        let mut item = InboxItem {
            uid: task.uid.clone(),
            summary,
            note: None,
            note_action: NoteAction::None,
            server: ServerAction::None,
            message: None,
        };
        let recorded = entry
            .filter(|entry| entry.state == State::Noted)
            .map(|entry| entry.note.clone());
        let resumed = entry
            .filter(|entry| entry.state == State::Creating)
            .map(|entry| entry.note.clone())
            .filter(|note| note_binds(paths, note, name, &task.uid));
        if let Some(note) = recorded {
            item.note = Some(note);
            item.note_action = NoteAction::Existing;
        } else if let Some(note) = resumed {
            // Written by a run that stopped before recording it.
            if let Some(ledger) = &ledger {
                ledger.set(&task.uid, &task.href, &note, State::Noted)?;
            }
            item.note = Some(note);
            item.note_action = NoteAction::Existing;
        } else if let Some(note) = super::meeting::bound_note(paths, name, &task.uid, None)? {
            if let Some(ledger) = ledger.as_ref().filter(|_| !options.dry_run) {
                ledger.set(&task.uid, &task.href, &note, State::Noted)?;
            }
            item.note = Some(note);
            item.note_action = NoteAction::Adopted;
        } else {
            match create_note(paths, config, name, task, &folder, guard, ledger.as_ref()) {
                Ok(note) => {
                    if !options.dry_run {
                        written.push(note.clone());
                    }
                    item.note = Some(note);
                    item.note_action = NoteAction::Created;
                }
                Err(error) => {
                    item.server = ServerAction::Failed;
                    item.message = Some(format!("the note could not be written: {error}"));
                    report.items.push(item);
                    continue;
                }
            }
        }
        pending.push((task, report.items.len()));
        report.items.push(item);
    }

    if !written.is_empty() {
        crate::scan::refresh_cache_for_paths(paths, &written).map_err(AppError::operation)?;
        let policy = crate::commit::AutoCommitPolicy::for_mutation(paths, options.no_commit);
        let (result, failure) = record_commit_failure(|| {
            policy.commit(
                paths,
                "calendar-inbox",
                &written,
                permission_profile,
                vulcan_core::Verbosity::Quiet,
            )
        });
        let failure = failure.or_else(|| result.err());
        report.commit = Some(commit_outcome(
            paths,
            before.as_deref(),
            options.no_commit,
            failure.as_deref(),
        ));
    }

    // Then the server, for every note that is safely in the vault.
    let now = Timestamp::now();
    for (task, index) in pending {
        let item = &mut report.items[index];
        if options.dry_run {
            item.server = ServerAction::Planned;
            continue;
        }
        let note = item.note.clone().unwrap_or_default();
        if !committed(paths.vault_root(), &note) {
            item.server = ServerAction::WaitingForCommit;
            item.message = Some(
                "the note is not committed yet; the next run completes the server task".into(),
            );
            continue;
        }
        let outcome = match inbox.after {
            TaskInboxAfterConfig::Delete => server.delete(&task.href, task.etag.as_deref()),
            TaskInboxAfterConfig::Complete if task.todo.is_completed() => Ok(ServerWrite::Applied),
            TaskInboxAfterConfig::Complete => {
                vulcan_core::pim::todos::complete_todo(&task.body, &task.uid, now)
                    .map_err(AppError::operation)
                    .and_then(|body| server.complete(&task.href, task.etag.as_deref(), &body))
            }
        };
        match outcome {
            Ok(ServerWrite::Applied) => {
                item.server = match inbox.after {
                    TaskInboxAfterConfig::Complete => ServerAction::Completed,
                    TaskInboxAfterConfig::Delete => ServerAction::Deleted,
                };
            }
            Ok(ServerWrite::Gone) => item.server = ServerAction::Gone,
            Ok(ServerWrite::Changed) => {
                item.server = ServerAction::Changed;
                item.message = Some(
                    "the server task changed since the last refresh; the next run retries".into(),
                );
            }
            Err(error) => {
                item.server = ServerAction::Failed;
                item.message = Some(error.to_string());
            }
        }
        if matches!(
            item.server,
            ServerAction::Completed | ServerAction::Deleted | ServerAction::Gone
        ) {
            if let Some(ledger) = &ledger {
                ledger.set(&task.uid, &task.href, &note, State::Done)?;
            }
        } else if let (Some(ledger), Some(message)) = (&ledger, &item.message) {
            ledger.set_error(&task.uid, message)?;
        }
    }
    Ok(report)
}

/// The `CalDAV` client for source `name`'s task inbox, over the collection
/// its replica's refreshes found.
#[cfg(feature = "web")]
pub fn caldav_task_server(
    paths: &VaultPaths,
    config: &VaultConfig,
    name: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Box<dyn TaskServer>, AppError> {
    let route = config
        .integrations
        .routes
        .get(name)
        .ok_or_else(|| AppError::operation(format!("no CalDAV source named `{name}`")))?;
    let profile = config
        .integrations
        .profiles
        .get(&route.profile)
        .ok_or_else(|| AppError::operation(format!("source `{name}` has no profile")))?;
    let replica = Replica::open_read_only(&replica_path(paths, name)).ok_or_else(|| {
        AppError::operation(format!("source `{name}` has not been refreshed yet"))
    })?;
    Ok(Box::new(super::dav::CollectionWriter::open(
        &replica, profile, env,
    )?))
}

/// The open, non-recurring tasks of the replica, plus completed ones (which
/// only matter when the ledger already has them).
fn server_tasks(
    replica: &Replica,
    diagnostics: &mut Vec<String>,
) -> Result<Vec<ServerTask>, AppError> {
    let mut tasks = Vec::new();
    for resource in replica.resources()? {
        let Ok(text) = String::from_utf8(resource.body) else {
            continue;
        };
        let (calendar, _) = project(&Document::parse(text.as_str()));
        let mut by_uid: BTreeMap<String, Vec<Todo>> = BTreeMap::new();
        for todo in calendar.todos {
            if let Some(uid) = todo.common.uid.clone() {
                by_uid.entry(uid).or_default().push(todo);
            }
        }
        for (uid, mut todos) in by_uid {
            let recurring = todos.len() > 1
                || todos
                    .iter()
                    .any(|todo| todo.common.is_recurring() || todo.common.recurrence_id.is_some());
            if recurring {
                diagnostics.push(format!(
                    "task `{uid}` recurs; the inbox takes only single tasks"
                ));
                continue;
            }
            let todo = todos.remove(0);
            if todo.common.status.as_deref() == Some("CANCELLED") {
                continue;
            }
            tasks.push(ServerTask {
                uid,
                href: resource.href.clone(),
                etag: resource.etag.clone(),
                body: text.clone(),
                todo,
            });
        }
    }
    Ok(tasks)
}

/// Writes the task's note, recording its path in the ledger first. In a dry
/// run (no ledger write) it only plans the path.
fn create_note(
    paths: &VaultPaths,
    config: &VaultConfig,
    source: &str,
    task: &ServerTask,
    folder: &str,
    guard: &ProfilePermissionGuard,
    ledger: Option<&Ledger>,
) -> Result<String, AppError> {
    let zone = super::vault_time_zone(config)?;
    let todo = &task.todo;
    let title = todo
        .common
        .summary
        .clone()
        .filter(|summary| !summary.trim().is_empty())
        .unwrap_or_else(|| "Task".to_string());
    let binding = ExternalBinding {
        route: source.to_string(),
        remote_id: task.uid.clone(),
        remote_type: Some("task".to_string()),
        relation: BindingRelation::Reference,
        recurrence_id: None,
    };
    let mut fields = vec![TaskFieldAssignment {
        property: "vulcan".to_string(),
        value: yaml_serde::to_value(serde_json::json!({ "bindings": [binding.to_json()] }))
            .map_err(AppError::operation)?,
    }];
    if let Some(priority) = todo
        .priority
        .and_then(|value| priority_value(config, value))
    {
        fields.push(TaskFieldAssignment {
            property: config.tasknotes.field_mapping.priority.clone(),
            value: YamlValue::String(priority),
        });
    }
    let mut request = TaskAddRequest {
        text: title,
        no_nlp: true,
        status: None,
        priority: None,
        due: todo.due.as_ref().map(|due| date_text(due, &zone)),
        scheduled: todo
            .common
            .start
            .as_ref()
            .map(|start| date_text(start, &zone)),
        contexts: Vec::new(),
        projects: Vec::new(),
        tags: todo
            .common
            .categories
            .iter()
            .map(|category| category.trim().replace(' ', "-"))
            .filter(|category| !category.is_empty())
            .collect(),
        template: None,
        reminders: Vec::new(),
        blocked_by: Vec::new(),
        fields,
        file: None,
        body: todo
            .common
            .description
            .clone()
            .filter(|text| !text.trim().is_empty()),
        dry_run: true,
    };
    let planned = apply_task_add_in_folder(paths, &request, Some(guard), Some(folder))?;
    let Some(ledger) = ledger.filter(|ledger| !ledger.read_only) else {
        return Ok(planned.path);
    };
    ledger.set(&task.uid, &task.href, &planned.path, State::Creating)?;
    request.dry_run = false;
    let created = apply_task_add_in_folder(paths, &request, Some(guard), Some(folder))?;
    ledger.set(&task.uid, &task.href, &created.path, State::Noted)?;
    Ok(created.path)
}

/// `YYYY-MM-DD` for dates, else the local `YYYY-MM-DDTHH:MM` in `zone`.
fn date_text(value: &DateValue, zone: &jiff::tz::TimeZone) -> String {
    let civil = match value {
        DateValue::Date(date) => return date.to_string(),
        DateValue::Floating(datetime) => *datetime,
        DateValue::Utc(timestamp) => timestamp.to_zoned(zone.clone()).datetime(),
        DateValue::Zoned { datetime, tzid } => jiff::tz::TimeZone::get(tzid)
            .ok()
            .and_then(|from| datetime.to_zoned(from).ok())
            .map_or(*datetime, |zoned| {
                zoned.timestamp().to_zoned(zone.clone()).datetime()
            }),
    };
    civil.strftime("%Y-%m-%dT%H:%M").to_string()
}

/// iCalendar's 1–4 (high), 5 (medium) and 6–9 (low) as the vault's
/// `TaskNotes` priority of that name, when it has one.
fn priority_value(config: &VaultConfig, priority: u8) -> Option<String> {
    let wanted: &[&str] = match priority {
        1..=4 => &["high", "urgent"],
        5 => &["normal", "medium"],
        6..=9 => &["low"],
        _ => return None,
    };
    let priorities = &config.tasknotes.priorities;
    wanted
        .iter()
        .find(|name| priorities.iter().any(|priority| priority.value == **name))
        .map(|name| (*name).to_string())
}

/// Whether `note` exists and binds `uid` of `source`.
fn note_binds(paths: &VaultPaths, note: &str, source: &str, uid: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(paths.vault_root().join(note)) else {
        return false;
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return false;
    };
    let Some(end) = rest.find("\n---") else {
        return false;
    };
    let Ok(frontmatter) = yaml_serde::from_str::<serde_json::Value>(&rest[..end]) else {
        return false;
    };
    vulcan_core::bindings::parse_note_bindings(note, &frontmatter)
        .bindings
        .iter()
        .any(|binding| binding.route == source && binding.remote_id == uid)
}

/// Whether `note` is safely committed: outside Git, written is enough; in a
/// Git work tree it must be tracked and unchanged against `HEAD`.
fn committed(root: &Path, note: &str) -> bool {
    if !root.join(note).is_file() {
        return false;
    }
    let inside = std::process::Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(root)
        .output()
        .is_ok_and(|output| output.status.success());
    if !inside {
        return true;
    }
    let tracked = std::process::Command::new("git")
        .args(["ls-files", "--error-unmatch", "--", note])
        .current_dir(root)
        .output()
        .is_ok_and(|output| output.status.success());
    let clean = std::process::Command::new("git")
        .args(["diff", "--quiet", "HEAD", "--", note])
        .current_dir(root)
        .status()
        .is_ok_and(|status| status.success());
    tracked && clean
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// The note's path is chosen; it may or may not be written.
    Creating,
    /// The note is written; the server task is not yet completed or deleted.
    Noted,
    /// Both done.
    Done,
}

impl State {
    fn as_str(self) -> &'static str {
        match self {
            Self::Creating => "creating",
            Self::Noted => "noted",
            Self::Done => "done",
        }
    }

    fn parse(text: &str) -> Self {
        match text {
            "noted" => Self::Noted,
            "done" => Self::Done,
            _ => Self::Creating,
        }
    }
}

struct Entry {
    note: String,
    state: State,
}

/// The device-local inbox ledger of one source, keyed by task UID.
struct Ledger {
    connection: Connection,
    read_only: bool,
}

/// `integrations/pim/<source>/inbox.sqlite` in the operational state
/// directory, beside the write journal.
fn ledger_path(paths: &VaultPaths, source: &str) -> Result<PathBuf, AppError> {
    Ok(paths
        .operational_state_dir()
        .map_err(AppError::operation)?
        .join("integrations")
        .join("pim")
        .join(source)
        .join("inbox.sqlite"))
}

impl Ledger {
    fn open(paths: &VaultPaths, source: &str) -> Result<Self, AppError> {
        let path = ledger_path(paths, source)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(AppError::operation)?;
        }
        restrict_to_owner(&path)?;
        let connection = Connection::open(&path).map_err(AppError::operation)?;
        connection
            .busy_timeout(Duration::from_secs(10))
            .map_err(AppError::operation)?;
        connection
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE IF NOT EXISTS entries (
                     uid TEXT PRIMARY KEY,
                     href TEXT NOT NULL,
                     note TEXT NOT NULL,
                     state TEXT NOT NULL,
                     updated_at TEXT NOT NULL,
                     last_error TEXT
                 ) WITHOUT ROWID;",
            )
            .map_err(AppError::operation)?;
        Ok(Self {
            connection,
            read_only: false,
        })
    }

    fn open_read_only(paths: &VaultPaths, source: &str) -> Result<Option<Self>, AppError> {
        let path = ledger_path(paths, source)?;
        if !path.is_file() {
            return Ok(None);
        }
        let connection = Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(AppError::operation)?;
        Ok(Some(Self {
            connection,
            read_only: true,
        }))
    }

    fn entries(&self) -> Result<BTreeMap<String, Entry>, AppError> {
        let mut statement = self
            .connection
            .prepare("SELECT uid, note, state FROM entries")
            .map_err(AppError::operation)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    Entry {
                        note: row.get(1)?,
                        state: State::parse(&row.get::<_, String>(2)?),
                    },
                ))
            })
            .map_err(AppError::operation)?;
        rows.collect::<Result<_, _>>().map_err(AppError::operation)
    }

    fn set(&self, uid: &str, href: &str, note: &str, state: State) -> Result<(), AppError> {
        if self.read_only {
            return Ok(());
        }
        self.connection
            .execute(
                "INSERT INTO entries (uid, href, note, state, updated_at, last_error)
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL)
                 ON CONFLICT(uid) DO UPDATE SET href = ?2, note = ?3, state = ?4,
                     updated_at = ?5, last_error = NULL",
                params![
                    uid,
                    href,
                    note,
                    state.as_str(),
                    Timestamp::now().to_string()
                ],
            )
            .map_err(AppError::operation)?;
        Ok(())
    }

    fn set_error(&self, uid: &str, message: &str) -> Result<(), AppError> {
        if self.read_only {
            return Ok(());
        }
        self.connection
            .execute(
                "UPDATE entries SET last_error = ?2, updated_at = ?3 WHERE uid = ?1",
                params![uid, message, Timestamp::now().to_string()],
            )
            .map_err(AppError::operation)?;
        Ok(())
    }

    #[cfg(test)]
    fn state(&self, uid: &str) -> Option<State> {
        use rusqlite::OptionalExtension as _;
        self.connection
            .query_row("SELECT state FROM entries WHERE uid = ?1", [uid], |row| {
                row.get::<_, String>(0)
            })
            .optional()
            .ok()
            .flatten()
            .map(|state| State::parse(&state))
    }
}

#[cfg(unix)]
fn restrict_to_owner(path: &Path) -> Result<(), AppError> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .map_err(AppError::operation)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(AppError::operation)
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)] // One fallible contract across platforms.
fn restrict_to_owner(_path: &Path) -> Result<(), AppError> {
    Ok(())
}

#[cfg(test)]
mod tests;
