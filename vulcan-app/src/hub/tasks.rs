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

use rusqlite::{Connection, OptionalExtension};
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
pub const MAX_PROJECT_CHARS: usize = vulcan_core::config::PROJECT_NAME_MAX;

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
    /// Who the task waits on: its `claimedBy`, else its `owner`, shown as
    /// projects are (linked only; `docs/specs/hub-rethink.md` §4.3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimant: Option<String>,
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
    /// Who set it: the participant key that admitted them (`grant:<key>`,
    /// `session:<label>/<key>`, `human:<name>`), `operator:human:<name>`,
    /// or `hub` for the migration.
    pub by: String,
    /// The fingerprint of the task note the setter could read when they set
    /// it ([`note_fingerprint`]), stamped by the hub; never set by the
    /// migration. The reference is vetted while the slug still names
    /// exactly that note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A reference's note fingerprint: a hash of the vault path of the task
/// note its setter could read. It ties a vetted reference to that note, so
/// a slug that later names another note (the first deleted and another
/// given its slug, or the note moved) no longer counts as vetted, without
/// writing the path itself into the stream.
#[must_use]
pub fn note_fingerprint(path: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"vulcan.hub.task_note\0");
    hasher.update(path.as_bytes());
    hasher.finalize().to_hex()[..32].to_string()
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
    /// A policy hook bounds the caller that this reader cannot run: no
    /// note counts as readable.
    hooked: bool,
    /// Reads every note: may learn that a slug has no note.
    unrestricted: bool,
    id_property: String,
    project_property: Option<String>,
    completed: Vec<String>,
    /// One cache connection for the reader's lifetime (a call), opened on
    /// first use; `None` inside when the index cannot be read.
    connection: std::cell::OnceCell<Option<Connection>>,
    /// Task note paths by slug, read once per reader.
    slugs: std::cell::OnceCell<std::collections::HashMap<String, Vec<String>>>,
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
            .map(|(name, profile)| {
                ProfilePermissionGuard::new(
                    paths,
                    ResolvedPermissionProfile {
                        name: name.clone(),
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
        let unrestricted = !caller.read_hooked
            && guards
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
            hooked: caller.read_hooked,
            unrestricted,
            id_property: config.id_property,
            project_property: project_property.map(ToOwned::to_owned),
            completed: config
                .statuses
                .iter()
                .filter(|status| status.is_completed)
                .map(|status| status.value.clone())
                .collect(),
            connection: std::cell::OnceCell::new(),
            slugs: std::cell::OnceCell::new(),
        }
    }

    fn connection(&self) -> Option<&Connection> {
        self.connection
            .get_or_init(|| {
                self.paths
                    .cache_db()
                    .exists()
                    .then(|| vulcan_core::open_cache_connection(self.paths).ok())
                    .flatten()
            })
            .as_ref()
    }

    /// Whether the reader reads every note, and so may learn that a slug
    /// has no note.
    pub(crate) fn unrestricted(&self) -> bool {
        self.unrestricted
    }

    /// Whether the reader may read the note at `path`: every profile that
    /// bounds them admits it, tags and policy hooks included.
    pub(crate) fn may_read(&self, path: &str) -> bool {
        if self.hooked {
            return false;
        }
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
        self.slugs
            .get_or_init(|| {
                let mut by_slug = std::collections::HashMap::<String, Vec<String>>::new();
                let identities = self.connection().map(|connection| {
                    vulcan_core::tasknotes::tasknote_identities(connection, &self.id_property)
                        .unwrap_or_default()
                });
                for identity in identities.unwrap_or_default() {
                    if let Some(slug) = identity.slug {
                        by_slug.entry(slug).or_default().push(identity.path);
                    }
                }
                by_slug
            })
            .get(slug)
            .cloned()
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
            claimant: self.claimant(&path),
            path: Some(path),
        }
    }

    /// The title and status of the task note at `path`.
    fn summary(&self, path: &str) -> Option<(String, String)> {
        self.connection()?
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
        let property = self.project_property.clone()?;
        self.property_label(path, &property)
    }

    /// Who the task note waits on: `claimedBy`, else `owner`.
    pub(crate) fn claimant(&self, path: &str) -> Option<String> {
        self.property_label(path, "claimedBy")
            .or_else(|| self.property_label(path, "owner"))
    }

    /// A frontmatter property of the note at `path` (its first item for a
    /// list), shown as [`project_label`] shows it.
    fn property_label(&self, path: &str, property: &str) -> Option<String> {
        let value: Option<String> = self
            .connection()?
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
/// What "Make task" made: the task note and the thread pointing at it.
#[derive(Debug, Clone, Serialize)]
pub struct MadeTask {
    pub task: crate::tasks::TaskAddReport,
    pub thread: ThreadView,
}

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
    /// Whether whoever set the thread's reference could read the note, and
    /// the slug still names exactly that note: only then does
    /// `tasks log --post` post there.
    #[serde(default)]
    pub loggable: bool,
    /// Whether the caller started the thread or posted in it: only such a
    /// thread is picked when `tasks log --post` names none.
    #[serde(default)]
    pub mine: bool,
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
    /// Who the post reaches ([`audience`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audience: Option<Vec<String>>,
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

    /// Resolves the task references of `threads` for `caller` and derives
    /// what rows show from them and the index (`docs/specs/hub-rethink.md`
    /// §4.2–§4.3): the shown project and type, waiting on and no owner.
    pub(crate) fn show_tasks<'v>(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        threads: impl IntoIterator<Item = &'v mut ThreadView>,
        now: jiff::Timestamp,
    ) {
        let mut reader = None;
        let mut names = None;
        let addresses = self
            .answer_addresses(connection, caller)
            .unwrap_or_default();
        for thread in threads {
            // A row that cannot be derived keeps what it has.
            let _ = super::meta::derive_row(connection, &addresses, thread);
            if let Some((slug, at)) = &thread.task_slug {
                let reader = reader.get_or_insert_with(|| self.task_reader(caller));
                let task = reader
                    .as_ref()
                    .map_or_else(TaskRefView::hidden, |reader| reader.resolve(slug, at, now));
                let names = names.get_or_insert_with(|| self.project_names());
                super::meta::apply_task(thread, &task, names);
                thread.task = Some(task);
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
        let mut names = None;
        for item in items {
            if let Some((slug, at)) = &item.task_slug {
                let reader = reader.get_or_insert_with(|| self.task_reader(caller));
                let task = reader
                    .as_ref()
                    .map_or_else(TaskRefView::hidden, |reader| reader.resolve(slug, at, now));
                let names = names.get_or_insert_with(|| self.project_names());
                if let Some(project) = super::meta::task_shown_project(&task, names) {
                    item.thread_project = Some(project);
                }
                item.task = Some(task);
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
        self.show_tasks(connection, caller, std::iter::once(&mut view), now);
        Ok(view)
    }

    /// Checks the slug a post or `set_thread_task` names (§6.1–§6.2) and
    /// returns it with the fingerprint of the note it names
    /// ([`note_fingerprint`]), which vets the reference. A caller may name
    /// only a task note they may read now, so a reference always comes from
    /// a reader of its note; a slug no note has is accepted ("not yet
    /// synced") only from a caller who reads the whole vault, and is not
    /// vetted: there is no note yet to tie it to. Both refusals read the
    /// same, so a refusal tells a restricted caller nothing about notes they
    /// may not read. A slug the caller sees on several notes is refused as
    /// ambiguous. Without a vault the reference is kept but not vetted.
    pub(crate) fn check_task_reference(
        &self,
        caller: &HubCaller,
        slug: &str,
    ) -> Result<(String, Option<String>), HubError> {
        let slug = validate_slug(slug)?;
        let Some(reader) = self.task_reader(caller) else {
            return Ok((slug, None));
        };
        let matches = reader.matches(&slug);
        if matches.is_empty() && reader.unrestricted() {
            return Ok((slug, None));
        }
        if matches.is_empty() || !matches.iter().all(|path| reader.may_read(path)) {
            return Err(HubError::argument(
                "task",
                format!("no task note you may read has the slug `{slug}`"),
            ));
        }
        if matches.len() > 1 {
            return Err(HubError::argument(
                "task",
                format!(
                    "task slug `{slug}` is ambiguous: {} share it; give one of them its own `{}`",
                    matches.join(", "),
                    reader.id_property
                ),
            ));
        }
        let note = note_fingerprint(&matches[0]);
        Ok((slug, Some(note)))
    }

    /// The caller's participant key that has a post in thread `thread`, if
    /// any: they started it or posted in it. Being addressed is not enough.
    pub(crate) fn own_key_in(
        connection: &Connection,
        caller: &HubCaller,
        thread: &str,
    ) -> Result<Option<String>, HubError> {
        let mut keys = caller.own_participants();
        keys.push(caller.reader());
        for key in keys {
            if super::index::posted_as(connection, thread, &key, u64::MAX)? {
                return Ok(Some(key));
            }
        }
        Ok(None)
    }

    /// Who may move thread `thread`'s reference, as the fold will check it
    /// (§6.2): an operator, named `operator:human:<name>`, or the caller's
    /// participant key that has a post in the thread ([`Self::own_key_in`]:
    /// its starter or an earlier poster, an addressee only once they replied). `Err` for anyone else.
    pub(crate) fn task_setter(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        thread: &str,
    ) -> Result<String, HubError> {
        if let Some(human) = caller.human.as_deref() {
            if super::is_operator(&self.config, human) {
                return Ok(format!("operator:human:{human}"));
            }
        }
        if let Some(key) = Self::own_key_in(connection, caller, thread)? {
            return Ok(key);
        }
        Err(HubError::PermissionDenied(
            "only the thread's starter, those who posted in it before and operators set its task"
                .to_string(),
        ))
    }

    /// The record that points thread `thread_id` at `task`, set by `by`
    /// ([`Self::task_setter`]).
    pub(crate) fn task_set_record(
        by: String,
        thread_id: &str,
        task: Option<(String, Option<String>)>,
        now: jiff::Timestamp,
    ) -> Result<HubRecord, HubError> {
        let (task, note) = task.map_or((None, None), |(slug, note)| (Some(slug), note));
        HubRecord::new(
            TYPE_THREAD_TASK_SET,
            Some(thread_id.to_string()),
            &ThreadTaskSetData {
                thread: thread_id.to_string(),
                task,
                by,
                note,
            },
            now,
        )
    }

    /// "Make task" (`docs/specs/hub-rethink.md` §6): a task note from
    /// the thread's title (or `title`) and project, with the vault's
    /// task defaults, written under `guard` (the person's profile),
    /// and set as the thread's task. The project goes to `[hub]
    /// project_property`. Answers `{task, thread}`.
    pub fn make_thread_task(
        &self,
        caller: &HubCaller,
        guard: &vulcan_core::ProfilePermissionGuard,
        profile_name: &str,
        thread_id: &str,
        title: Option<&str>,
        now: jiff::Timestamp,
    ) -> Result<MadeTask, HubError> {
        let Some(paths) = self.vault.clone() else {
            return Err(HubError::Invalid(
                "this hub has no vault to write a task note in".to_string(),
            ));
        };
        if caller.access.access < vulcan_core::HubAccess::Post {
            return Err(HubError::PermissionDenied(
                "this connection may not post in the hub, so it cannot set a thread's task"
                    .to_string(),
            ));
        }
        let connection = self.connection(now)?;
        let thread = self.visible_thread(&connection, caller, thread_id)?;
        // Checked before the note is written: one who may not set the
        // thread's task must not leave an orphan note behind.
        self.task_setter(&connection, caller, &thread.id)?;
        if thread.task.is_some() {
            return Err(HubError::Conflict(
                "this thread already has a task; clear it first".to_string(),
            ));
        }
        drop(connection);
        let title = title
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .unwrap_or(&thread.title)
            .to_string();
        let mut args = serde_json::json!({
            "text": title,
            "kind": "tasknote",
            "no_nlp": true,
        });
        if let (Some(project), Some(property)) = (
            thread.project.as_deref(),
            self.config.project_property.as_deref(),
        ) {
            if property == "projects" {
                args["projects"] = serde_json::json!([project]);
            } else {
                args["fields"] = serde_json::json!({ property: project });
            }
        }
        let args: crate::mcp_protocol::McpTaskCreateArgs =
            serde_json::from_value(args).map_err(|error| HubError::Internal(error.to_string()))?;
        let report =
            crate::mcp_tasks::task_create(&paths, guard, profile_name, args).map_err(|error| {
                match error {
                    crate::mcp_protocol::McpMethodError::JsonRpc { message, .. }
                    | crate::mcp_protocol::McpMethodError::Tool { message, .. } => {
                        HubError::Invalid(message)
                    }
                }
            })?;
        let crate::mcp_tasks::McpTaskCreateReport::Tasknote(made) = report else {
            return Err(HubError::Internal(
                "a task note was asked for and an inline task made".to_string(),
            ));
        };
        let thread = self.set_thread_task(caller, thread_id, Some(&made.slug), now)?;
        Ok(MadeTask {
            task: *made,
            thread,
        })
    }

    /// Sets or clears (`None`) the task reference of a thread `caller` can
    /// see: its starter, one who posted in it, or an operator (§6.2).
    /// Setting the slug a thread already has records it again when it now
    /// names another note, or names one where it named none (a migrated or
    /// not yet synced reference), so a reader of the note can vet it.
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
        let connection = self.connection(now)?;
        let thread = self.visible_thread(&connection, caller, thread_id)?;
        let by = self.task_setter(&connection, caller, &thread.id)?;
        let task = task
            .map(|slug| self.check_task_reference(caller, slug))
            .transpose()?;
        let changes = task_changes(&thread, task.as_ref());
        drop(connection);
        if changes {
            let record = Self::task_set_record(by, &thread.id, task, now)?;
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
        // Vetted while the slug names the very note its setter could read.
        let note = (task.state == TaskRefState::Linked)
            .then(|| task.path.as_deref().map(note_fingerprint))
            .flatten();
        let mut threads = Vec::with_capacity(ids.len());
        for (id, set_for, mine) in ids {
            let loggable = set_for.is_some() && set_for == note;
            let tail = self.thread_tail(caller, &id, MAX_PAGE, now)?;
            let asks = tail
                .posts
                .into_iter()
                .filter_map(|post| post.ask.map(|ask| *ask))
                .collect();
            threads.push(TaskThread {
                thread: tail.thread,
                asks,
                loggable,
                mine,
            });
        }
        Ok(TaskThreads { task, threads })
    }

    /// Visible threads referencing `slug`, newest activity first, each with
    /// the fingerprint of the note its reference was vetted for and whether
    /// the caller took part in it.
    pub(crate) fn task_thread_ids(
        &self,
        caller: &HubCaller,
        slug: &str,
        now: jiff::Timestamp,
    ) -> Result<Vec<(String, Option<String>, bool)>, HubError> {
        let connection = self.connection(now)?;
        let (visible, mut values) = self.visibility_filter(caller);
        values.push(rusqlite::types::Value::Text(slug.to_string()));
        let mut statement = connection
            .prepare(&format!(
                "SELECT t.id, t.task_note FROM threads t WHERE {visible} AND t.task = ?
                 ORDER BY t.last_seq DESC LIMIT {MAX_PAGE}"
            ))
            .map_err(sql)?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(values.iter()), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        rows.into_iter()
            .map(|(id, note)| {
                let mine = Self::own_key_in(&connection, caller, &id)?.is_some();
                Ok((id, note, mine))
            })
            .collect()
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
    /// `post` posts it to the task's thread ([`Self::task_post_target`]):
    /// `thread` when given, else the one thread that qualifies; with several
    /// the call is refused before anything is written. The person must be
    /// declared, may post, and every profile bounding them must admit
    /// reading and writing the note.
    pub fn task_log(
        &self,
        caller: &HubCaller,
        request: &crate::tasks::TaskLogRequest,
        post: TaskLogPost<'_>,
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
        let log_error = |error: crate::AppError| match error.code() {
            Some("not_found") => HubError::NotFound(error.to_string()),
            Some("permission_denied") => HubError::PermissionDenied(error.to_string()),
            _ => HubError::Invalid(error.to_string()),
        };
        // Plan first: an unknown or unwritable note, or a post with no
        // single thread to go to, writes nothing.
        let planned = crate::tasks::task_log(
            reader.paths,
            &crate::tasks::TaskLogRequest {
                dry_run: true,
                ..request.clone()
            },
            &access,
        )
        .map_err(log_error)?;
        let target = match post {
            TaskLogPost::To(thread) => self.task_post_target(caller, &planned.task, thread, now)?,
            TaskLogPost::No => None,
        };
        if request.dry_run {
            return Ok(TaskLogOutcome {
                log: planned,
                post: None,
                post_skipped: None,
                audience: target.as_ref().map(audience),
            });
        }
        let log = crate::tasks::task_log(reader.paths, request, &access).map_err(log_error)?;
        drop(reader);
        self.refresh_vault(&log.changed_paths);
        let TaskLogPost::To(named) = post else {
            return Ok(TaskLogOutcome {
                log,
                post: None,
                post_skipped: None,
                audience: None,
            });
        };
        // Picked again now the line is written: the threads, or the note
        // the slug names, may have changed since the plan.
        let skipped = |reason: String| TaskLogOutcome {
            log: log.clone(),
            post: None,
            post_skipped: Some(reason),
            audience: None,
        };
        let thread = match self.task_post_target(caller, &log.task, named, now) {
            Ok(Some(thread)) => thread,
            Ok(None) => return Ok(skipped(NO_LOG_THREAD.to_string())),
            Err(error) => return Ok(skipped(error.to_string())),
        };
        let outcome = self.post(
            caller,
            &super::PostRequest {
                thread: Some(thread.id.clone()),
                body: task_log_post_body(&request.text),
                ..super::PostRequest::default()
            },
            now,
        )?;
        Ok(TaskLogOutcome {
            log,
            audience: Some(audience(&outcome.thread)),
            post: Some(outcome),
            post_skipped: None,
        })
    }

    /// Brings a log write into the vault's index and history, as the CLI
    /// and MCP writes do: refreshed at once, committed when the vault
    /// auto-commits. Failures leave the line written and are not errors.
    fn refresh_vault(&self, changed: &[String]) {
        let Some(paths) = &self.vault else {
            return;
        };
        let _ = crate::scan::refresh_cache_for_paths(paths, changed);
        let _ = crate::commit::AutoCommitPolicy::for_mutation(paths, false).commit(
            paths,
            "tasks log",
            changed,
            None,
            vulcan_core::Verbosity::Quiet,
        );
    }

    /// The thread a log line about `slug` may be posted to (§6.2): one the
    /// caller can see whose reference a reader of the note set to that very
    /// note ([`TaskThread::loggable`]), never one set by the migration, by
    /// someone who could not read the note, or for a note the slug no longer
    /// names, so the post shows the note's content only where a reader of it
    /// chose to point. `thread` names it ([`pick_log_thread`] says which
    /// are picked unnamed).
    pub fn task_post_target(
        &self,
        caller: &HubCaller,
        slug: &str,
        thread: Option<&str>,
        now: jiff::Timestamp,
    ) -> Result<Option<ThreadView>, HubError> {
        Self::require_read(caller)?;
        pick_log_thread(self.task_threads(caller, slug, now)?, slug, thread)
    }

    /// Posts a log line about `slug` to its thread ([`Self::task_post_target`])
    /// for the CLI and MCP `task_log`, which wrote the line themselves.
    /// `Ok(None)` when no thread qualifies.
    pub fn task_log_post(
        &self,
        caller: &HubCaller,
        slug: &str,
        text: &str,
        thread: Option<&str>,
        now: jiff::Timestamp,
    ) -> Result<Option<super::PostOutcome>, HubError> {
        let Some(target) = self.task_post_target(caller, slug, thread, now)? else {
            return Ok(None);
        };
        self.post(
            caller,
            &super::PostRequest {
                thread: Some(target.id),
                body: task_log_post_body(text),
                ..super::PostRequest::default()
            },
            now,
        )
        .map(Some)
    }

    /// The migration's references (§9.2): a thread titled `Task <slug>`
    /// without one gets one when exactly one task note has the slug. It runs
    /// once per stream: its first run appends a `thread_tasks` migration
    /// marker, and only threads started before the first marker in the
    /// stream are migrated (the fold checks it too), so a thread titled
    /// `Task <slug>` today never gets a reference this way. A stream whose
    /// start was trimmed away never runs it: without the marker nothing
    /// tells whether it ran, and running again would migrate threads
    /// started since. Its references are not vetted. Record ids derive from
    /// the thread, so devices racing write one.
    pub(crate) fn task_migration_records(
        &self,
        connection: &Connection,
        now: jiff::Timestamp,
    ) -> Result<Vec<HubRecord>, HubError> {
        let Some(paths) = &self.vault else {
            return Ok(Vec::new());
        };
        if super::index::meta(connection, "thread_tasks_migration_seq")?.is_some()
            || super::index::meta(connection, "thread_tasks_migration_skipped")?.is_some()
        {
            return Ok(Vec::new());
        }
        if self.store.bounds()?.start > 0 {
            // Remembered until the index is rebuilt, so a trimmed stream is
            // not asked for its bounds on every connection.
            super::index::set_meta(connection, "thread_tasks_migration_skipped", "trimmed")?;
            return Ok(Vec::new());
        }
        let mut records = vec![HubRecord::new(
            super::record::TYPE_HUB_MIGRATION,
            None,
            &super::record::HubMigrationData {
                migration: "thread_tasks".to_string(),
            },
            now,
        )?];
        let mut statement = connection
            .prepare(
                "SELECT * FROM threads WHERE task IS NULL AND title LIKE 'Task %'
                 ORDER BY created_seq",
            )
            .map_err(sql)?;
        let threads = statement
            .query_map([], thread_from_row)
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        if threads.is_empty() {
            return Ok(records);
        }
        let reader = TaskReader::new(paths, &HubCaller::human("hub"), None);
        for thread in &threads {
            let Some(slug) = thread.title.strip_prefix("Task ").map(str::trim) else {
                continue;
            };
            if !vulcan_core::tasknotes::valid_task_slug(slug) || slug.contains(' ') {
                continue;
            }
            if reader.matches(slug).len() != 1 {
                continue;
            }
            let id = format!("{}.task", thread.id);
            let already: Option<String> = connection
                .query_row("SELECT id FROM seen WHERE id = ?1", [&id], |row| row.get(0))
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
                    note: None,
                },
                now,
            )?;
            record.id = id;
            records.push(record);
        }
        Ok(records)
    }
}

/// Whether `task_log` also posts its line, and to which thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskLogPost<'a> {
    /// Only the log line.
    No,
    /// The line, posted to the named thread, else the one that qualifies
    /// ([`Hub::task_post_target`]).
    To(Option<&'a str>),
}

impl<'a> TaskLogPost<'a> {
    /// `To(thread)` when `post`, else `No`.
    #[must_use]
    pub fn when(post: bool, thread: Option<&'a str>) -> Self {
        if post {
            Self::To(thread)
        } else {
            Self::No
        }
    }
}

/// Why `tasks log --post` made no post.
pub const NO_LOG_THREAD: &str =
    "no thread you can see references this task with a reference set by a reader of the note";

/// Who a post to `thread` reaches: its topic, when it has one, and its
/// participants, as `topic:<name>` and participant keys.
#[must_use]
pub fn audience(thread: &ThreadView) -> Vec<String> {
    thread
        .topic
        .iter()
        .map(|topic| format!("topic:{topic}"))
        .chain(thread.participants.iter().cloned())
        .collect()
}

/// Whether pointing `thread` at `task` records anything: another slug, or
/// the same slug now vetted for a note it was not vetted for before.
pub(crate) fn task_changes(
    thread: &super::index::IndexedThread,
    task: Option<&(String, Option<String>)>,
) -> bool {
    let current = thread.task.as_ref().map(|(slug, _)| slug);
    match task {
        None => current.is_some(),
        Some((slug, note)) => {
            current != Some(slug) || (note.is_some() && *note != thread.task_note)
        }
    }
}

/// [`Hub::task_post_target`] over threads already listed, for clients that
/// list them from a remote hub before writing. Only loggable threads
/// qualify. A named thread must be one of them. Unnamed, the one loggable
/// thread the caller started or posted in is picked; any other loggable
/// thread must be named, so a log line never goes unasked to a thread
/// someone else pointed at the note. `None` when no thread is loggable.
///
/// # Errors
///
/// When `thread` is not one of the loggable threads, or none is named and
/// the loggable threads are not exactly one of the caller's own.
pub fn pick_log_thread(
    listed: TaskThreads,
    slug: &str,
    thread: Option<&str>,
) -> Result<Option<ThreadView>, HubError> {
    let loggable: Vec<TaskThread> = listed
        .threads
        .into_iter()
        .filter(|thread| thread.loggable)
        .collect();
    if let Some(id) = thread {
        return loggable
            .into_iter()
            .find(|thread| thread.thread.id == id)
            .map(|thread| Some(thread.thread))
            .ok_or_else(|| {
                HubError::argument(
                    "thread",
                    format!(
                        "thread `{id}` is not one you can see whose reference to `{slug}` a \
                         reader of the note set"
                    ),
                )
            });
    }
    if loggable.is_empty() {
        return Ok(None);
    }
    let mine = loggable.iter().filter(|thread| thread.mine).count();
    if mine == 1 {
        return Ok(loggable
            .into_iter()
            .find(|thread| thread.mine)
            .map(|thread| thread.thread));
    }
    let listed = loggable
        .iter()
        .map(|thread| {
            format!(
                "{} ({}; reaches {})",
                thread.thread.id,
                thread.thread.title,
                audience(&thread.thread).join(", ")
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    Err(HubError::argument(
        "thread",
        if mine > 1 {
            format!("several of your threads reference `{slug}`; name the one to post to: {listed}")
        } else {
            format!(
                "no thread you started or posted in references `{slug}`; name the one to post \
                 to: {listed}"
            )
        },
    ))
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
