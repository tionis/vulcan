//! Thread metadata (`docs/specs/hub-rethink.md` §4): a thread's project,
//! type, title, archived and pinned state, set by `thread.meta_set` records
//! and folded latest-per-key, and the project names a thread may belong to.

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Deserializer, Serialize};

use vulcan_core::config::project_file_format;
use vulcan_core::paths::{
    normalize_relative_input_path, secure_read_to_string, RelativePathOptions,
};
use vulcan_core::{HubConfig, VaultPaths};

use rusqlite::Connection;

use super::record::{HubRecord, TYPE_THREAD_META_SET};
use super::tasks::MAX_PROJECT_CHARS;
use super::{Hub, HubCaller, HubError};

/// Data of a [`super::record::TYPE_THREAD_META_SET`] record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadMetaSetData {
    pub thread: String,
    /// Who set it: the participant key (`grant:<key>`,
    /// `session:<label>/<key>`) or `human:<name>` for a person.
    pub by: String,
    pub fields: ThreadMetaFields,
    /// Stamped by the writing hub for operators and holders of a
    /// `[hub] triage_roles` role, which the fold cannot know.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub as_triage: bool,
}

/// The keys a `thread.meta_set` record changes. An absent key is left as
/// it is; `null` clears it (for `title`, back to the thread's first title).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadMetaFields {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub project: Option<Option<String>>,
    #[serde(
        rename = "type",
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub thread_type: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub title: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
}

impl ThreadMetaFields {
    /// The keys a caller may send.
    pub const KEYS: [&'static str; 5] = ["project", "type", "title", "archived", "pinned"];

    /// Reads the fields a caller sent (REST, MCP), refusing keys this
    /// version does not know: a misspelt key must not pass as "nothing to
    /// change". Records stay lenient, for streams from newer versions.
    ///
    /// # Errors
    ///
    /// When `fields` is not an object, holds an unknown key, or a value of
    /// the wrong type.
    pub fn deserialize_strict<'de, D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::Error as _;
        let value = serde_json::Value::deserialize(deserializer)?;
        let object = value
            .as_object()
            .ok_or_else(|| D::Error::custom("`fields` must be an object"))?;
        if let Some(key) = object
            .keys()
            .find(|key| !Self::KEYS.contains(&key.as_str()))
        {
            return Err(D::Error::custom(format!(
                "unknown thread field `{key}`; expected one of {}",
                Self::KEYS.join(", ")
            )));
        }
        serde_json::from_value(value).map_err(D::Error::custom)
    }

    /// Whether the record changes nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.project.is_none()
            && self.thread_type.is_none()
            && self.title.is_none()
            && self.archived.is_none()
            && self.pinned.is_none()
    }

    /// The keys set, in a fixed order.
    #[must_use]
    pub fn keys(&self) -> Vec<&'static str> {
        [
            ("project", self.project.is_some()),
            ("type", self.thread_type.is_some()),
            ("title", self.title.is_some()),
            ("archived", self.archived.is_some()),
            ("pinned", self.pinned.is_some()),
        ]
        .into_iter()
        .filter_map(|(key, set)| set.then_some(key))
        .collect()
    }
}

/// A key that is present, `null` included: `Some(None)` for `null`.
#[allow(clippy::option_option)] // absent, null and a value differ here
fn present<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Who may set which key (§4.1), the same in the writer and the fold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetaRight {
    /// `project` and `type`: the starter, an earlier poster, a person or
    /// triage.
    Poster,
    /// `title`: the starter, a person or triage.
    Starter,
    /// `archived` and `pinned`: a person or triage.
    Triage,
}

/// The right key `key` needs.
#[must_use]
pub fn meta_right(key: &str) -> MetaRight {
    match key {
        "project" | "type" => MetaRight::Poster,
        "title" => MetaRight::Starter,
        _ => MetaRight::Triage,
    }
}

/// Who a participant key is for archive and starter checks: a person, or a
/// grant with all its sessions (any session of a grant counts as it).
#[must_use]
pub fn principal_key(key: &str) -> String {
    super::index::read_principal(key)
}

/// A thread type as a record may hold it: lowercase, valid, not reserved.
#[must_use]
pub fn clean_thread_type(value: &str) -> Option<String> {
    let value = value.trim().to_lowercase();
    (vulcan_core::config::valid_thread_type(&value)
        && !vulcan_core::config::RESERVED_THREAD_TYPES.contains(&value.as_str()))
    .then_some(value)
}

/// A project as a record may hold it: sanitized, at most
/// [`MAX_PROJECT_CHARS`], not empty.
#[must_use]
pub fn clean_project(value: &str) -> Option<String> {
    let text: String = super::sanitize_title(value)
        .chars()
        .take(MAX_PROJECT_CHARS)
        .collect();
    (!text.is_empty()).then_some(text)
}

/// A title as a record may hold it: sanitized, at most
/// [`super::MAX_TITLE_CHARS`], not empty.
#[must_use]
pub fn clean_title(value: &str) -> Option<String> {
    let text: String = super::sanitize_title(value)
        .chars()
        .take(super::MAX_TITLE_CHARS)
        .collect();
    (!text.is_empty()).then_some(text)
}

/// The most valid project names a hint lists.
pub const MAX_HINT_PROJECTS: usize = 20;

/// The project names a hub knows (§4.2): `[hub.projects] names` plus the
/// keys of `table` in the vault file `from`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProjectNames {
    /// The names in their configured spelling, deduplicated
    /// case-insensitively, first spelling kept.
    pub names: Vec<String>,
    /// Whether projects are configured at all; unconfigured, `project` is
    /// free text.
    pub configured: bool,
    /// Why the `from` file gave no names, if it did not.
    pub diagnostics: Vec<String>,
}

impl ProjectNames {
    /// The configured spelling of `value`, compared case-insensitively
    /// after trimming; `None` when projects are configured and none
    /// matches. Unconfigured, the sanitized free text (at most 24
    /// characters), or `None` when nothing is left.
    #[must_use]
    pub fn resolve(&self, value: &str) -> Option<String> {
        if self.configured {
            let wanted = value.trim().to_lowercase();
            self.names
                .iter()
                .find(|name| name.trim().to_lowercase() == wanted)
                .cloned()
        } else {
            clean_project(value)
        }
    }

    /// Whether `value` names a configured project.
    #[must_use]
    pub fn contains(&self, value: &str) -> bool {
        self.configured && self.resolve(value).is_some()
    }

    /// Up to [`MAX_HINT_PROJECTS`] valid names, comma-separated, with "…"
    /// when there are more.
    #[must_use]
    pub fn listing(&self) -> String {
        let mut text = self
            .names
            .iter()
            .take(MAX_HINT_PROJECTS)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if self.names.len() > MAX_HINT_PROJECTS {
            text.push_str(", …");
        }
        if text.is_empty() {
            text.push_str("(none)");
        }
        text
    }
}

/// Reads the project names `config` declares, the `from` file relative to
/// `vault`. Without a vault, or when the file cannot be read, only `names`
/// count, with a diagnostic.
#[must_use]
pub fn project_names(config: &HubConfig, vault: Option<&VaultPaths>) -> ProjectNames {
    let projects = &config.projects;
    let mut result = ProjectNames {
        configured: !projects.is_empty(),
        ..ProjectNames::default()
    };
    let mut seen = BTreeSet::new();
    let mut long = Vec::new();
    // A name longer than a record holds is left out (the config check
    // refuses it in `names`), so the writer never stores a name the fold
    // would cut.
    let mut add = |name: &str, names: &mut Vec<String>| {
        let name = super::sanitize_title(name);
        if name.chars().count() > MAX_PROJECT_CHARS {
            long.push(name);
        } else if !name.is_empty() && seen.insert(name.to_lowercase()) {
            names.push(name);
        }
    };
    for name in &projects.names {
        add(name, &mut result.names);
    }
    if let Some(from) = &projects.from {
        match vault {
            None => result.diagnostics.push(format!(
                "hub.projects.from `{from}`: no vault to read it from"
            )),
            Some(vault) => {
                match read_project_keys(vault.vault_root(), from, projects.table.as_deref()) {
                    Ok(keys) => {
                        for key in keys {
                            add(&key, &mut result.names);
                        }
                    }
                    Err(message) => result
                        .diagnostics
                        .push(format!("hub.projects.from `{from}`: {message}")),
                }
            }
        }
    }
    for name in long {
        result.diagnostics.push(format!(
            "hub.projects: `{name}` is longer than {MAX_PROJECT_CHARS} characters and is left out"
        ));
    }
    result
}

fn read_project_keys(root: &Path, from: &str, table: Option<&str>) -> Result<Vec<String>, String> {
    let relative = normalize_relative_input_path(
        from,
        RelativePathOptions {
            expected_extension: None,
            append_extension_if_missing: false,
        },
    )
    .map_err(|_| "not a path inside the vault".to_string())?;
    let text = secure_read_to_string(root, Path::new(&relative)).map_err(|e| e.to_string())?;
    let value: serde_json::Value = if project_file_format(&relative) == Some("toml") {
        let parsed: toml::Value = toml::from_str(&text).map_err(|e| e.to_string())?;
        serde_json::to_value(parsed).map_err(|e| e.to_string())?
    } else {
        yaml_serde::from_str(&text).map_err(|e| e.to_string())?
    };
    let object = match table {
        Some(table) => value.get(table),
        None => Some(&value),
    }
    .and_then(serde_json::Value::as_object)
    .ok_or_else(|| match table {
        Some(table) => format!("no table `{table}`"),
        None => "the top level is not a table".to_string(),
    })?;
    Ok(object.keys().cloned().collect())
}

/// The most pinned threads one project (or "no project") may have.
pub const MAX_PINNED_PER_PROJECT: u64 = 3;

/// A key `set_thread_meta` did not write, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedKey {
    pub key: String,
    pub reason: String,
    /// Not allowed (as opposed to changing nothing): when every key is,
    /// the call is refused.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub refused: bool,
}

/// What `thread_set` did (or, on a dry run, would do).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadMetaOutcome {
    /// The thread as it is after the change (before it, on a dry run).
    pub thread: super::ThreadView,
    /// The keys written, with the values they get (`null` clears).
    #[serde(default)]
    pub changes: serde_json::Map<String, serde_json::Value>,
    /// Keys left out: not allowed, refused, or already so.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<SkippedKey>,
    /// Advice for the caller, such as an unknown project's valid names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
}

/// A thread type and project a post starting a thread asks for, checked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct StartMeta {
    pub project: Option<String>,
    pub thread_type: Option<String>,
    pub hints: Vec<String>,
}

impl Hub {
    /// The hub's project names, read afresh (the `from` file may change).
    #[must_use]
    pub fn project_names(&self) -> ProjectNames {
        project_names(&self.config, self.vault.as_ref())
    }

    /// Whether `caller` may triage: an operator, or a holder of a
    /// `[hub] triage_roles` role (a person by name, a grant by its current
    /// name, as for answers to a role).
    #[must_use]
    pub fn is_triage(&self, caller: &HubCaller) -> bool {
        if self.is_operator_caller(caller) {
            return true;
        }
        let member = match &caller.human {
            Some(human) => format!("human:{human}"),
            None => format!("grant:{}", caller.grant_name),
        };
        self.config.holds_triage_role(&member)
    }

    /// Checks a thread type for `caller`: one of `[hub] thread_types`, and
    /// `incident` only for a person or triage until incidents get their
    /// own capability (S6).
    pub(crate) fn check_thread_type(
        &self,
        caller: &HubCaller,
        parameter: &'static str,
        value: &str,
    ) -> Result<String, HubError> {
        let types = self.config.effective_thread_types();
        let wanted = value.trim().to_lowercase();
        if wanted == "main" || !types.contains(&wanted) {
            return Err(HubError::argument(
                parameter,
                format!(
                    "unknown thread type `{value}`; this hub has {}",
                    types.join(", ")
                ),
            ));
        }
        if wanted == "incident" && caller.human.is_none() && !self.is_triage(caller) {
            return Err(HubError::PermissionDenied(
                "only a person or triage may mark a thread `incident` (agents get an incidents capability later)".to_string(),
            ));
        }
        Ok(wanted)
    }

    /// The project and type a post starting a thread asks for: the type
    /// checked ([`Self::check_thread_type`]), the project resolved against
    /// the configured names, an unknown or missing one left out with a hint.
    pub(crate) fn start_meta(
        &self,
        caller: &HubCaller,
        project: Option<&str>,
        thread_type: Option<&str>,
    ) -> Result<StartMeta, HubError> {
        let mut meta = StartMeta {
            thread_type: thread_type
                .map(|value| self.check_thread_type(caller, "thread_type", value))
                .transpose()?,
            ..StartMeta::default()
        };
        let names = self.project_names();
        match project {
            Some(value) => {
                meta.project = names.resolve(value);
                if meta.project.is_none() && names.configured {
                    meta.hints.push(format!(
                        "not stored: unknown project `{}`; valid: {}",
                        super::sanitize_title(value),
                        names.listing()
                    ));
                }
            }
            None if names.configured => meta.hints.push(format!(
                "no project: give `project`, one of {}",
                names.listing()
            )),
            None => {}
        }
        Ok(meta)
    }

    /// Sets thread metadata (`docs/specs/hub-rethink.md` §4.1) in a thread
    /// `caller` may see, or, for a person or triage, may read. Each key is
    /// checked as the fold will check it; keys that fail are skipped and
    /// listed, and when every key fails the call is refused. Keys that
    /// change nothing are dropped, and with none left nothing is written.
    #[allow(clippy::too_many_lines)] // one check per key, read top to bottom
    pub fn set_thread_meta(
        &self,
        caller: &HubCaller,
        thread_id: &str,
        fields: &ThreadMetaFields,
        dry_run: bool,
        now: jiff::Timestamp,
    ) -> Result<ThreadMetaOutcome, HubError> {
        if caller.access.access < vulcan_core::HubAccess::Post {
            return Err(HubError::PermissionDenied(
                "this connection may not post in the hub, so it cannot change a thread".to_string(),
            ));
        }
        if fields.is_empty() {
            return Err(HubError::argument(
                "fields",
                "give at least one of project, type, title, archived, pinned",
            ));
        }
        let connection = self.connection(now)?;
        let person = caller.human.is_some();
        let triage = self.is_triage(caller);
        // People and triage also change threads they only read (operator
        // view, open reading); other agents only threads they take part in.
        let thread = if person || triage {
            self.readable_thread(&connection, caller, thread_id)?
        } else {
            self.visible_thread(&connection, caller, thread_id)?
        };
        let by = match &caller.human {
            Some(human) => format!("human:{human}"),
            None => Self::own_key_in(&connection, caller, &thread.id)?
                .unwrap_or_else(|| caller.reader()),
        };
        let trusted = person || triage;
        let poster = super::index::posted_as(&connection, &thread.id, &by, u64::MAX)?;
        let starter = thread
            .starter
            .as_ref()
            .is_some_and(|starter| match &starter.human {
                Some(human) => by == format!("human:{human}"),
                None => principal_key(&by) == format!("grant:{}", starter.grant_key),
            });
        let mut kept = ThreadMetaFields::default();
        let mut skipped = Vec::new();
        let mut hints = Vec::new();
        // `refused`: not allowed (as opposed to changing nothing).
        let mut skip = |key: &str, reason: String, refused: bool| {
            skipped.push(SkippedKey {
                key: key.to_string(),
                reason,
                refused,
            });
        };
        let denied = |key: &str| -> bool {
            let allowed = trusted
                || match meta_right(key) {
                    MetaRight::Poster => poster,
                    MetaRight::Starter => starter,
                    MetaRight::Triage => false,
                };
            !allowed
        };
        if let Some(project) = &fields.project {
            if denied("project") {
                skip("project", "only the thread's starter, those who posted in it, people and triage set its project".to_string(), true);
            } else {
                match project.as_deref() {
                    None if thread.project.is_none() => {
                        skip("project", "the thread has no project".to_string(), false);
                    }
                    None => kept.project = Some(None),
                    Some(value) => {
                        let names = self.project_names();
                        match names.resolve(value) {
                            None if names.configured => hints.push(format!(
                                "not stored: unknown project `{}`; valid: {}",
                                super::sanitize_title(value),
                                names.listing()
                            )),
                            None => skip("project", "the project is empty".to_string(), false),
                            Some(name) if thread.project.as_deref() == Some(name.as_str()) => {
                                skip(
                                    "project",
                                    "the thread is in that project already".to_string(),
                                    false,
                                );
                            }
                            Some(name) => kept.project = Some(Some(name)),
                        }
                    }
                }
            }
        }
        if let Some(thread_type) = &fields.thread_type {
            if denied("type") {
                skip("type", "only the thread's starter, those who posted in it, people and triage set its type".to_string(), true);
            } else {
                match thread_type.as_deref() {
                    None if thread.thread_type.is_none() => {
                        skip(
                            "type",
                            "the thread has no type (it is chat)".to_string(),
                            false,
                        );
                    }
                    None => kept.thread_type = Some(None),
                    Some(value) => match self.check_thread_type(caller, "fields", value) {
                        Err(HubError::PermissionDenied(reason)) => skip("type", reason, true),
                        Err(error) => return Err(error),
                        Ok(name) if thread.thread_type.as_deref() == Some(name.as_str()) => {
                            skip(
                                "type",
                                "the thread has that type already".to_string(),
                                false,
                            );
                        }
                        Ok(name) => kept.thread_type = Some(Some(name)),
                    },
                }
            }
        }
        if let Some(title) = &fields.title {
            if denied("title") {
                skip(
                    "title",
                    "only the thread's starter, people and triage rename it".to_string(),
                    true,
                );
            } else {
                let wanted = match title.as_deref() {
                    None => thread.title_start.clone(),
                    Some(text) => Some(clean_title(text).ok_or_else(|| {
                        HubError::argument("fields", "the title is empty after cleaning")
                    })?),
                };
                if wanted.as_deref() == Some(thread.title.as_str()) {
                    skip(
                        "title",
                        "the thread has that title already".to_string(),
                        false,
                    );
                } else {
                    kept.title = Some(title.as_deref().and(wanted));
                }
            }
        }
        if let Some(archived) = fields.archived {
            if denied("archived") {
                skip(
                    "archived",
                    "only people and triage archive threads".to_string(),
                    true,
                );
            } else if archived == thread.archived_by.is_some() {
                skip(
                    "archived",
                    if archived {
                        "the thread is archived already"
                    } else {
                        "the thread is not archived"
                    }
                    .to_string(),
                    false,
                );
            } else {
                kept.archived = Some(archived);
            }
        }
        if let Some(pinned) = fields.pinned {
            if denied("pinned") {
                skip(
                    "pinned",
                    "only people and triage pin threads".to_string(),
                    true,
                );
            } else if pinned == thread.pinned {
                skip(
                    "pinned",
                    if pinned {
                        "the thread is pinned already"
                    } else {
                        "the thread is not pinned"
                    }
                    .to_string(),
                    false,
                );
            } else {
                kept.pinned = Some(pinned);
            }
        }
        // The pin cap counts the project the thread ends up in: a pin and a
        // move in one call, or a pinned thread moved, count the target's
        // pins. An archived thread's pin counts once it comes back.
        let target = match &kept.project {
            Some(project) => project.clone(),
            None => thread.project.clone(),
        };
        let pinned_after = kept.pinned.unwrap_or(thread.pinned);
        let archived_after = kept.archived.unwrap_or(thread.archived_by.is_some());
        let moved = kept.project.is_some();
        if pinned_after
            && !archived_after
            && (kept.pinned == Some(true) || moved || kept.archived == Some(false))
            && pinned_in(&connection, &thread.id, target.as_deref())? >= MAX_PINNED_PER_PROJECT
        {
            let reason = format!(
                "{} has {MAX_PINNED_PER_PROJECT} pinned threads already; unpin one first",
                project_label(target.as_deref())
            );
            if kept.pinned == Some(true) {
                kept.pinned = None;
                skip("pinned", reason, true);
            } else if moved {
                kept.project = None;
                skip("project", reason, true);
            } else {
                kept.archived = None;
                skip("archived", reason, true);
            }
        }
        if kept.is_empty()
            && hints.is_empty()
            && !skipped.is_empty()
            && skipped.iter().all(|skip| skip.refused)
        {
            return Err(HubError::PermissionDenied(
                skipped
                    .iter()
                    .map(|skip| format!("`{}`: {}", skip.key, skip.reason))
                    .collect::<Vec<_>>()
                    .join("; "),
            ));
        }
        if let Some(Some(project)) = &kept.project {
            if let Some(shown) = self.task_project(caller, &thread, now) {
                if !shown.eq_ignore_ascii_case(project) {
                    hints.push(format!(
                        "stored; the thread shows its task's project `{shown}` to readers of the task note"
                    ));
                }
            }
        }
        if !kept.is_empty() && caller.human.is_none() && !dry_run {
            self.check_meta_rate(&connection, caller, now)?;
        }
        let changes = match serde_json::to_value(&kept) {
            Ok(serde_json::Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        };
        drop(connection);
        if !kept.is_empty() && !dry_run {
            let record = HubRecord::new(
                TYPE_THREAD_META_SET,
                Some(thread.id.clone()),
                &ThreadMetaSetData {
                    thread: thread.id.clone(),
                    by,
                    fields: kept,
                    as_triage: triage,
                },
                now,
            )?;
            self.append(&[record], now)?;
        }
        let connection = self.connection(now)?;
        let mut view = self.shown_thread(&connection, caller, &thread.id, now)?;
        view.read_only = self.read_only(&connection, caller, &thread.id)?;
        Ok(ThreadMetaOutcome {
            thread: view,
            changes,
            skipped,
            hints,
            dry_run,
        })
    }

    /// The project of `thread`'s task note as `caller` reads it, if any.
    fn task_project(
        &self,
        caller: &HubCaller,
        thread: &super::index::IndexedThread,
        now: jiff::Timestamp,
    ) -> Option<String> {
        let (slug, at) = thread.task.as_ref()?;
        let reader = self.task_reader(caller)?;
        reader.resolve(slug, at, now).project
    }

    /// `[hub.limits] meta_per_hour` for a grant: its records in this and
    /// the last clock hour, as thread reads count.
    fn check_meta_rate(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        now: jiff::Timestamp,
    ) -> Result<(), HubError> {
        let limit = u64::from(self.config.limits.meta_per_hour);
        let hour = super::index::read_hour(now);
        let previous = super::index::read_hour(
            now.checked_sub(jiff::SignedDuration::from_hours(1))
                .unwrap_or(jiff::Timestamp::UNIX_EPOCH),
        );
        let (current, before): (u64, u64) = connection
            .query_row(
                "SELECT IFNULL(SUM(CASE WHEN hour = ?2 THEN count END), 0),
                        IFNULL(SUM(CASE WHEN hour = ?3 THEN count END), 0)
                 FROM meta_counts WHERE grant_key = ?1",
                rusqlite::params![caller.grant_key, hour, previous],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(super::index::sql)?;
        if current + before < limit {
            return Ok(());
        }
        let start: jiff::Timestamp = format!("{hour}:00:00Z")
            .parse()
            .map_err(|error: jiff::Error| HubError::Internal(error.to_string()))?;
        let hours = if current >= limit { 2 } else { 1 };
        let retry = super::format_time(
            start
                .checked_add(jiff::SignedDuration::from_hours(hours))
                .unwrap_or(now),
        );
        Err(HubError::RateLimited {
            message: format!(
                "grant `{}` reached its limit of {limit} thread changes in this and the last clock hour ([hub.limits] meta_per_hour); the next is allowed at {retry}",
                caller.grant_name
            ),
            retry_after: retry,
        })
    }
}

/// Derives what a row shows from the index (`docs/specs/hub-rethink.md`
/// §4.1, §4.3): `ask` in place of `chat` while an ask in it is pending,
/// waiting on that ask's addressee (whether it is one of `addresses`, the
/// reader's own), the first post's kind on a `report` thread, and no owner
/// for a `report` with no task and no post by anyone but its starter.
pub(crate) fn derive_row(
    connection: &Connection,
    addresses: &[String],
    thread: &mut super::ThreadView,
) -> Result<(), HubError> {
    use rusqlite::OptionalExtension as _;
    let pending: Option<String> = connection
        .query_row(
            "SELECT to_addr FROM asks WHERE thread = ?1 AND state = 'pending'
             ORDER BY seq LIMIT 1",
            [&thread.id],
            |row| row.get(0),
        )
        .optional()
        .map_err(super::index::sql)?;
    if let Some(to) = pending {
        thread.waiting_on_me = addresses.contains(&to);
        thread.waiting_on = Some(address_label(connection, &to)?);
        if thread.thread_type == "chat" {
            thread.shown_type = "ask".to_string();
        }
    }
    if thread.thread_type == "report" {
        thread.report_kind = connection
            .query_row(
                "SELECT kind FROM posts WHERE thread = ?1 ORDER BY seq LIMIT 1",
                [&thread.id],
                |row| row.get(0),
            )
            .optional()
            .map_err(super::index::sql)?;
        if thread.task_slug.is_none() {
            let others: bool = connection
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM posts p JOIN threads t ON t.id = p.thread
                       WHERE p.thread = ?1 AND NOT (
                         CASE WHEN json_extract(t.starter_json, '$.human') IS NOT NULL
                              THEN p.sender_human = json_extract(t.starter_json, '$.human')
                              ELSE p.sender_human IS NULL
                                   AND p.sender_key = json_extract(t.starter_json, '$.grant_key')
                         END))",
                    [&thread.id],
                    |row| row.get(0),
                )
                .map_err(super::index::sql)?;
            thread.no_owner = !others;
        }
    }
    Ok(())
}

/// An ask addressee as rows show it: a person's name, `@role`, or a
/// grant's name.
fn address_label(connection: &Connection, address: &str) -> Result<String, HubError> {
    use rusqlite::OptionalExtension as _;
    Ok(match address.split_once(':') {
        Some(("human", name)) => name.to_string(),
        Some(("role", name)) => format!("@{name}"),
        Some(("grant", key)) => connection
            .query_row(
                "SELECT name FROM grant_names WHERE grant_key = ?1",
                [key],
                |row| row.get(0),
            )
            .optional()
            .map_err(super::index::sql)?
            .unwrap_or_else(|| key.to_string()),
        _ => address.to_string(),
    })
}

/// What a resolved task reference adds to a row: the task's project in
/// place of the thread's when the reader may read the note and it names a
/// configured project (any, with none configured), `task` in place of
/// `chat`, and the task's claimant when no ask waits.
pub(crate) fn apply_task(
    thread: &mut super::ThreadView,
    task: &super::TaskRefView,
    names: &ProjectNames,
) {
    if thread.shown_type == "chat" {
        thread.shown_type = "task".to_string();
    }
    if task.state != super::TaskRefState::Linked {
        return;
    }
    if let Some(project) = task_shown_project(task, names) {
        thread.project = Some(project);
    }
    if thread.waiting_on.is_none() {
        thread.waiting_on.clone_from(&task.claimant);
    }
}

/// The project a linked task shows in place of its thread's: its value
/// when it names a configured project (in the configured spelling), or any
/// value when none are configured (decision Q7).
pub(crate) fn task_shown_project(
    task: &super::TaskRefView,
    names: &ProjectNames,
) -> Option<String> {
    if task.state != super::TaskRefState::Linked {
        return None;
    }
    let project = task.project.as_ref()?;
    if names.configured {
        names.resolve(project)
    } else {
        Some(project.clone())
    }
}

/// Pinned, not archived threads in `thread`'s stored project ("no project"
/// is a group of its own), `thread` itself left out.
/// The pinned, unarchived threads in `project` ("No project" for `None`)
/// other than `thread`: what the pin cap counts.
pub(super) fn pinned_in(
    connection: &Connection,
    thread: &str,
    project: Option<&str>,
) -> Result<u64, HubError> {
    connection
        .query_row(
            "SELECT COUNT(*) FROM threads
             WHERE pinned = 1 AND archived_seq IS NULL AND id <> ?1
               AND ((?2 IS NULL AND project IS NULL) OR project = ?2)",
            rusqlite::params![thread, project],
            |row| row.get(0),
        )
        .map_err(super::index::sql)
}

/// How a project reads in a refusal.
fn project_label(project: Option<&str>) -> String {
    project.map_or_else(
        || "\"No project\"".to_string(),
        |p| format!("project `{p}`"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use vulcan_core::HubProjectsConfig;

    fn config(names: &[&str], from: Option<&str>, table: Option<&str>) -> HubConfig {
        HubConfig {
            projects: HubProjectsConfig {
                names: names.iter().map(|name| (*name).to_string()).collect(),
                from: from.map(str::to_string),
                table: table.map(str::to_string),
            },
            ..HubConfig::default()
        }
    }

    #[test]
    fn meta_fields_tell_absent_from_null() {
        let fields: ThreadMetaFields =
            serde_json::from_value(serde_json::json!({"project": null, "type": "incident"}))
                .unwrap();
        assert_eq!(fields.project, Some(None));
        assert_eq!(fields.thread_type, Some(Some("incident".to_string())));
        assert_eq!(fields.title, None);
        assert_eq!(fields.keys(), ["project", "type"]);
        assert_eq!(
            serde_json::to_value(&fields).unwrap(),
            serde_json::json!({"project": null, "type": "incident"})
        );
        assert!(ThreadMetaFields::default().is_empty());
        assert_eq!(meta_right("title"), MetaRight::Starter);
        assert_eq!(meta_right("pinned"), MetaRight::Triage);
        assert_eq!(principal_key("session:a/01K"), "grant:01K");
        assert_eq!(
            clean_thread_type(" Incident "),
            Some("incident".to_string())
        );
        assert_eq!(clean_thread_type("main"), None);
    }

    #[test]
    fn names_longer_than_a_record_holds_are_left_out_not_cut() {
        let long = "a-project-name-of-25-char";
        assert_eq!(long.chars().count(), 25);
        let names = project_names(&config(&["infra", long], None, None), None);
        assert_eq!(names.names, ["infra"]);
        assert!(
            names.diagnostics[0].contains(long),
            "{:?}",
            names.diagnostics
        );
        // So the writer stores no name the fold would cut: the cut form
        // matches nothing either.
        assert_eq!(names.resolve(long), None);
        assert_eq!(names.resolve(&long[..24]), None);
        assert_eq!(clean_project("infra"), Some("infra".to_string()));
    }

    #[test]
    fn unconfigured_projects_are_sanitized_free_text() {
        let names = project_names(&HubConfig::default(), None);
        assert!(!names.configured);
        assert_eq!(
            names.resolve("  a\nproject name that is far too long "),
            Some("a project name that is f".to_string())
        );
        assert_eq!(names.resolve(" \u{202E} "), None);
        assert!(!names.contains("anything"));
    }

    #[test]
    fn names_match_case_insensitively_and_keep_their_spelling() {
        let names = project_names(
            &config(&["Shop-App", "infra", "shop-app"], None, None),
            None,
        );
        assert!(names.configured);
        assert_eq!(names.names, ["Shop-App", "infra"]);
        assert_eq!(names.resolve("  shop-APP "), Some("Shop-App".to_string()));
        assert_eq!(names.resolve("unknown"), None);
        assert_eq!(names.listing(), "Shop-App, infra");
        let many = (0..25).map(|i| format!("p{i}")).collect::<Vec<_>>();
        let many = project_names(
            &config(
                &many.iter().map(String::as_str).collect::<Vec<_>>(),
                None,
                None,
            ),
            None,
        );
        assert!(many.listing().ends_with("p19, …"));
    }

    #[test]
    fn names_come_from_a_toml_or_yaml_file_in_the_vault() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(dir.path().join("wiki")).unwrap();
        std::fs::write(
            dir.path().join("wiki/projects.toml"),
            "[project.vulcan]\nstate = \"active\"\n[project.geth]\n[other.x]\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("projects.yaml"),
            "alpha: 1\nbeta:\n  x: 2\n",
        )
        .unwrap();

        let names = project_names(
            &config(&["infra"], Some("wiki/projects.toml"), Some("project")),
            Some(&paths),
        );
        assert_eq!(names.names, ["infra", "geth", "vulcan"]);
        assert!(names.diagnostics.is_empty());

        let names = project_names(&config(&[], Some("projects.yaml"), None), Some(&paths));
        assert_eq!(names.names, ["alpha", "beta"]);

        let names = project_names(
            &config(&["infra"], Some("wiki/projects.toml"), Some("missing")),
            Some(&paths),
        );
        assert_eq!(names.names, ["infra"]);
        assert!(names.diagnostics[0].contains("no table `missing`"));

        let names = project_names(&config(&[], Some("../outside.toml"), None), Some(&paths));
        assert!(names.names.is_empty());
        assert!(names.configured);
        assert!(names.diagnostics[0].contains("not a path inside the vault"));

        let names = project_names(&config(&["infra"], Some("gone.toml"), None), None);
        assert_eq!(names.names, ["infra"]);
        assert!(names.diagnostics[0].contains("no vault"));
    }
}
