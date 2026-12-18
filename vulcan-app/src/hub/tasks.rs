//! Task references (`docs/specs/hub-attention.md` §6.1–§6.2): a thread may
//! name a task note by its slug, and every read shows that reference only as
//! far as the reader may read the note.
//!
//! The hub stores the slug alone. What a reader sees is decided here, against
//! the vault's index and the reader's profiles (path and tag rules, policy
//! hooks): the note's title, path and status for a reader who may read it,
//! "a task note" for anyone else. A reader whose profile restricts reads also
//! sees "a task note" for a slug no note has (yet), so the difference between
//! "hidden" and "missing" never tells them a note exists.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use vulcan_core::{
    PathPermission, PermissionGrant, PermissionGuard as _, ProfilePermissionGuard,
    ResolvedPermissionProfile, VaultPaths,
};

use super::index::{sql, thread_from_row};
use super::record::{HubRecord, TYPE_THREAD_TASK_SET};
use super::{AskView, Hub, HubCaller, HubError, InboxItem, ThreadView, MAX_PAGE};

/// How long a reference to a slug no note has is "not yet synced" before
/// it is shown as missing.
pub const UNSYNCED_GRACE: jiff::SignedDuration = jiff::SignedDuration::from_hours(7 * 24);
/// The longest project name a reference shows.
pub const MAX_PROJECT_CHARS: usize = 24;

/// What a reader may know of a task reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskRefState {
    /// One task note the reader may read.
    Linked,
    /// A task note the reader may not read, or, for a reader whose profile
    /// restricts reads, a slug no note has: shown as "a task note".
    #[default]
    Hidden,
    /// No note has the slug yet (a clone created it and has not synced).
    Unsynced,
    /// No note has had the slug for [`UNSYNCED_GRACE`].
    Missing,
    /// Several task notes have the slug.
    Ambiguous,
}

/// A thread's task reference as one reader sees it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TaskRefView {
    pub state: TaskRefState,
    /// The slug; absent when the reference is hidden.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// The note's title, sanitized as thread titles are (linked only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The note's vault path (linked only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The task's status (linked only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Whether that status completes the task (linked only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<bool>,
    /// The task's project from `[hub] project_property`, sanitized and cut
    /// to [`MAX_PROJECT_CHARS`] (linked only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

impl TaskRefView {
    /// "a task note".
    #[must_use]
    pub fn hidden() -> Self {
        Self::default()
    }

    /// What surfaces print: the title, else the slug, else "a task note".
    #[must_use]
    pub fn label(&self) -> String {
        match self.state {
            TaskRefState::Linked => self
                .title
                .clone()
                .or_else(|| self.slug.clone())
                .unwrap_or_else(|| "a task note".to_string()),
            TaskRefState::Hidden => "a task note".to_string(),
            TaskRefState::Unsynced => format!(
                "{} (task note not yet synced)",
                self.slug.as_deref().unwrap_or("task")
            ),
            TaskRefState::Missing => format!(
                "{} (task note missing)",
                self.slug.as_deref().unwrap_or("task")
            ),
            TaskRefState::Ambiguous => format!(
                "{} (ambiguous: several task notes)",
                self.slug.as_deref().unwrap_or("task")
            ),
        }
    }
}

/// Data of a [`super::record::TYPE_THREAD_TASK_SET`] record: the thread's
/// task reference from now on (`None` clears it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadTaskSetData {
    pub thread: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// Who set it: `grant:<key>`, `session:<label>/<key>`, `human:<name>`,
    /// or `hub` for the migration.
    pub by: String,
}

/// Checks a slug a caller names for a new reference.
pub(crate) fn validate_slug(slug: &str) -> Result<String, HubError> {
    let slug = slug.trim();
    if !vulcan_core::tasknotes::valid_task_slug(slug) {
        return Err(HubError::argument(
            "task",
            format!(
                "a task slug is one line of at most {} characters without `/` or `\\`",
                vulcan_core::tasknotes::MAX_TASK_SLUG_CHARS
            ),
        ));
    }
    Ok(slug.to_string())
}

/// Reads task references for one caller.
pub(crate) struct TaskReader<'a> {
    paths: &'a VaultPaths,
    guards: Vec<ProfilePermissionGuard>,
    /// Path rules alone, for callers known only by them (webhook doorbells).
    fallback: Option<PathPermission>,
    /// Reads every note: may learn that a slug has no note.
    unrestricted: bool,
    id_property: String,
    project_property: Option<String>,
    completed: Vec<String>,
}

impl<'a> TaskReader<'a> {
    pub(crate) fn new(
        paths: &'a VaultPaths,
        caller: &HubCaller,
        project_property: Option<&str>,
    ) -> Self {
        let config = vulcan_core::load_vault_config(paths).config.tasknotes;
        let guards: Vec<ProfilePermissionGuard> = caller
            .read_profiles
            .iter()
            .map(|profile| {
                ProfilePermissionGuard::new(
                    paths,
                    ResolvedPermissionProfile {
                        name: "hub reader".to_string(),
                        grant: PermissionGrant::from_profile(profile),
                        profile: profile.clone(),
                    },
                )
            })
            .collect();
        let fallback = if caller.read_profiles.is_empty() {
            caller.read_paths.clone()
        } else {
            None
        };
        let unrestricted = guards
            .iter()
            .all(|guard| guard.grant().read.is_unrestricted() && !guard.has_policy_hook())
            && fallback
                .as_ref()
                .is_none_or(PathPermission::is_unrestricted)
            && caller
                .read_paths
                .as_ref()
                .is_none_or(PathPermission::is_unrestricted);
        Self {
            paths,
            guards,
            fallback,
            unrestricted,
            id_property: config.id_property,
            project_property: project_property.map(ToOwned::to_owned),
            completed: config
                .statuses
                .iter()
                .filter(|status| status.is_completed)
                .map(|status| status.value.clone())
                .collect(),
        }
    }

    /// Whether the reader may read the note at `path`: every profile that
    /// bounds them admits it, tags and policy hooks included.
    pub(crate) fn may_read(&self, path: &str) -> bool {
        if let Some(fallback) = &self.fallback {
            if !fallback.is_unrestricted()
                && (fallback.mentions_tags() || !fallback.is_allowed(path))
            {
                return false;
            }
        }
        self.guards
            .iter()
            .all(|guard| guard.check_read_path(path).is_ok())
    }

    /// Whether the reader may also write the note at `path`: every profile
    /// that bounds them admits the write. Without profiles only a reader
    /// of the whole vault writes (the device's own people).
    pub(crate) fn may_write(&self, path: &str) -> bool {
        if self.guards.is_empty() {
            return self.unrestricted;
        }
        self.guards
            .iter()
            .all(|guard| guard.check_write_path(path).is_ok())
    }

    /// The task notes with `slug`, by path; empty when the index cannot be
    /// read (such a reference shows as hidden or not yet synced).
    pub(crate) fn matches(&self, slug: &str) -> Vec<String> {
        vulcan_core::tasknotes::tasknote_paths_by_slug(self.paths, &self.id_property, slug)
            .unwrap_or_default()
    }

    /// The reference to `slug`, set at `set_at` (RFC 3339), as this reader
    /// sees it at `now`.
    pub(crate) fn resolve(&self, slug: &str, set_at: &str, now: jiff::Timestamp) -> TaskRefView {
        let matches = self.matches(slug);
        if matches.is_empty() {
            if !self.unrestricted {
                return TaskRefView::hidden();
            }
            let fresh = set_at
                .parse::<jiff::Timestamp>()
                .ok()
                .and_then(|at| at.checked_add(UNSYNCED_GRACE).ok())
                .is_none_or(|until| now < until);
            return TaskRefView {
                state: if fresh {
                    TaskRefState::Unsynced
                } else {
                    TaskRefState::Missing
                },
                slug: Some(slug.to_string()),
                ..TaskRefView::default()
            };
        }
        if !matches.iter().all(|path| self.may_read(path)) {
            return TaskRefView::hidden();
        }
        if matches.len() > 1 {
            return TaskRefView {
                state: TaskRefState::Ambiguous,
                slug: Some(slug.to_string()),
                ..TaskRefView::default()
            };
        }
        let path = matches.into_iter().next().unwrap_or_default();
        let summary = self.summary(&path);
        TaskRefView {
            state: TaskRefState::Linked,
            slug: Some(slug.to_string()),
            title: summary
                .as_ref()
                .map(|(title, _)| super::sanitize_title(title))
                .filter(|title| !title.is_empty()),
            closed: summary
                .as_ref()
                .map(|(_, status)| self.completed.iter().any(|done| done == status)),
            status: summary.map(|(_, status)| status),
            project: self.project(&path),
            path: Some(path),
        }
    }

    /// The title and status of the task note at `path`.
    fn summary(&self, path: &str) -> Option<(String, String)> {
        let connection = vulcan_core::open_cache_connection(self.paths).ok()?;
        connection
            .query_row(
                "SELECT t.title, t.status FROM tasknotes_tasks t
                 JOIN documents d ON d.id = t.document_id WHERE d.path = ?1",
                [path],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .ok()
    }

    /// The note's project, from `[hub] project_property`.
    pub(crate) fn project(&self, path: &str) -> Option<String> {
        let property = self.project_property.as_deref()?;
        let connection = vulcan_core::open_cache_connection(self.paths).ok()?;
        let value: Option<String> = connection
            .query_row(
                "SELECT COALESCE(
                    (SELECT pv.value_text FROM property_values pv
                     WHERE pv.document_id = d.id AND pv.key = ?2
                       AND pv.origin = 'frontmatter' AND pv.value_text IS NOT NULL LIMIT 1),
                    (SELECT li.value_text FROM property_list_items li
                     WHERE li.document_id = d.id AND li.key = ?2
                     ORDER BY li.item_index LIMIT 1))
                 FROM documents d WHERE d.path = ?1",
                [path, property],
                |row| row.get(0),
            )
            .ok()
            .flatten();
        value
            .as_deref()
            .map(project_label)
            .filter(|label| !label.is_empty())
    }
}

/// How a project value displays (§6.2): opaque text, or for a wikilink the
/// link's alias or target name, never the target note itself (which the
/// reader may not be allowed to read); sanitized and cut to
/// [`MAX_PROJECT_CHARS`].
#[must_use]
pub fn project_label(value: &str) -> String {
    let value = value.trim();
    let text = value
        .strip_prefix("[[")
        .and_then(|inner| inner.strip_suffix("]]"))
        .map_or(value, |inner| {
            inner.split_once('|').map_or_else(
                || {
                    let target = inner.split(['#', '^']).next().unwrap_or(inner);
                    target.rsplit('/').next().unwrap_or(target)
                },
                |(_, alias)| alias,
            )
        });
    let text = text.strip_suffix(".md").unwrap_or(text);
    let sanitized = super::sanitize_title(text);
    sanitized.chars().take(MAX_PROJECT_CHARS).collect()
}

/// The threads that reference one task, newest activity first, each with
/// the asks its newest posts carry: what a Work item page shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskThreads {
    pub task: TaskRefView,
    pub threads: Vec<TaskThread>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskThread {
    pub thread: ThreadView,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asks: Vec<AskView>,
}

/// What `task_log` did: the line written and, when asked, the post that
/// carried it to the task's thread.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskLogOutcome {
    pub log: crate::tasks::TaskLogReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post: Option<super::PostOutcome>,
    /// Why no post was made although one was asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_skipped: Option<String>,
}

/// The body of the post `tasks log --post` makes.
#[must_use]
pub fn task_log_post_body(text: &str) -> String {
    format!(
        "Log: {}",
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    )
}

/// One task's marks on Work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskWork {
    pub slug: String,
    /// Visible threads referencing the task.
    pub threads: usize,
    /// Asks on those threads waiting for the caller.
    pub needs_me: usize,
}

impl Hub {
    /// A reader of task references for `caller`; `None` without a vault.
    pub(crate) fn task_reader(&self, caller: &HubCaller) -> Option<TaskReader<'_>> {
        self.vault
            .as_ref()
            .map(|paths| TaskReader::new(paths, caller, self.config.project_property.as_deref()))
    }

    /// Resolves the task references of `threads` for `caller`.
    pub(crate) fn show_tasks<'v>(
        &self,
        caller: &HubCaller,
        threads: impl IntoIterator<Item = &'v mut ThreadView>,
        now: jiff::Timestamp,
    ) {
        let mut reader = None;
        for thread in threads {
            if let Some((slug, at)) = &thread.task_slug {
                let reader = reader.get_or_insert_with(|| self.task_reader(caller));
                thread.task = Some(
                    reader
                        .as_ref()
                        .map_or_else(TaskRefView::hidden, |reader| reader.resolve(slug, at, now)),
                );
            }
        }
    }

    /// Resolves the task references of inbox or feed items for `caller`.
    pub(crate) fn show_item_tasks(
        &self,
        caller: &HubCaller,
        items: &mut [InboxItem],
        now: jiff::Timestamp,
    ) {
        let mut reader = None;
        for item in items {
            if let Some((slug, at)) = &item.task_slug {
                let reader = reader.get_or_insert_with(|| self.task_reader(caller));
                item.task = Some(
                    reader
                        .as_ref()
                        .map_or_else(TaskRefView::hidden, |reader| reader.resolve(slug, at, now)),
                );
            }
        }
    }

    /// A thread as `caller` reads it, task reference resolved.
    pub(crate) fn shown_thread(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        thread_id: &str,
        now: jiff::Timestamp,
    ) -> Result<ThreadView, HubError> {
        let mut view = Self::thread_view(connection, thread_id)?;
        self.show_tasks(caller, std::iter::once(&mut view), now);
        Ok(view)
    }

    /// Checks the slug a post or `set_thread_task` names: well formed, and
    /// not one the caller sees as ambiguous (§6.1). A slug no note has yet
    /// is accepted ("not yet synced").
    pub(crate) fn check_task_reference(
        &self,
        caller: &HubCaller,
        slug: &str,
    ) -> Result<String, HubError> {
        let slug = validate_slug(slug)?;
        if let Some(reader) = self.task_reader(caller) {
            let matches = reader.matches(&slug);
            if matches.len() > 1 && matches.iter().all(|path| reader.may_read(path)) {
                return Err(HubError::argument(
                    "task",
                    format!(
                        "task slug `{slug}` is ambiguous: {} share it; give one of them its own `{}`",
                        matches.join(", "),
                        vulcan_core::load_vault_config(reader.paths)
                            .config
                            .tasknotes
                            .id_property
                    ),
                ));
            }
        }
        Ok(slug)
    }

    /// The record that points thread `thread_id` at `task` for `caller`.
    pub(crate) fn task_set_record(
        &self,
        caller: &HubCaller,
        thread_id: &str,
        task: Option<String>,
        now: jiff::Timestamp,
    ) -> Result<HubRecord, HubError> {
        let by = match caller.human.as_deref() {
            Some(human) if super::is_operator(&self.config, human) => {
                format!("operator:human:{human}")
            }
            _ => caller.reader(),
        };
        HubRecord::new(
            TYPE_THREAD_TASK_SET,
            Some(thread_id.to_string()),
            &ThreadTaskSetData {
                thread: thread_id.to_string(),
                task,
                by,
            },
            now,
        )
    }

    /// Sets or clears (`None`) the task reference of a thread `caller` can
    /// see: its starter, a participant or an operator (§6.2).
    pub fn set_thread_task(
        &self,
        caller: &HubCaller,
        thread_id: &str,
        task: Option<&str>,
        now: jiff::Timestamp,
    ) -> Result<ThreadView, HubError> {
        if caller.access.access < vulcan_core::HubAccess::Post {
            return Err(HubError::PermissionDenied(
                "this connection may not post in the hub, so it cannot set a thread's task"
                    .to_string(),
            ));
        }
        let task = task
            .map(|slug| self.check_task_reference(caller, slug))
            .transpose()?;
        let connection = self.connection(now)?;
        let thread = self.visible_thread(&connection, caller, thread_id)?;
        let operator = caller
            .human
            .as_deref()
            .is_some_and(|human| super::is_operator(&self.config, human));
        let mut keys = caller.own_participants();
        keys.push(caller.reader());
        let participant = keys.iter().any(|key| {
            connection
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM participants WHERE thread = ?1 AND address = ?2)",
                    params![thread.id, key],
                    |row| row.get::<_, bool>(0),
                )
                .unwrap_or(false)
        });
        if !operator && !participant {
            return Err(HubError::PermissionDenied(
                "only the thread's starter, its participants and operators set its task"
                    .to_string(),
            ));
        }
        let current = thread.task.as_ref().map(|(slug, _)| slug.clone());
        drop(connection);
        if current != task {
            let record = self.task_set_record(caller, &thread.id, task, now)?;
            self.append(&[record], now)?;
        }
        let connection = self.connection(now)?;
        self.shown_thread(&connection, caller, &thread.id, now)
    }

    /// The threads `caller` can see that reference task `slug`, newest
    /// activity first, with their asks. Empty when the caller may not read
    /// the task note: which threads point at a note is part of the note.
    pub fn task_threads(
        &self,
        caller: &HubCaller,
        slug: &str,
        now: jiff::Timestamp,
    ) -> Result<TaskThreads, HubError> {
        Self::require_read(caller)?;
        let slug = validate_slug(slug)?;
        let reader = self.task_reader(caller);
        let task = reader.as_ref().map_or_else(TaskRefView::hidden, |reader| {
            reader.resolve(&slug, &super::format_time(now), now)
        });
        if task.state == TaskRefState::Hidden {
            return Ok(TaskThreads {
                task,
                threads: Vec::new(),
            });
        }
        let ids = self.task_thread_ids(caller, &slug, now)?;
        let mut threads = Vec::with_capacity(ids.len());
        for id in ids {
            let tail = self.thread_tail(caller, &id, MAX_PAGE, now)?;
            let asks = tail
                .posts
                .into_iter()
                .filter_map(|post| post.ask.map(|ask| *ask))
                .collect();
            threads.push(TaskThread {
                thread: tail.thread,
                asks,
            });
        }
        Ok(TaskThreads { task, threads })
    }

    /// Visible threads referencing `slug`, newest activity first.
    pub(crate) fn task_thread_ids(
        &self,
        caller: &HubCaller,
        slug: &str,
        now: jiff::Timestamp,
    ) -> Result<Vec<String>, HubError> {
        let connection = self.connection(now)?;
        let (visible, mut values) = self.visibility_filter(caller);
        values.push(rusqlite::types::Value::Text(slug.to_string()));
        let mut statement = connection
            .prepare(&format!(
                "SELECT t.id FROM threads t WHERE {visible} AND t.task = ?
                 ORDER BY t.last_seq DESC LIMIT {MAX_PAGE}"
            ))
            .map_err(sql)?;
        let ids = statement
            .query_map(rusqlite::params_from_iter(values.iter()), |row| {
                row.get::<_, String>(0)
            })
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        Ok(ids)
    }

    /// Visible threads referencing any task, as `(thread, slug)`, for Work.
    pub(crate) fn referenced_tasks(
        &self,
        caller: &HubCaller,
        now: jiff::Timestamp,
    ) -> Result<Vec<(String, String)>, HubError> {
        let connection = self.connection(now)?;
        let (visible, values) = self.visibility_filter(caller);
        let mut statement = connection
            .prepare(&format!(
                "SELECT t.id, t.task FROM threads t WHERE {visible} AND t.task IS NOT NULL"
            ))
            .map_err(sql)?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(values.iter()), |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        Ok(rows)
    }

    /// What Work marks per task for `caller` (§6.2): for every task note the
    /// caller may read that a visible thread references, how many threads
    /// do and how many asks there wait for the caller ("needs me"). A slug
    /// whose note the caller may not read is left out, as is one no note
    /// has: Work lists notes, not references.
    pub fn work_summary(
        &self,
        caller: &HubCaller,
        now: jiff::Timestamp,
    ) -> Result<Vec<TaskWork>, HubError> {
        Self::require_read(caller)?;
        let Some(reader) = self.task_reader(caller) else {
            return Ok(Vec::new());
        };
        let references = self.referenced_tasks(caller, now)?;
        let waiting = self.asks(caller, super::AskFilter::NeedsMe, now)?.asks;
        let mut by_slug = std::collections::BTreeMap::<String, TaskWork>::new();
        let mut readable = std::collections::BTreeMap::<String, bool>::new();
        for (thread, slug) in references {
            let may = *readable.entry(slug.clone()).or_insert_with(|| {
                let matches = reader.matches(&slug);
                matches.len() == 1 && reader.may_read(&matches[0])
            });
            if !may {
                continue;
            }
            let entry = by_slug.entry(slug.clone()).or_insert_with(|| TaskWork {
                slug: slug.clone(),
                threads: 0,
                needs_me: 0,
            });
            entry.threads += 1;
            entry.needs_me += waiting.iter().filter(|ask| ask.thread == thread).count();
        }
        Ok(by_slug.into_values().collect())
    }

    /// Appends a dated line to the `## Log` of task `slug` for a person
    /// acting through a transport (the web app's "Add to Log"), and with
    /// `post` posts it to the newest thread referencing the task (§6.2).
    /// The person must be declared, may post, and every profile bounding
    /// them must admit reading and writing the note.
    pub fn task_log(
        &self,
        caller: &HubCaller,
        request: &crate::tasks::TaskLogRequest,
        post: bool,
        now: jiff::Timestamp,
    ) -> Result<TaskLogOutcome, HubError> {
        if caller.human.is_none() || caller.access.access < vulcan_core::HubAccess::Post {
            return Err(HubError::PermissionDenied(
                "only a person who may post in the hub writes a task's log here".to_string(),
            ));
        }
        let Some(reader) = self.task_reader(caller) else {
            return Err(HubError::Invalid(
                "this hub has no vault to write a task note in".to_string(),
            ));
        };
        let denied = |path: &str| {
            crate::AppError::operation_with_code(
                "permission_denied",
                format!("permission denied: you may not write `{path}`"),
            )
        };
        let access = crate::tasks::TaskLogAccess {
            may_read: &|path| reader.may_read(path),
            check_write: &|path| {
                if reader.may_write(path) {
                    Ok(())
                } else {
                    Err(denied(path))
                }
            },
            guard: None,
            profile: None,
        };
        let log =
            crate::tasks::task_log(reader.paths, request, &access).map_err(|error| match error
                .code()
            {
                Some("not_found") => HubError::NotFound(error.to_string()),
                Some("permission_denied") => HubError::PermissionDenied(error.to_string()),
                _ => HubError::Invalid(error.to_string()),
            })?;
        if !post || request.dry_run {
            return Ok(TaskLogOutcome {
                log,
                post: None,
                post_skipped: None,
            });
        }
        let Some(thread) = self.task_thread(caller, &log.task, now)? else {
            return Ok(TaskLogOutcome {
                log,
                post: None,
                post_skipped: Some("no thread you can see references this task".to_string()),
            });
        };
        let outcome = self.post(
            caller,
            &super::PostRequest {
                thread: Some(thread.id),
                body: task_log_post_body(&request.text),
                ..super::PostRequest::default()
            },
            now,
        )?;
        Ok(TaskLogOutcome {
            log,
            post: Some(outcome),
            post_skipped: None,
        })
    }

    /// The newest thread `caller` can see that references `slug`, if any.
    pub fn task_thread(
        &self,
        caller: &HubCaller,
        slug: &str,
        now: jiff::Timestamp,
    ) -> Result<Option<ThreadView>, HubError> {
        Self::require_read(caller)?;
        let listed = self.task_threads(caller, slug, now)?;
        Ok(listed
            .threads
            .into_iter()
            .next()
            .map(|thread| thread.thread))
    }

    /// The migration's references (§9.2): a thread titled `Task <slug>`
    /// without one gets one when exactly one task note has the slug. Its
    /// record id derives from the thread, so devices racing write one.
    pub(crate) fn task_migration_records(
        &self,
        connection: &Connection,
        now: jiff::Timestamp,
    ) -> Result<Vec<HubRecord>, HubError> {
        let Some(paths) = &self.vault else {
            return Ok(Vec::new());
        };
        let through: i64 = super::index::meta(connection, "tasks_migrated_seq")?
            .and_then(|value| value.parse().ok())
            .unwrap_or(-1);
        let mut statement = connection
            .prepare(
                "SELECT * FROM threads WHERE created_seq > ?1 AND task IS NULL
                   AND title LIKE 'Task %' ORDER BY created_seq LIMIT 200",
            )
            .map_err(sql)?;
        let threads = statement
            .query_map([through], thread_from_row)
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        let id_property = vulcan_core::load_vault_config(paths)
            .config
            .tasknotes
            .id_property;
        let mut records = Vec::new();
        for thread in &threads {
            let Some(slug) = thread.title.strip_prefix("Task ").map(str::trim) else {
                continue;
            };
            if !vulcan_core::tasknotes::valid_task_slug(slug) || slug.contains(' ') {
                continue;
            }
            let matches = vulcan_core::tasknotes::tasknote_paths_by_slug(paths, &id_property, slug)
                .unwrap_or_default();
            if matches.len() != 1 {
                continue;
            }
            let already: Option<String> = connection
                .query_row(
                    "SELECT id FROM seen WHERE id = ?1",
                    [format!("{}.task", thread.id)],
                    |row| row.get(0),
                )
                .optional()
                .map_err(sql)?;
            if already.is_some() {
                continue;
            }
            let mut record = HubRecord::new(
                TYPE_THREAD_TASK_SET,
                Some(thread.id.clone()),
                &ThreadTaskSetData {
                    thread: thread.id.clone(),
                    task: Some(slug.to_string()),
                    by: "hub".to_string(),
                },
                now,
            )?;
            record.id = format!("{}.task", thread.id);
            records.push(record);
        }
        if let Some(last) = threads.last() {
            if records.is_empty() {
                super::index::set_meta(
                    connection,
                    "tasks_migrated_seq",
                    &last.created_seq.to_string(),
                )?;
            }
        }
        Ok(records)
    }
}

#[cfg(test)]
#[path = "tasks_tests.rs"]
mod vault_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_labels_show_link_text_never_more() {
        assert_eq!(
            project_label("[[Projects/Server Package]]"),
            "Server Package"
        );
        assert_eq!(
            project_label("[[Projects/Server Package|Server]]"),
            "Server"
        );
        assert_eq!(project_label("[[Roadmap#Phase 2]]"), "Roadmap");
        assert_eq!(project_label("grimoire"), "grimoire");
        assert_eq!(
            project_label("a project name well over twenty-four characters"),
            "a project name well over"
        );
        assert_eq!(project_label("launch\nnow\u{202E}"), "launch now");
    }

    #[test]
    fn labels_never_show_a_hidden_slug() {
        assert_eq!(TaskRefView::hidden().label(), "a task note");
        let unsynced = TaskRefView {
            state: TaskRefState::Unsynced,
            slug: Some("blob".to_string()),
            ..TaskRefView::default()
        };
        assert_eq!(unsynced.label(), "blob (task note not yet synced)");
        let json = serde_json::to_value(TaskRefView::hidden()).unwrap();
        assert_eq!(json, serde_json::json!({"state": "hidden"}));
    }
}
