use crate::graph::{resolve_note_reference, GraphQueryError};
use crate::ordinary_write::{ensure_no_pending_ordinary_write_batch, OrdinaryWriteError};
use crate::parser::{parse_document, RawBlockRef, RawHeading, RawLink};
use crate::paths::{normalize_relative_input_path, secure_read_to_string, RelativePathOptions};
use crate::rewrite_journal::{
    apply_journaled_rewrites, recover_before_mutation, JournaledRewrite, RewriteJournalError,
};
use crate::scan::{discover_relative_paths, scan_vault_unlocked, ScanError, ScanMode};
use crate::write_lock::{acquire_write_lock, WriteLockGuard};
use crate::{load_vault_config, VaultPaths};
use rusqlite::{params, Connection};
use serde::Serialize;
use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::fs;
use std::path::Path;
use yaml_serde::Value as YamlValue;

#[derive(Debug)]
pub enum RefactorError {
    AmbiguousTarget {
        path: String,
        kind: &'static str,
        value: String,
    },
    DuplicateTarget {
        path: String,
        kind: &'static str,
        value: String,
    },
    Graph(GraphQueryError),
    InvalidFrontmatterRoot {
        path: String,
    },
    Io(std::io::Error),
    /// The rewrite journal refused a stale file or rolled back a failed write.
    Journal(RewriteJournalError),
    OrdinaryWrite(OrdinaryWriteError),
    MissingLinkSpan {
        path: String,
        byte_offset: usize,
    },
    MissingTarget {
        path: String,
        kind: &'static str,
        value: String,
    },
    Scan(ScanError),
    Sqlite(rusqlite::Error),
    Yaml(yaml_serde::Error),
}

impl Display for RefactorError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AmbiguousTarget { path, kind, value } => {
                write!(
                    formatter,
                    "multiple {kind} entries named '{value}' in {path}"
                )
            }
            Self::DuplicateTarget { path, kind, value } => {
                write!(formatter, "{path} already contains {kind} '{value}'")
            }
            Self::Graph(error) => write!(formatter, "{error}"),
            Self::InvalidFrontmatterRoot { path } => {
                write!(
                    formatter,
                    "{path} has non-mapping frontmatter; cannot edit properties"
                )
            }
            Self::Io(error) => write!(formatter, "{error}"),
            Self::Journal(error) => write!(formatter, "{error}"),
            Self::OrdinaryWrite(error) => write!(formatter, "{error}"),
            Self::MissingLinkSpan { path, byte_offset } => write!(
                formatter,
                "failed to locate cached link at byte offset {byte_offset} in {path}"
            ),
            Self::MissingTarget { path, kind, value } => {
                write!(formatter, "no {kind} named '{value}' found in {path}")
            }
            Self::Scan(error) => write!(formatter, "{error}"),
            Self::Sqlite(error) => write!(formatter, "{error}"),
            Self::Yaml(error) => write!(formatter, "{error}"),
        }
    }
}

impl Error for RefactorError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Graph(error) => Some(error),
            Self::Io(error) => Some(error),
            Self::Journal(error) => Some(error),
            Self::OrdinaryWrite(error) => Some(error),
            Self::Scan(error) => Some(error),
            Self::Sqlite(error) => Some(error),
            Self::Yaml(error) => Some(error),
            Self::InvalidFrontmatterRoot { .. }
            | Self::AmbiguousTarget { .. }
            | Self::DuplicateTarget { .. }
            | Self::MissingLinkSpan { .. }
            | Self::MissingTarget { .. } => None,
        }
    }
}

impl From<GraphQueryError> for RefactorError {
    fn from(error: GraphQueryError) -> Self {
        Self::Graph(error)
    }
}

impl From<std::io::Error> for RefactorError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<RewriteJournalError> for RefactorError {
    fn from(error: RewriteJournalError) -> Self {
        Self::Journal(error)
    }
}

impl From<OrdinaryWriteError> for RefactorError {
    fn from(error: OrdinaryWriteError) -> Self {
        Self::OrdinaryWrite(error)
    }
}

impl From<ScanError> for RefactorError {
    fn from(error: ScanError) -> Self {
        Self::Scan(error)
    }
}

impl From<rusqlite::Error> for RefactorError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<yaml_serde::Error> for RefactorError {
    fn from(error: yaml_serde::Error) -> Self {
        Self::Yaml(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RefactorReport {
    pub dry_run: bool,
    pub action: String,
    pub files: Vec<RefactorFileReport>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RefactorFileReport {
    pub path: String,
    pub changes: Vec<RefactorChange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RefactorChange {
    pub before: String,
    pub after: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TextEdit {
    start: usize,
    end: usize,
    replacement: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FilePlan {
    path: String,
    original_contents: String,
    updated_contents: String,
    changes: Vec<RefactorChange>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FrontmatterBlock {
    full_start: usize,
    full_end: usize,
    yaml_start: usize,
    yaml_end: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CachedSubpathLink {
    source_path: String,
    raw_text: String,
    byte_offset: usize,
}

/// Takes the vault write lock for a refactor, refuses a pending ordinary write batch, and,
/// when `recover` is set, repairs a move or refactor interrupted by a crash before planning
/// against the vault.
fn begin_refactor(paths: &VaultPaths, recover: bool) -> Result<WriteLockGuard, RefactorError> {
    let lock = acquire_write_lock(paths)?;
    ensure_no_pending_ordinary_write_batch(paths)?;
    if recover {
        recover_before_mutation(paths)?;
    }
    Ok(lock)
}

pub fn rename_property(
    paths: &VaultPaths,
    old_key: &str,
    new_key: &str,
    dry_run: bool,
) -> Result<RefactorReport, RefactorError> {
    let _lock = begin_refactor(paths, !dry_run)?;
    let plans = prepare_rename_property(paths, old_key, new_key)?;
    finalize_refactor(paths, dry_run, "rename_property", plans)
}

/// Plan [`rename_property`] without applying it.
pub fn plan_rename_property(
    paths: &VaultPaths,
    old_key: &str,
    new_key: &str,
) -> Result<RefactorWritePlan, RefactorError> {
    let _lock = begin_refactor(paths, true)?;
    let plans = prepare_rename_property(paths, old_key, new_key)?;
    write_plan(paths, "rename_property", plans)
}

fn prepare_rename_property(
    paths: &VaultPaths,
    old_key: &str,
    new_key: &str,
) -> Result<Vec<FilePlan>, RefactorError> {
    let mut plans = Vec::new();

    for path in markdown_note_paths(paths)? {
        let source = fs::read_to_string(paths.vault_root().join(&path))?;
        let mut edits = Vec::new();
        let mut changes = Vec::new();

        // Try surgical rename (preserves formatting) before falling back to full round-trip.
        let surgical_result = plan_surgical_frontmatter_edit(&source, |yaml| {
            // Abort surgical path if new_key already exists (fall back for proper error handling).
            if old_key != new_key && find_yaml_key_span(yaml, new_key).is_some() {
                return None;
            }
            let new_yaml = surgical_rename_key(yaml, old_key, new_key)?;
            Some((
                new_yaml,
                vec![RefactorChange {
                    before: old_key.to_string(),
                    after: new_key.to_string(),
                }],
            ))
        });

        let result = if surgical_result.is_some() {
            surgical_result
        } else {
            plan_frontmatter_replacement(&source, |frontmatter| {
                rename_frontmatter_property(frontmatter, &path, old_key, new_key)
            })?
        };

        if let Some((edit, edit_changes)) = result {
            edits.push(edit);
            changes.extend(edit_changes);
        }

        if let Some(plan) = build_file_plan(&path, &source, &edits, changes) {
            plans.push(plan);
        }
    }

    Ok(plans)
}

pub fn merge_tags(
    paths: &VaultPaths,
    source_tag: &str,
    destination_tag: &str,
    dry_run: bool,
) -> Result<RefactorReport, RefactorError> {
    let _lock = begin_refactor(paths, !dry_run)?;
    let plans = prepare_merge_tags(paths, source_tag, destination_tag)?;
    finalize_refactor(paths, dry_run, "merge_tags", plans)
}

/// Plan [`merge_tags`] without applying it.
pub fn plan_merge_tags(
    paths: &VaultPaths,
    source_tag: &str,
    destination_tag: &str,
) -> Result<RefactorWritePlan, RefactorError> {
    let _lock = begin_refactor(paths, true)?;
    let plans = prepare_merge_tags(paths, source_tag, destination_tag)?;
    write_plan(paths, "merge_tags", plans)
}

fn prepare_merge_tags(
    paths: &VaultPaths,
    source_tag: &str,
    destination_tag: &str,
) -> Result<Vec<FilePlan>, RefactorError> {
    let source_tag = normalize_tag_name(source_tag);
    let destination_tag = normalize_tag_name(destination_tag);
    let config = load_vault_config(paths).config;
    let mut plans = Vec::new();

    for path in markdown_note_paths(paths)? {
        let source = fs::read_to_string(paths.vault_root().join(&path))?;
        let parsed = parse_document(&source, &config);
        let mut edits = Vec::new();
        let mut changes = Vec::new();

        // Try surgical tag edit (only rewrites the `tags:` block, preserves everything else).
        let surgical_result = plan_surgical_frontmatter_edit(&source, |yaml| {
            surgical_edit_key_value_block(yaml, "tags", |tags_value| {
                merge_frontmatter_tags_value(tags_value, &source_tag, &destination_tag)
            })
        });

        let fm_result = if surgical_result.is_some() {
            surgical_result
        } else {
            plan_frontmatter_replacement(&source, |frontmatter| {
                Ok(merge_frontmatter_tags(
                    frontmatter,
                    &source_tag,
                    &destination_tag,
                ))
            })?
        };

        if let Some((edit, edit_changes)) = fm_result {
            edits.push(edit);
            changes.extend(edit_changes);
        }

        for tag in parsed
            .tags
            .iter()
            .filter(|tag| tag.byte_offset > 0 && normalize_tag_name(&tag.tag_text) == source_tag)
        {
            let before = format!("#{}", tag.tag_text);
            let after = format!("#{destination_tag}");
            edits.push(TextEdit {
                start: tag.byte_offset,
                end: tag.byte_offset + before.len(),
                replacement: after.clone(),
            });
            changes.push(RefactorChange { before, after });
        }

        if let Some(plan) = build_file_plan(&path, &source, &edits, changes) {
            plans.push(plan);
        }
    }

    Ok(plans)
}

pub fn rename_alias(
    paths: &VaultPaths,
    note_identifier: &str,
    old_alias: &str,
    new_alias: &str,
    dry_run: bool,
) -> Result<RefactorReport, RefactorError> {
    let _lock = begin_refactor(paths, !dry_run)?;
    let plans = prepare_rename_alias(paths, note_identifier, old_alias, new_alias)?;
    finalize_refactor(paths, dry_run, "rename_alias", plans)
}

/// Plan [`rename_alias`] without applying it.
pub fn plan_rename_alias(
    paths: &VaultPaths,
    note_identifier: &str,
    old_alias: &str,
    new_alias: &str,
) -> Result<RefactorWritePlan, RefactorError> {
    let _lock = begin_refactor(paths, true)?;
    let plans = prepare_rename_alias(paths, note_identifier, old_alias, new_alias)?;
    write_plan(paths, "rename_alias", plans)
}

fn prepare_rename_alias(
    paths: &VaultPaths,
    note_identifier: &str,
    old_alias: &str,
    new_alias: &str,
) -> Result<Vec<FilePlan>, RefactorError> {
    let note = resolve_note_reference(paths, note_identifier)?;
    let path = note.path;
    let source = fs::read_to_string(paths.vault_root().join(&path))?;
    let mut edits = Vec::new();
    let mut changes = Vec::new();

    // Try surgical alias value edit first; fall back to full round-trip.
    let surgical = plan_surgical_frontmatter_edit(&source, |yaml| {
        surgical_edit_key_value_block(yaml, "aliases", |aliases_value| {
            rename_frontmatter_alias_value(aliases_value, &path, old_alias, new_alias)
                .unwrap_or_default()
        })
    });

    let alias_result = if surgical.is_some() {
        surgical
    } else {
        plan_frontmatter_replacement(&source, |frontmatter| {
            rename_frontmatter_alias(frontmatter, &path, old_alias, new_alias)
        })?
    };

    if let Some((edit, edit_changes)) = alias_result {
        edits.push(edit);
        changes.extend(edit_changes);
    }

    let Some(plan) = build_file_plan(&path, &source, &edits, changes) else {
        return Err(RefactorError::MissingTarget {
            path,
            kind: "alias",
            value: old_alias.to_string(),
        });
    };

    Ok(vec![plan])
}

pub fn set_note_property(
    paths: &VaultPaths,
    note_identifier: &str,
    key: &str,
    value: Option<&str>,
    dry_run: bool,
) -> Result<RefactorReport, RefactorError> {
    let _lock = begin_refactor(paths, !dry_run)?;
    let plans = prepare_set_note_property(paths, note_identifier, key, value)?;
    finalize_refactor(paths, dry_run, "set_note_property", plans)
}

/// Plan [`set_note_property`] without applying it.
pub fn plan_set_note_property(
    paths: &VaultPaths,
    note_identifier: &str,
    key: &str,
    value: Option<&str>,
) -> Result<RefactorWritePlan, RefactorError> {
    let _lock = begin_refactor(paths, true)?;
    let plans = prepare_set_note_property(paths, note_identifier, key, value)?;
    write_plan(paths, "set_note_property", plans)
}

fn prepare_set_note_property(
    paths: &VaultPaths,
    note_identifier: &str,
    key: &str,
    value: Option<&str>,
) -> Result<Vec<FilePlan>, RefactorError> {
    let note = resolve_note_reference(paths, note_identifier)?;
    let path = note.path;
    let source = fs::read_to_string(paths.vault_root().join(&path))?;
    let desired_value = parse_property_value(value)?;

    let Some((edit, changes)) =
        plan_set_note_property_replacement(&source, &path, key, desired_value.as_ref())?
    else {
        return Ok(Vec::new());
    };

    let Some(plan) = build_file_plan(&path, &source, &[edit], changes) else {
        return Ok(Vec::new());
    };

    Ok(vec![plan])
}

/// Set frontmatter property `key` of one note to what `update` derives from
/// the note's current frontmatter (as JSON): `Some(value)` sets it (`null`
/// removes it), `None` leaves the note alone. The read and the write happen
/// under the vault write lock, so a concurrent edit cannot be overwritten
/// with a value computed from stale frontmatter.
pub fn plan_update_note_property(
    paths: &VaultPaths,
    note_identifier: &str,
    key: &str,
    update: &dyn Fn(&serde_json::Value) -> Option<serde_json::Value>,
) -> Result<RefactorWritePlan, RefactorError> {
    plan_update_note_properties(paths, note_identifier, &|frontmatter| {
        update(frontmatter).map(|value| vec![(key.to_string(), value)])
    })
}

/// Derives `(key, value)` changes from a note's frontmatter, or `None`.
pub type PropertiesUpdate<'a> =
    dyn Fn(&serde_json::Value) -> Option<Vec<(String, serde_json::Value)>> + 'a;

/// Like [`plan_update_note_property`] for several keys at once: `update`
/// returns `(key, value)` pairs (`null` removes the key) applied together.
pub fn plan_update_note_properties(
    paths: &VaultPaths,
    note_identifier: &str,
    update: &PropertiesUpdate<'_>,
) -> Result<RefactorWritePlan, RefactorError> {
    let _lock = begin_refactor(paths, true)?;
    let note = resolve_note_reference(paths, note_identifier)?;
    let path = note.path;
    let source = fs::read_to_string(paths.vault_root().join(&path))?;
    let frontmatter = find_frontmatter_block(&source)
        .and_then(|block| {
            yaml_serde::from_str::<serde_json::Value>(&source[block.yaml_start..block.yaml_end])
                .ok()
        })
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
    let plans = match update(&frontmatter) {
        None => Vec::new(),
        Some(changes) => {
            let mut yaml_changes = Vec::with_capacity(changes.len());
            let mut described = Vec::with_capacity(changes.len());
            for (key, value) in &changes {
                let before = frontmatter
                    .get(key)
                    .map_or_else(|| "(unset)".to_string(), ToString::to_string);
                let after = if value.is_null() {
                    "(removed)".to_string()
                } else {
                    value.to_string()
                };
                if before != after {
                    described.push(RefactorChange {
                        before: format!("{key}: {before}"),
                        after: format!("{key}: {after}"),
                    });
                }
            }
            for (key, value) in changes {
                let value = if value.is_null() {
                    None
                } else {
                    Some(yaml_serde::to_value(&value).map_err(|error| {
                        RefactorError::Io(std::io::Error::other(error.to_string()))
                    })?)
                };
                yaml_changes.push((key, value));
            }
            let updated = patch_frontmatter_source(&source, &path, &yaml_changes)?;
            if updated == source {
                Vec::new()
            } else {
                let edit = TextEdit {
                    start: 0,
                    end: source.len(),
                    replacement: updated,
                };
                build_file_plan(&path, &source, &[edit], described)
                    .into_iter()
                    .collect()
            }
        }
    };
    write_plan(paths, "update_note_properties", plans)
}

/// Apply a property set or unset to all notes that match the given query filters.
///
/// - `key`: the frontmatter property key to write
/// - `value`: the new value as a YAML-compatible string; `None` removes the property
/// - `dry_run`: if true, compute and return planned changes without writing files
///
/// Acquires the write lock once and runs one incremental reindex after all edits.
pub fn bulk_set_property(
    paths: &VaultPaths,
    filters: &[String],
    key: &str,
    value: Option<&str>,
    dry_run: bool,
) -> Result<BulkMutationReport, RefactorError> {
    let _lock = begin_refactor(paths, !dry_run)?;

    let matching_paths = query_matching_paths(paths, filters)?;
    let desired_value = parse_property_value(value)?;
    let mut plans = Vec::new();

    for path in &matching_paths {
        let source = fs::read_to_string(paths.vault_root().join(path))?;
        let Some((edit, changes)) =
            plan_set_note_property_replacement(&source, path, key, desired_value.as_ref())?
        else {
            continue;
        };
        if let Some(plan) = build_file_plan(path, &source, &[edit], changes) {
            plans.push(plan);
        }
    }

    let action = if value.is_some() {
        "bulk_update"
    } else {
        "bulk_unset"
    };
    let inner = finalize_refactor(paths, dry_run, action, plans)?;
    Ok(BulkMutationReport {
        dry_run,
        action: inner.action.clone(),
        filters: filters.to_vec(),
        key: key.to_string(),
        value: value.map(str::to_string),
        files: inner.files,
    })
}

pub fn bulk_set_property_on_paths(
    paths: &VaultPaths,
    note_paths: &[String],
    key: &str,
    value: Option<&str>,
    dry_run: bool,
) -> Result<BulkMutationReport, RefactorError> {
    let _lock = begin_refactor(paths, !dry_run)?;
    let planned = plan_property_mutations_on_paths(paths, note_paths, key, value)?;
    let plans = planned
        .into_iter()
        .map(|plan| FilePlan {
            path: plan.path,
            original_contents: plan.before,
            updated_contents: plan.after,
            changes: plan.changes,
        })
        .collect();

    let action = if value.is_some() {
        "bulk_update"
    } else {
        "bulk_unset"
    };
    let inner = finalize_refactor(paths, dry_run, action, plans)?;
    Ok(BulkMutationReport {
        dry_run,
        action: inner.action.clone(),
        filters: Vec::new(),
        key: key.to_string(),
        value: value.map(str::to_string),
        files: inner.files,
    })
}

/// Names the note in an I/O error, so a missing or unreadable path in a
/// stdin batch says which path failed.
fn io_error_for_path(path: &str, error: &std::io::Error) -> RefactorError {
    RefactorError::Io(std::io::Error::new(
        error.kind(),
        format!("{path}: {error}"),
    ))
}

/// Exact source-level property mutations for application-layer orchestration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedPropertyMutation {
    pub path: String,
    pub before: String,
    pub after: String,
    pub changes: Vec<RefactorChange>,
}

/// Plan property changes without writing files or refreshing derived state.
pub fn plan_property_mutations_on_paths(
    paths: &VaultPaths,
    note_paths: &[String],
    key: &str,
    value: Option<&str>,
) -> Result<Vec<PlannedPropertyMutation>, RefactorError> {
    let desired_value = parse_property_value(value)?;
    let mut plans = Vec::new();

    for path in note_paths {
        let normalized = normalize_bulk_note_path(path)?;
        let source = secure_read_to_string(paths.vault_root(), Path::new(&normalized))
            .map_err(|error| io_error_for_path(&normalized, &error))?;
        let Some((edit, changes)) =
            plan_set_note_property_replacement(&source, &normalized, key, desired_value.as_ref())?
        else {
            continue;
        };
        if let Some(plan) = build_file_plan(&normalized, &source, &[edit], changes) {
            plans.push(PlannedPropertyMutation {
                path: plan.path,
                before: source,
                after: plan.updated_contents,
                changes: plan.changes,
            });
        }
    }
    Ok(plans)
}

/// Apply `changes` (a value to set, or `None` to remove) to the persisted
/// frontmatter of exact `source`, editing only those keys. The body, other
/// keys, their order, and their formatting are left as they are. A frontmatter
/// block is created when setting a key on a note without one.
pub fn patch_frontmatter_source(
    source: &str,
    path: &str,
    changes: &[(String, Option<YamlValue>)],
) -> Result<String, RefactorError> {
    let mut current = source.to_string();
    for (key, value) in changes {
        let Some((edit, changes)) =
            plan_set_note_property_replacement(&current, path, key, value.as_ref())?
        else {
            continue;
        };
        if let Some(plan) = build_file_plan(path, &current, &[edit], changes) {
            current = plan.updated_contents;
        }
    }
    Ok(current)
}

/// Fetch the vault-relative paths of all notes matching the given `--where` filters.
fn query_matching_paths(
    paths: &VaultPaths,
    filters: &[String],
) -> Result<Vec<String>, RefactorError> {
    use crate::properties::{query_notes, NoteQuery, PropertyError};

    let report = query_notes(
        paths,
        &NoteQuery {
            filters: filters.to_vec(),
            sort_by: None,
            sort_descending: false,
        },
    )
    .map_err(|e| match e {
        PropertyError::CacheMissing => RefactorError::Io(std::io::Error::other(
            "cache is missing; run `vulcan scan` first",
        )),
        other => RefactorError::Io(std::io::Error::other(other.to_string())),
    })?;
    Ok(report.notes.into_iter().map(|n| n.document_path).collect())
}

/// Result of a query-driven bulk property mutation.
#[derive(Debug, Clone, Serialize)]
pub struct BulkMutationReport {
    pub dry_run: bool,
    pub action: String,
    /// Filters that selected the affected notes.
    pub filters: Vec<String>,
    /// The property key that was set or unset.
    pub key: String,
    /// The new value (`None` means the property was removed).
    pub value: Option<String>,
    /// Per-file change details.
    pub files: Vec<crate::refactor::RefactorFileReport>,
}

pub fn rename_heading(
    paths: &VaultPaths,
    note_identifier: &str,
    old_heading: &str,
    new_heading: &str,
    dry_run: bool,
) -> Result<RefactorReport, RefactorError> {
    let _lock = begin_refactor(paths, !dry_run)?;
    let plans = prepare_rename_heading(paths, note_identifier, old_heading, new_heading)?;
    finalize_refactor(paths, dry_run, "rename_heading", plans)
}

/// A refactor's planned file changes, for callers that publish them in their
/// own ordinary-write batch (or hand them to an editor) instead of writing
/// directly. Planning neither writes files nor touches the cache.
#[derive(Debug, Clone)]
pub struct RefactorWritePlan {
    /// The report a dry run of the refactor prints.
    pub report: RefactorReport,
    /// One change per rewritten file, with its current contents as preimage.
    pub changes: Vec<crate::ordinary_write::OrdinaryWriteChange>,
}

/// Plan [`rename_heading`] without applying it.
pub fn plan_rename_heading(
    paths: &VaultPaths,
    note_identifier: &str,
    old_heading: &str,
    new_heading: &str,
) -> Result<RefactorWritePlan, RefactorError> {
    let _lock = begin_refactor(paths, true)?;
    let plans = prepare_rename_heading(paths, note_identifier, old_heading, new_heading)?;
    write_plan(paths, "rename_heading", plans)
}

/// Plan [`rename_block_ref`] without applying it.
pub fn plan_rename_block_ref(
    paths: &VaultPaths,
    note_identifier: &str,
    old_block_ref: &str,
    new_block_ref: &str,
) -> Result<RefactorWritePlan, RefactorError> {
    let _lock = begin_refactor(paths, true)?;
    let plans = prepare_rename_block_ref(paths, note_identifier, old_block_ref, new_block_ref)?;
    write_plan(paths, "rename_block_ref", plans)
}

fn write_plan(
    paths: &VaultPaths,
    action: &str,
    plans: Vec<FilePlan>,
) -> Result<RefactorWritePlan, RefactorError> {
    let changes = plans
        .iter()
        .map(|plan| crate::ordinary_write::OrdinaryWriteChange {
            path: plan.path.clone(),
            before: Some(plan.original_contents.clone()),
            after: Some(plan.updated_contents.clone()),
        })
        .collect();
    let report = finalize_refactor(paths, true, action, plans)?;
    Ok(RefactorWritePlan { report, changes })
}

fn prepare_rename_heading(
    paths: &VaultPaths,
    note_identifier: &str,
    old_heading: &str,
    new_heading: &str,
) -> Result<Vec<FilePlan>, RefactorError> {
    let config = load_vault_config(paths).config;
    let note = resolve_note_reference(paths, note_identifier)?;
    let note_source = fs::read_to_string(paths.vault_root().join(&note.path))?;
    let parsed = parse_document(&note_source, &config);
    let heading = find_unique_heading(&parsed.headings, &note.path, old_heading)?;
    let mut edits_by_file = BTreeMap::<String, Vec<TextEdit>>::new();
    let mut changes_by_file = BTreeMap::<String, Vec<RefactorChange>>::new();

    let (heading_edit, heading_change) = plan_heading_edit(&note_source, heading, new_heading);
    edits_by_file
        .entry(note.path.clone())
        .or_default()
        .push(heading_edit);
    changes_by_file
        .entry(note.path.clone())
        .or_default()
        .push(heading_change);

    let connection = open_existing_cache(paths)?;
    let inbound_links = load_subpath_links(&connection, &note.id, "heading", old_heading)?;
    plan_subpath_link_rewrites(
        paths,
        &config,
        inbound_links,
        Some(new_heading),
        None,
        &mut edits_by_file,
        &mut changes_by_file,
    )?;

    build_plans_from_edits(paths, edits_by_file, changes_by_file)
}

pub fn rename_block_ref(
    paths: &VaultPaths,
    note_identifier: &str,
    old_block_ref: &str,
    new_block_ref: &str,
    dry_run: bool,
) -> Result<RefactorReport, RefactorError> {
    let _lock = begin_refactor(paths, !dry_run)?;
    let plans = prepare_rename_block_ref(paths, note_identifier, old_block_ref, new_block_ref)?;
    finalize_refactor(paths, dry_run, "rename_block_ref", plans)
}

fn prepare_rename_block_ref(
    paths: &VaultPaths,
    note_identifier: &str,
    old_block_ref: &str,
    new_block_ref: &str,
) -> Result<Vec<FilePlan>, RefactorError> {
    let config = load_vault_config(paths).config;
    let note = resolve_note_reference(paths, note_identifier)?;
    let note_source = fs::read_to_string(paths.vault_root().join(&note.path))?;
    let parsed = parse_document(&note_source, &config);
    let block_ref = find_unique_block_ref(&parsed.block_refs, &note.path, old_block_ref)?;
    let mut edits_by_file = BTreeMap::<String, Vec<TextEdit>>::new();
    let mut changes_by_file = BTreeMap::<String, Vec<RefactorChange>>::new();

    let (block_edit, block_change) = plan_block_ref_edit(&note_source, block_ref, new_block_ref);
    edits_by_file
        .entry(note.path.clone())
        .or_default()
        .push(block_edit);
    changes_by_file
        .entry(note.path.clone())
        .or_default()
        .push(block_change);

    let connection = open_existing_cache(paths)?;
    let inbound_links = load_subpath_links(&connection, &note.id, "block", old_block_ref)?;
    plan_subpath_link_rewrites(
        paths,
        &config,
        inbound_links,
        None,
        Some(new_block_ref),
        &mut edits_by_file,
        &mut changes_by_file,
    )?;

    build_plans_from_edits(paths, edits_by_file, changes_by_file)
}

fn finalize_refactor(
    paths: &VaultPaths,
    dry_run: bool,
    action: &str,
    plans: Vec<FilePlan>,
) -> Result<RefactorReport, RefactorError> {
    if !dry_run && !plans.is_empty() {
        // One journaled change: a stale file refuses the whole refactor, a failed write rolls
        // back the files already written, and a crash is rolled back by the next scan.
        let rewrites = plans
            .iter()
            .map(|plan| {
                Ok(JournaledRewrite {
                    path: normalize_bulk_note_path(&plan.path)?,
                    original_contents: plan.original_contents.clone(),
                    updated_contents: plan.updated_contents.clone(),
                })
            })
            .collect::<Result<Vec<_>, RefactorError>>()?;
        apply_journaled_rewrites(paths, &rewrites)?;
        scan_vault_unlocked(paths, ScanMode::Incremental)?;
    }

    Ok(RefactorReport {
        dry_run,
        action: action.to_string(),
        files: plans
            .into_iter()
            .map(|plan| RefactorFileReport {
                path: plan.path,
                changes: plan.changes,
            })
            .collect(),
    })
}

fn normalize_bulk_note_path(path: &str) -> Result<String, RefactorError> {
    normalize_relative_input_path(
        path,
        RelativePathOptions {
            expected_extension: Some("md"),
            append_extension_if_missing: false,
        },
    )
    .map_err(|error| RefactorError::Io(std::io::Error::other(error)))
}

fn markdown_note_paths(paths: &VaultPaths) -> Result<Vec<String>, RefactorError> {
    Ok(discover_relative_paths(paths.vault_root())?
        .into_iter()
        .filter(|path| {
            std::path::Path::new(path)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        })
        .collect())
}

fn plan_frontmatter_replacement<F>(
    source: &str,
    mutate: F,
) -> Result<Option<(TextEdit, Vec<RefactorChange>)>, RefactorError>
where
    F: FnOnce(&mut YamlValue) -> Result<Vec<RefactorChange>, RefactorError>,
{
    let Some(block) = find_frontmatter_block(source) else {
        return Ok(None);
    };
    let raw_yaml = &source[block.yaml_start..block.yaml_end];
    let mut frontmatter = yaml_serde::from_str::<YamlValue>(raw_yaml)?;
    let changes = mutate(&mut frontmatter)?;
    if changes.is_empty() {
        return Ok(None);
    }

    let replacement = format_frontmatter_block(&frontmatter)?;
    if replacement == source[block.full_start..block.full_end] {
        return Ok(None);
    }

    Ok(Some((
        TextEdit {
            start: block.full_start,
            end: block.full_end,
            replacement,
        },
        changes,
    )))
}

/// `source` with frontmatter property `key` set to `value` (removed for
/// `None`), editing only that key where it can, as `vulcan note set-property`
/// does; `None` when nothing changes. `path` names the note in errors.
pub fn set_frontmatter_property_in_source(
    source: &str,
    path: &str,
    key: &str,
    value: Option<&YamlValue>,
) -> Result<Option<String>, RefactorError> {
    Ok(
        plan_set_note_property_replacement(source, path, key, value)?
            .map(|(edit, _)| apply_edits(source, &[edit])),
    )
}

fn plan_set_note_property_replacement(
    source: &str,
    path: &str,
    key: &str,
    value: Option<&YamlValue>,
) -> Result<Option<(TextEdit, Vec<RefactorChange>)>, RefactorError> {
    if let Some(block) = find_frontmatter_block(source) {
        let raw_yaml = &source[block.yaml_start..block.yaml_end];

        // Attempt surgical set/remove first: only touches the target key.
        let surgical = try_surgical_set_in_yaml(block, raw_yaml, source, key, value);
        if surgical.is_some() {
            return Ok(surgical);
        }
        let appended = try_surgical_append_in_yaml(block, raw_yaml, key, value);
        if appended.is_some() {
            return Ok(appended);
        }

        // Fall back to full round-trip (handles complex types, new-key append, etc.).
        let mut frontmatter = yaml_serde::from_str::<YamlValue>(raw_yaml)?;
        let changes = set_frontmatter_property(&mut frontmatter, path, key, value)?;
        if changes.is_empty() {
            return Ok(None);
        }

        let replacement = format_frontmatter_block_or_remove(&frontmatter)?;
        return Ok(Some((
            TextEdit {
                start: block.full_start,
                end: block.full_end,
                replacement,
            },
            changes,
        )));
    }

    let Some(value) = value else {
        return Ok(None);
    };

    let mut mapping = yaml_serde::Mapping::new();
    mapping.insert(YamlValue::String(key.to_string()), value.clone());
    let replacement = format_frontmatter_block(&YamlValue::Mapping(mapping))?;
    Ok(Some((
        TextEdit {
            start: 0,
            end: 0,
            replacement,
        },
        vec![RefactorChange {
            before: format!("{key}: <missing>"),
            after: format!("{key}: {}", summarize_yaml_value(value)),
        }],
    )))
}

/// Append a key the frontmatter does not have yet after its existing YAML,
/// leaving every other byte as it is. `None` (fall back to the full
/// round-trip) when the key is present, the value cannot be formatted on its
/// own, or the result would not read back with exactly that value added.
fn try_surgical_append_in_yaml(
    block: FrontmatterBlock,
    raw_yaml: &str,
    key: &str,
    value: Option<&YamlValue>,
) -> Option<(TextEdit, Vec<RefactorChange>)> {
    let value = value?;
    // The block is rewritten with `\n` line endings; leave CRLF files to the
    // full round-trip rather than mix endings.
    if raw_yaml.contains('\r') {
        return None;
    }
    let existing = yaml_serde::from_str::<YamlValue>(raw_yaml).ok()?;
    let existing = match existing {
        YamlValue::Null => yaml_serde::Mapping::new(),
        YamlValue::Mapping(mapping) => mapping,
        _ => return None,
    };
    let key_value = YamlValue::String(key.to_string());
    if existing.contains_key(&key_value) || find_yaml_key_span(raw_yaml, key).is_some() {
        return None;
    }
    let separator = if raw_yaml.is_empty() || raw_yaml.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let new_yaml = format!("{raw_yaml}{separator}{}", format_yaml_kv_block(key, value)?);
    let mut expected = existing;
    expected.insert(key_value, value.clone());
    if yaml_serde::from_str::<YamlValue>(&new_yaml).ok()? != YamlValue::Mapping(expected) {
        return None;
    }
    Some((
        TextEdit {
            start: block.full_start,
            end: block.full_end,
            replacement: format!("---\n{new_yaml}---\n"),
        },
        vec![RefactorChange {
            before: format!("{key}: <missing>"),
            after: format!("{key}: {}", summarize_yaml_value(value)),
        }],
    ))
}

/// Try a surgical set/remove within a frontmatter block's raw YAML.
///
/// Returns `None` (fall back to full round-trip) if:
/// - the key is not present in the YAML,
/// - the previous value can't be deserialized for change tracking, or
/// - `surgical_set_key` / `format_yaml_kv_block` cannot handle the value type.
fn try_surgical_set_in_yaml(
    block: FrontmatterBlock,
    raw_yaml: &str,
    source: &str,
    key: &str,
    value: Option<&YamlValue>,
) -> Option<(TextEdit, Vec<RefactorChange>)> {
    // We need the previous value for the change record.
    let (key_start, _key_end) = find_yaml_key_span(raw_yaml, key)?;
    let key_block = &raw_yaml[key_start..];
    let prev_mapping: YamlValue = yaml_serde::from_str(key_block).ok()?;
    let prev_value = prev_mapping
        .as_mapping()?
        .get(YamlValue::String(key.to_string()))?
        .clone();

    if let Some(new_value) = value {
        if prev_value == *new_value {
            return None; // No change needed; fall through to full round-trip (will also no-op).
        }
    }

    let new_yaml = surgical_set_key(raw_yaml, key, value)?;
    let new_frontmatter = if new_yaml.trim().is_empty() {
        String::new() // whole block removed
    } else {
        format!("---\n{new_yaml}---\n")
    };

    if new_frontmatter == source[block.full_start..block.full_end] {
        return None;
    }

    let change = match value {
        None => RefactorChange {
            before: format!("{key}: {}", summarize_yaml_value(&prev_value)),
            after: format!("{key}: <removed>"),
        },
        Some(v) => RefactorChange {
            before: format!("{key}: {}", summarize_yaml_value(&prev_value)),
            after: format!("{key}: {}", summarize_yaml_value(v)),
        },
    };

    Some((
        TextEdit {
            start: block.full_start,
            end: block.full_end,
            replacement: new_frontmatter,
        },
        vec![change],
    ))
}

fn rename_frontmatter_property(
    frontmatter: &mut YamlValue,
    path: &str,
    old_key: &str,
    new_key: &str,
) -> Result<Vec<RefactorChange>, RefactorError> {
    if old_key == new_key {
        return Ok(Vec::new());
    }

    let Some(mapping) = frontmatter.as_mapping_mut() else {
        return Ok(Vec::new());
    };
    let old_key_value = YamlValue::String(old_key.to_string());
    let new_key_value = YamlValue::String(new_key.to_string());
    if !mapping.contains_key(&old_key_value) {
        return Ok(Vec::new());
    }
    if mapping.contains_key(&new_key_value) {
        return Err(RefactorError::DuplicateTarget {
            path: path.to_string(),
            kind: "property",
            value: new_key.to_string(),
        });
    }

    let entries = mapping
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect::<Vec<_>>();
    mapping.clear();
    for (key, value) in entries {
        if key.as_str() == Some(old_key) {
            mapping.insert(new_key_value.clone(), value);
        } else {
            mapping.insert(key, value);
        }
    }

    Ok(vec![RefactorChange {
        before: old_key.to_string(),
        after: new_key.to_string(),
    }])
}

/// Merge tags directly within the `tags` *value* (not the whole frontmatter mapping).
/// Used by the surgical path; the full-round-trip path uses `merge_frontmatter_tags`.
fn merge_frontmatter_tags_value(
    tags: &mut YamlValue,
    source_tag: &str,
    destination_tag: &str,
) -> Vec<RefactorChange> {
    let mut changes = Vec::new();
    match tags {
        YamlValue::String(text) => {
            let uses_hash_prefix = split_tag_tokens(text)
                .iter()
                .any(|value| value.starts_with('#'));
            let updated = split_tag_tokens(text)
                .into_iter()
                .map(|value| {
                    let normalized = normalize_tag_name(value);
                    if normalized == source_tag {
                        changes.push(RefactorChange {
                            before: value.to_string(),
                            after: if uses_hash_prefix {
                                format!("#{destination_tag}")
                            } else {
                                destination_tag.to_string()
                            },
                        });
                        if uses_hash_prefix {
                            format!("#{destination_tag}")
                        } else {
                            destination_tag.to_string()
                        }
                    } else {
                        value.to_string()
                    }
                })
                .collect::<Vec<_>>();
            if !changes.is_empty() {
                *text = if text.contains(',') {
                    updated.join(", ")
                } else {
                    updated.join(" ")
                };
            }
        }
        YamlValue::Sequence(values) => {
            for value in values.iter_mut() {
                let Some(text) = value.as_str() else {
                    continue;
                };
                if normalize_tag_name(text) == source_tag {
                    changes.push(RefactorChange {
                        before: text.to_string(),
                        after: destination_tag.to_string(),
                    });
                    *value = YamlValue::String(destination_tag.to_string());
                }
            }
        }
        _ => {}
    }
    changes
}

fn merge_frontmatter_tags(
    frontmatter: &mut YamlValue,
    source_tag: &str,
    destination_tag: &str,
) -> Vec<RefactorChange> {
    let Some(mapping) = frontmatter.as_mapping_mut() else {
        return Vec::new();
    };
    let Some(tags) = mapping.get_mut(YamlValue::String("tags".to_string())) else {
        return Vec::new();
    };

    merge_frontmatter_tags_value(tags, source_tag, destination_tag)
}

/// Rename an alias within the `aliases` *value* (not the whole frontmatter mapping).
/// Used by the surgical path.  Returns `Err` for duplicates so the surgical path can abort.
fn rename_frontmatter_alias_value(
    aliases: &mut YamlValue,
    path: &str,
    old_alias: &str,
    new_alias: &str,
) -> Result<Vec<RefactorChange>, RefactorError> {
    let mut changes = Vec::new();
    match aliases {
        YamlValue::String(text) => {
            if text == new_alias && old_alias != new_alias {
                return Err(RefactorError::DuplicateTarget {
                    path: path.to_string(),
                    kind: "alias",
                    value: new_alias.to_string(),
                });
            }
            if text == old_alias {
                changes.push(RefactorChange {
                    before: text.clone(),
                    after: new_alias.to_string(),
                });
                *text = new_alias.to_string();
            }
        }
        YamlValue::Sequence(values) => {
            if old_alias != new_alias
                && values
                    .iter()
                    .any(|value| value.as_str().is_some_and(|alias| alias == new_alias))
            {
                return Err(RefactorError::DuplicateTarget {
                    path: path.to_string(),
                    kind: "alias",
                    value: new_alias.to_string(),
                });
            }
            for value in values.iter_mut() {
                let Some(alias) = value.as_str() else {
                    continue;
                };
                if alias == old_alias {
                    changes.push(RefactorChange {
                        before: alias.to_string(),
                        after: new_alias.to_string(),
                    });
                    *value = YamlValue::String(new_alias.to_string());
                }
            }
        }
        _ => {}
    }
    Ok(changes)
}

fn rename_frontmatter_alias(
    frontmatter: &mut YamlValue,
    path: &str,
    old_alias: &str,
    new_alias: &str,
) -> Result<Vec<RefactorChange>, RefactorError> {
    let Some(mapping) = frontmatter.as_mapping_mut() else {
        return Ok(Vec::new());
    };
    let Some(aliases) = mapping.get_mut(YamlValue::String("aliases".to_string())) else {
        return Ok(Vec::new());
    };
    rename_frontmatter_alias_value(aliases, path, old_alias, new_alias)
}

fn set_frontmatter_property(
    frontmatter: &mut YamlValue,
    path: &str,
    key: &str,
    value: Option<&YamlValue>,
) -> Result<Vec<RefactorChange>, RefactorError> {
    let Some(mapping) = frontmatter.as_mapping_mut() else {
        return Err(RefactorError::InvalidFrontmatterRoot {
            path: path.to_string(),
        });
    };

    let key_value = YamlValue::String(key.to_string());
    let previous = mapping.get(&key_value).cloned();
    if let Some(value) = value {
        if previous.as_ref() == Some(value) {
            return Ok(Vec::new());
        }
        mapping.insert(key_value, value.clone());
        Ok(vec![RefactorChange {
            before: previous.as_ref().map_or_else(
                || format!("{key}: <missing>"),
                |existing| format!("{key}: {}", summarize_yaml_value(existing)),
            ),
            after: format!("{key}: {}", summarize_yaml_value(value)),
        }])
    } else {
        let Some(previous) = previous else {
            return Ok(Vec::new());
        };
        mapping.remove(YamlValue::String(key.to_string()));
        Ok(vec![RefactorChange {
            before: format!("{key}: {}", summarize_yaml_value(&previous)),
            after: format!("{key}: <removed>"),
        }])
    }
}

fn find_unique_heading<'a>(
    headings: &'a [RawHeading],
    path: &str,
    heading: &str,
) -> Result<&'a RawHeading, RefactorError> {
    let matches = headings
        .iter()
        .filter(|candidate| candidate.text == heading)
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [] => Err(RefactorError::MissingTarget {
            path: path.to_string(),
            kind: "heading",
            value: heading.to_string(),
        }),
        [single] => Ok(*single),
        _ => Err(RefactorError::AmbiguousTarget {
            path: path.to_string(),
            kind: "heading",
            value: heading.to_string(),
        }),
    }
}

fn find_unique_block_ref<'a>(
    block_refs: &'a [RawBlockRef],
    path: &str,
    block_ref: &str,
) -> Result<&'a RawBlockRef, RefactorError> {
    let matches = block_refs
        .iter()
        .filter(|candidate| candidate.block_id_text == block_ref)
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [] => Err(RefactorError::MissingTarget {
            path: path.to_string(),
            kind: "block ref",
            value: block_ref.to_string(),
        }),
        [single] => Ok(*single),
        _ => Err(RefactorError::AmbiguousTarget {
            path: path.to_string(),
            kind: "block ref",
            value: block_ref.to_string(),
        }),
    }
}

fn plan_heading_edit(
    source: &str,
    heading: &RawHeading,
    new_heading: &str,
) -> (TextEdit, RefactorChange) {
    let line_end = line_end(source, heading.byte_offset);
    let line = &source[heading.byte_offset..line_end];
    let prefix_end = line
        .char_indices()
        .find_map(|(index, character)| (!matches!(character, '#' | ' ' | '\t')).then_some(index))
        .unwrap_or(line.len());
    let replacement = format!("{}{new_heading}", &line[..prefix_end]);

    (
        TextEdit {
            start: heading.byte_offset,
            end: line_end,
            replacement: replacement.clone(),
        },
        RefactorChange {
            before: line.to_string(),
            after: replacement,
        },
    )
}

fn plan_block_ref_edit(
    source: &str,
    block_ref: &RawBlockRef,
    new_block_ref: &str,
) -> (TextEdit, RefactorChange) {
    let line_end = line_end(source, block_ref.block_id_byte_offset);
    let line = &source[block_ref.block_id_byte_offset..line_end];
    let replacement = format!("^{new_block_ref}");

    (
        TextEdit {
            start: block_ref.block_id_byte_offset,
            end: line_end,
            replacement: replacement.clone(),
        },
        RefactorChange {
            before: line.to_string(),
            after: replacement,
        },
    )
}

fn open_existing_cache(paths: &VaultPaths) -> Result<Connection, RefactorError> {
    if !paths.cache_db().exists() {
        return Err(RefactorError::Graph(GraphQueryError::CacheMissing));
    }

    Ok(crate::open_cache_connection(paths)?)
}

fn load_subpath_links(
    connection: &Connection,
    document_id: &str,
    subpath_kind: &str,
    value: &str,
) -> Result<Vec<CachedSubpathLink>, RefactorError> {
    let sql = match subpath_kind {
        "heading" => {
            "
            SELECT source.path, links.raw_text, links.byte_offset, links.target_heading
            FROM links
            JOIN documents AS source ON source.id = links.source_document_id
            WHERE links.resolved_target_id = ?1
              AND (links.target_heading = ?2 OR instr(links.target_heading, '%') > 0)
            ORDER BY source.path, links.byte_offset
            "
        }
        "block" => {
            "
            SELECT source.path, links.raw_text, links.byte_offset, links.target_block
            FROM links
            JOIN documents AS source ON source.id = links.source_document_id
            WHERE links.resolved_target_id = ?1 AND links.target_block = ?2
            ORDER BY source.path, links.byte_offset
            "
        }
        _ => unreachable!(),
    };
    let mut statement = connection.prepare(sql)?;
    let rows = statement.query_map(params![document_id, value], |row| {
        Ok(CachedSubpathLink {
            source_path: row.get(0)?,
            raw_text: row.get(1)?,
            byte_offset: row.get(2)?,
        })
        .map(|link| (link, row.get::<_, String>(3)))
    })?;

    // Markdown links percent-encode their fragment (`#Part%20one`), so a
    // stored subpath matches when it equals the value raw or decoded.
    let mut links = Vec::new();
    for row in rows {
        let (link, subpath) = row?;
        let subpath = subpath?;
        if subpath == value
            || crate::link_diagnostics::percent_decode(&subpath).as_deref() == Some(value)
        {
            links.push(link);
        }
    }
    Ok(links)
}

fn plan_subpath_link_rewrites(
    paths: &VaultPaths,
    config: &crate::VaultConfig,
    inbound_links: Vec<CachedSubpathLink>,
    new_heading: Option<&str>,
    new_block_ref: Option<&str>,
    edits_by_file: &mut BTreeMap<String, Vec<TextEdit>>,
    changes_by_file: &mut BTreeMap<String, Vec<RefactorChange>>,
) -> Result<(), RefactorError> {
    let mut inbound_by_file = BTreeMap::<String, Vec<CachedSubpathLink>>::new();
    for link in inbound_links {
        inbound_by_file
            .entry(link.source_path.clone())
            .or_default()
            .push(link);
    }

    for (path, links) in inbound_by_file {
        let source = fs::read_to_string(paths.vault_root().join(&path))?;
        let parsed = parse_document(&source, config);

        for link in links {
            let raw_link = parsed
                .links
                .iter()
                .find(|candidate| {
                    candidate.byte_offset == link.byte_offset && candidate.raw_text == link.raw_text
                })
                .ok_or_else(|| RefactorError::MissingLinkSpan {
                    path: path.clone(),
                    byte_offset: link.byte_offset,
                })?;
            let replacement = rewrite_link_subpath(raw_link, new_heading, new_block_ref);
            if replacement == raw_link.raw_text {
                continue;
            }

            edits_by_file
                .entry(path.clone())
                .or_default()
                .push(TextEdit {
                    start: raw_link.byte_offset,
                    end: raw_link.byte_offset + raw_link.raw_text.len(),
                    replacement: replacement.clone(),
                });
            changes_by_file
                .entry(path.clone())
                .or_default()
                .push(RefactorChange {
                    before: raw_link.raw_text.clone(),
                    after: replacement,
                });
        }
    }

    Ok(())
}

fn build_plans_from_edits(
    paths: &VaultPaths,
    edits_by_file: BTreeMap<String, Vec<TextEdit>>,
    mut changes_by_file: BTreeMap<String, Vec<RefactorChange>>,
) -> Result<Vec<FilePlan>, RefactorError> {
    let mut plans = Vec::new();
    for (path, edits) in edits_by_file {
        let source = fs::read_to_string(paths.vault_root().join(&path))?;
        let changes = changes_by_file.remove(&path).unwrap_or_default();
        if let Some(plan) = build_file_plan(&path, &source, &edits, changes) {
            plans.push(plan);
        }
    }
    Ok(plans)
}

fn build_file_plan(
    path: &str,
    source: &str,
    edits: &[TextEdit],
    changes: Vec<RefactorChange>,
) -> Option<FilePlan> {
    if edits.is_empty() || changes.is_empty() {
        return None;
    }
    let updated_contents = apply_edits(source, edits);
    if updated_contents == source {
        return None;
    }

    Some(FilePlan {
        path: path.to_string(),
        original_contents: source.to_string(),
        updated_contents,
        changes,
    })
}

/// The parsed YAML of `source`'s frontmatter block, if it has one that
/// parses.
pub(crate) fn frontmatter_yaml_value(source: &str) -> Option<YamlValue> {
    let block = find_frontmatter_block(source)?;
    yaml_serde::from_str(&source[block.yaml_start..block.yaml_end]).ok()
}

fn find_frontmatter_block(source: &str) -> Option<FrontmatterBlock> {
    let mut lines = source.split_inclusive('\n');
    let first_line = lines.next()?;
    if trim_line(first_line) != "---" {
        return None;
    }

    let yaml_start = first_line.len();
    let mut offset = yaml_start;
    for line in lines {
        if trim_line(line) == "---" {
            return Some(FrontmatterBlock {
                full_start: 0,
                full_end: offset + line.len(),
                yaml_start,
                yaml_end: offset,
            });
        }
        offset += line.len();
    }

    None
}

fn format_frontmatter_block(frontmatter: &YamlValue) -> Result<String, RefactorError> {
    let yaml = crate::frontmatter_yaml::to_string_value(frontmatter)?;
    Ok(format!("---\n{yaml}---\n"))
}

fn format_frontmatter_block_or_remove(frontmatter: &YamlValue) -> Result<String, RefactorError> {
    if frontmatter
        .as_mapping()
        .is_some_and(yaml_serde::Mapping::is_empty)
    {
        Ok(String::new())
    } else {
        format_frontmatter_block(frontmatter)
    }
}

// === Surgical YAML frontmatter editing ===
//
// These functions edit only the targeted key within a frontmatter block, preserving
// all other keys byte-for-byte (ordering, comments, quoting style, list indentation).

/// Returns true if `line` (possibly with a trailing newline) is a top-level YAML mapping entry
/// for `key` — i.e., it begins exactly with `key:` followed by a space, tab, newline, or nothing.
fn is_top_level_key_line(line: &str, key: &str) -> bool {
    let Some(rest) = line.strip_prefix(key) else {
        return false;
    };
    let Some(rest) = rest.strip_prefix(':') else {
        return false;
    };
    rest.is_empty()
        || rest.starts_with(' ')
        || rest.starts_with('\t')
        || rest == "\n"
        || rest == "\r\n"
}

/// Find the byte range `[start, end)` of a top-level key's block in raw YAML frontmatter.
///
/// The span covers the key line plus all continuation lines (indented lines and bare
/// sequence entries `- item` at column 0).  Blank lines and new top-level keys end the span.
/// Returns `None` if the key is not present.
fn find_yaml_key_span(yaml: &str, key: &str) -> Option<(usize, usize)> {
    let mut pos = 0usize;
    let mut span_start: Option<usize> = None;

    for line in yaml.split_inclusive('\n') {
        let line_start = pos;
        pos += line.len();
        let line_body = line.trim_end_matches('\n').trim_end_matches('\r');

        if let Some(start) = span_start {
            if line_body.is_empty() {
                return Some((start, line_start));
            }
            let first_char = line.chars().next().unwrap_or(' ');
            if first_char == ' ' || first_char == '\t' {
                // Indented continuation.
            } else if line_body.starts_with("- ") || line_body == "-" {
                // Bare sequence entry at column 0.
            } else {
                // New top-level key, comment, or end of frontmatter.
                return Some((start, line_start));
            }
        } else if is_top_level_key_line(line_body, key) {
            span_start = Some(line_start);
            let after_colon = line_body[key.len() + 1..].trim();
            if !after_colon.is_empty() {
                // Inline scalar value: span is this single line.
                return Some((line_start, pos));
            }
            // Block value: accumulate continuation lines below.
        }
    }

    span_start.map(|start| (start, pos))
}

/// Rename a top-level key in raw YAML frontmatter, preserving all other formatting byte-for-byte.
/// Returns `None` if the key was not found.
fn surgical_rename_key(yaml: &str, old_key: &str, new_key: &str) -> Option<String> {
    let mut result = String::with_capacity(yaml.len() + new_key.len());
    let mut found = false;

    for line in yaml.split_inclusive('\n') {
        if !found {
            let line_body = line.trim_end_matches('\n').trim_end_matches('\r');
            if is_top_level_key_line(line_body, old_key) {
                // Replace just the key name; keep the colon and everything after.
                let after_key = &line[old_key.len()..];
                result.push_str(new_key);
                result.push_str(after_key);
                found = true;
                continue;
            }
        }
        result.push_str(line);
    }

    found.then_some(result)
}

/// Format a key-value block for insertion into raw frontmatter YAML, laid out
/// as Obsidian writes it. Returns `None` for values only the full round trip
/// can represent.
fn format_yaml_kv_block(key: &str, value: &YamlValue) -> Option<String> {
    crate::frontmatter_yaml::format_top_level_entry(key, value)
}

/// Surgically set or remove a key in raw YAML frontmatter.
/// Preserves all other keys byte-for-byte.  Returns `None` when:
/// - the key is not present (for removal),
/// - the key is not present and the value is being set (caller should append),
/// - or the value type is too complex for surgical formatting.
fn surgical_set_key(yaml: &str, key: &str, value: Option<&YamlValue>) -> Option<String> {
    let (span_start, span_end) = find_yaml_key_span(yaml, key)?;
    let before = &yaml[..span_start];
    let after = &yaml[span_end..];

    match value {
        None => Some(format!("{before}{after}")),
        Some(v) => {
            let new_block = format_yaml_kv_block(key, v)?;
            Some(format!("{before}{new_block}{after}"))
        }
    }
}

/// Apply a surgical edit to a specific property key's value block in raw frontmatter YAML.
///
/// `edit_fn` receives a mutable reference to the deserialized *value* of `key_property` and
/// should return the `RefactorChange` list.  The value is re-formatted surgically and only
/// that block is replaced; all other keys are preserved byte-for-byte.
///
/// Returns `None` (fall back to full round-trip) if:
/// - the key is absent,
/// - YAML parsing fails,
/// - or `format_yaml_kv_block` cannot handle the resulting value type.
fn surgical_edit_key_value_block<F>(
    yaml: &str,
    key_property: &str,
    edit_fn: F,
) -> Option<(String, Vec<RefactorChange>)>
where
    F: FnOnce(&mut YamlValue) -> Vec<RefactorChange>,
{
    let (key_start, key_end) = find_yaml_key_span(yaml, key_property)?;
    let key_block = &yaml[key_start..key_end];

    // Parse just this key's block as a mini YAML mapping.
    let mut mini: YamlValue = yaml_serde::from_str(key_block).ok()?;
    let key_yaml = YamlValue::String(key_property.to_string());
    let value = mini.as_mapping_mut()?.get_mut(&key_yaml)?;

    let changes = edit_fn(value);
    if changes.is_empty() {
        return None;
    }

    let new_block = format_yaml_kv_block(key_property, value)?;
    let new_yaml = format!("{}{}{}", &yaml[..key_start], new_block, &yaml[key_end..]);
    Some((new_yaml, changes))
}

/// Generic surgical frontmatter edit driver.
///
/// Calls `edit_fn` with the raw YAML string extracted from the frontmatter block.
/// `edit_fn` should return `(new_yaml, changes)` or `None` to abort the surgical path.
/// On success returns a `TextEdit` spanning the full frontmatter block and the change list.
fn plan_surgical_frontmatter_edit<F>(
    source: &str,
    edit_fn: F,
) -> Option<(TextEdit, Vec<RefactorChange>)>
where
    F: FnOnce(&str) -> Option<(String, Vec<RefactorChange>)>,
{
    let block = find_frontmatter_block(source)?;
    let raw_yaml = &source[block.yaml_start..block.yaml_end];

    let (new_yaml, changes) = edit_fn(raw_yaml)?;
    if changes.is_empty() {
        return None;
    }

    let new_frontmatter = format!("---\n{new_yaml}---\n");
    if new_frontmatter == source[block.full_start..block.full_end] {
        return None;
    }

    Some((
        TextEdit {
            start: block.full_start,
            end: block.full_end,
            replacement: new_frontmatter,
        },
        changes,
    ))
}

fn parse_property_value(value: Option<&str>) -> Result<Option<YamlValue>, RefactorError> {
    let Some(value) = value.map(str::trim) else {
        return Ok(None);
    };
    if value.is_empty() {
        return Ok(None);
    }
    Ok(Some(yaml_serde::from_str::<YamlValue>(value)?))
}

fn summarize_yaml_value(value: &YamlValue) -> String {
    let rendered = yaml_serde::to_string(value).unwrap_or_else(|_| format!("{value:?}"));
    rendered.trim().replace('\n', " ")
}

fn rewrite_link_subpath(
    link: &RawLink,
    new_heading: Option<&str>,
    new_block_ref: Option<&str>,
) -> String {
    let target_path = link.target_path_candidate.as_deref().unwrap_or("");
    let suffix = if let Some(heading) = new_heading {
        format!("#{heading}")
    } else if let Some(block_ref) = new_block_ref {
        format!("#^{block_ref}")
    } else {
        String::new()
    };
    let target = format!("{target_path}{suffix}");
    // A Markdown destination ends at the first space unless it is wrapped in
    // angle brackets, so the new fragment is percent-encoded or kept inside them.
    let markdown_target = if link.raw_text.contains("](<") {
        format!("<{target}>")
    } else {
        format!(
            "{target_path}{}",
            crate::link_diagnostics::encode_fragment(&suffix)
        )
    };

    if link.raw_text.starts_with("![[") {
        if let Some(display_text) = link.display_text.as_deref() {
            format!("![[{target}|{display_text}]]")
        } else {
            format!("![[{target}]]")
        }
    } else if link.raw_text.starts_with("[[") {
        if let Some(display_text) = link.display_text.as_deref() {
            format!("[[{target}|{display_text}]]")
        } else {
            format!("[[{target}]]")
        }
    } else if link.raw_text.starts_with("![") {
        let label = link
            .display_text
            .clone()
            .unwrap_or_else(|| extract_markdown_label(&link.raw_text));
        format!("![{label}]({markdown_target})")
    } else if link.raw_text.starts_with('[') {
        let label = link
            .display_text
            .clone()
            .unwrap_or_else(|| extract_markdown_label(&link.raw_text));
        format!("[{label}]({markdown_target})")
    } else {
        link.raw_text.clone()
    }
}

fn extract_markdown_label(raw_text: &str) -> String {
    let start = if raw_text.starts_with("![") { 2 } else { 1 };
    raw_text[start..]
        .split("](")
        .next()
        .unwrap_or_default()
        .to_string()
}

fn apply_edits(source: &str, edits: &[TextEdit]) -> String {
    let mut updated = source.to_string();
    let mut sorted = edits.to_vec();
    sorted.sort_by_key(|edit| std::cmp::Reverse(edit.start));
    for edit in sorted {
        updated.replace_range(edit.start..edit.end, &edit.replacement);
    }
    updated
}

fn line_end(source: &str, start: usize) -> usize {
    source[start..]
        .find('\n')
        .map_or(source.len(), |offset| start + offset)
}

fn trim_line(line: &str) -> &str {
    line.trim_end_matches('\n').trim_end_matches('\r')
}

fn split_tag_tokens(text: &str) -> Vec<&str> {
    text.split(|character: char| character == ',' || character.is_whitespace())
        .filter(|value| !value.is_empty())
        .collect()
}

fn normalize_tag_name(tag: &str) -> String {
    tag.trim().trim_start_matches('#').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{doctor_vault, query_notes, resolve_note_reference, scan_vault, NoteQuery};
    use serde::Serialize;
    use std::path::Path;
    use tempfile::TempDir;

    #[test]
    fn patching_in_a_new_key_keeps_the_existing_yaml_bytes() {
        let source = "---\npriority: \"0\"\ntags:\n  - task\n---\n\nBody\n";
        let patched = patch_frontmatter_source(
            source,
            "t.md",
            &[
                (
                    "priority".to_string(),
                    Some(YamlValue::String("1".to_string())),
                ),
                (
                    "done".to_string(),
                    Some(YamlValue::String("2026-11-20".to_string())),
                ),
                (
                    "aliases".to_string(),
                    Some(YamlValue::Sequence(vec![YamlValue::String(
                        "A".to_string(),
                    )])),
                ),
            ],
        )
        .unwrap();
        assert_eq!(
            patched,
            "---\npriority: \"1\"\ntags:\n  - task\ndone: 2026-11-20\naliases:\n  - A\n---\n\nBody\n"
        );
        // CRLF frontmatter is left to the full round-trip, so endings stay uniform.
        let crlf = "---\r\ntags:\r\n  - task\r\n---\r\nBody\r\n";
        let patched = patch_frontmatter_source(
            crlf,
            "t.md",
            &[("done".to_string(), Some(YamlValue::Bool(true)))],
        )
        .unwrap();
        assert!(patched.contains("done: true"), "{patched:?}");
    }

    #[test]
    #[allow(clippy::too_many_lines)] // Each public refactor path must reject the same pending journal.
    fn direct_refactors_refuse_a_pending_ordinary_write_journal() {
        #[derive(Serialize)]
        struct JournalFixture<'a> {
            version: u32,
            transaction_id: &'a str,
            changes: Vec<crate::ordinary_write::OrdinaryWriteChange>,
            digest: String,
        }

        fn assert_pending<T: std::fmt::Debug>(result: Result<T, RefactorError>) {
            assert!(matches!(
                result.expect_err("refactor must fail closed"),
                RefactorError::OrdinaryWrite(ref error) if error.code == "ordinary_write_pending"
            ));
        }

        let temporary = TempDir::new().expect("temporary vault");
        let paths = VaultPaths::new(temporary.path());
        crate::initialize_vulcan_dir(&paths).expect("initialize vault");
        fs::write(
            temporary.path().join("Source.md"),
            "---\naliases: [Old]\nstatus: old\ntags: [a]\n---\n# Heading\nBody ^block\n",
        )
        .expect("source");
        fs::write(temporary.path().join("Inbox.md"), "old\n").expect("inbox");
        scan_vault(&paths, ScanMode::Full).expect("scan");

        let directory = paths
            .operational_state_dir()
            .expect("operational state")
            .join("ordinary-write");
        fs::create_dir_all(&directory).expect("journal directory");
        let mut journal = JournalFixture {
            version: 1,
            transaction_id: "01ARZ3NDEKTSV4RRFFQ69G5FAV",
            changes: vec![crate::ordinary_write::OrdinaryWriteChange {
                path: "Inbox.md".to_string(),
                before: Some("old\n".to_string()),
                after: Some("new\n".to_string()),
            }],
            digest: String::new(),
        };
        journal.digest = blake3::hash(&serde_json::to_vec(&journal).expect("journal bytes"))
            .to_hex()
            .to_string();
        let journal_path = directory.join("journal.json");
        fs::write(
            &journal_path,
            serde_json::to_vec(&journal).expect("sealed journal"),
        )
        .expect("pending journal");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&journal_path, fs::Permissions::from_mode(0o600))
                .expect("owner-only journal");
        }

        assert_pending(rename_property(&paths, "status", "state", true));
        assert_pending(rename_property(&paths, "status", "state", false));
        assert_pending(merge_tags(&paths, "a", "b", true));
        assert_pending(rename_alias(&paths, "Source.md", "Old", "New", true));
        assert_pending(set_note_property(
            &paths,
            "Source.md",
            "status",
            Some("new"),
            true,
        ));
        assert_pending(bulk_set_property(&paths, &[], "status", Some("new"), true));
        assert_pending(bulk_set_property_on_paths(
            &paths,
            &["Source.md".to_string()],
            "status",
            Some("new"),
            true,
        ));
        assert_pending(rename_heading(
            &paths,
            "Source.md",
            "Heading",
            "Renamed",
            true,
        ));
        assert_pending(rename_block_ref(
            &paths,
            "Source.md",
            "block",
            "renamed",
            true,
        ));
        assert!(fs::read_to_string(temporary.path().join("Source.md"))
            .expect("untouched source")
            .contains("status: old"));

        crate::ordinary_write::recover_ordinary_write_batch(&paths)
            .expect("recover pending batch")
            .expect("pending batch");
        let report = rename_property(&paths, "status", "state", true)
            .expect("refactor preview after recovery");
        assert_eq!(report.files.len(), 1);
    }

    #[test]
    fn bulk_set_property_rejects_absolute_and_parent_paths() {
        let temp_dir = TempDir::new().expect("temp dir");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
        let paths = VaultPaths::new(&vault_root);
        for unsafe_path in ["/tmp/outside.md", "../outside.md"] {
            let error = bulk_set_property_on_paths(
                &paths,
                &[unsafe_path.to_string()],
                "status",
                Some("open"),
                false,
            )
            .expect_err("unsafe bulk path must be rejected");
            assert!(error.to_string().contains("expected a relative .md path"));
        }
    }

    #[test]
    fn property_mutation_planner_returns_exact_sources_without_writing() {
        let temp_dir = TempDir::new().expect("temp dir");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(&vault_root).expect("vault dir");
        let original = "---\ntitle: Planned\n---\nBody\n";
        fs::write(vault_root.join("Planned.md"), original).expect("note");
        let paths = VaultPaths::new(&vault_root);

        let plans = plan_property_mutations_on_paths(
            &paths,
            &["Planned.md".to_string()],
            "status",
            Some("active"),
        )
        .expect("property mutation should plan");

        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].path, "Planned.md");
        assert_eq!(plans[0].before, original);
        assert!(plans[0].after.contains("status: active"));
        assert_eq!(
            fs::read_to_string(vault_root.join("Planned.md")).expect("unchanged note"),
            original
        );
        assert!(!vault_root.join(".vulcan").exists());
    }

    #[test]
    fn property_mutation_planner_names_a_missing_note() {
        let temp_dir = TempDir::new().expect("temp dir");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(&vault_root).expect("vault dir");
        fs::write(vault_root.join("Present.md"), "Body\n").expect("note");

        let error = plan_property_mutations_on_paths(
            &VaultPaths::new(&vault_root),
            &["Present.md".to_string(), "Inbox/Missing.md".to_string()],
            "status",
            Some("active"),
        )
        .expect_err("a missing note must fail the batch");

        let message = error.to_string();
        assert!(message.starts_with("Inbox/Missing.md: "), "{message}");
        assert!(
            matches!(&error, RefactorError::Io(io) if io.kind() == std::io::ErrorKind::NotFound),
            "{error:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn bulk_set_property_rejects_a_symlinked_note() {
        use std::os::unix::fs::symlink;

        let temp_dir = TempDir::new().expect("temp dir");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
        let outside = temp_dir.path().join("outside.md");
        fs::write(&outside, "# Outside\n").expect("outside note");
        symlink(&outside, vault_root.join("Linked.md")).expect("note symlink");

        bulk_set_property_on_paths(
            &VaultPaths::new(&vault_root),
            &["Linked.md".to_string()],
            "status",
            Some("open"),
            false,
        )
        .expect_err("symlinked bulk note must be rejected");
        assert_eq!(
            fs::read_to_string(outside).expect("outside note"),
            "# Outside\n"
        );
    }

    #[test]
    fn rename_property_updates_frontmatter_and_reindexes() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("refactors", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        let report =
            rename_property(&paths, "status", "phase", false).expect("rename should succeed");

        assert_eq!(report.files.len(), 1);
        let home = fs::read_to_string(vault_root.join("Home.md")).expect("home should read");
        assert!(home.contains("phase: active"));
        assert!(!home.contains("status: active"));
        let notes = query_notes(
            &paths,
            &NoteQuery {
                filters: vec!["phase = active".to_string()],
                sort_by: None,
                sort_descending: false,
            },
        )
        .expect("notes query should succeed");
        assert_eq!(notes.notes.len(), 1);
        assert_eq!(notes.notes[0].document_path, "Home.md");
    }

    fn refactors_vault() -> (TempDir, VaultPaths) {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("refactors", &vault_root);
        fs::write(
            vault_root.join("Projects/Beta.md"),
            "---\nstatus: paused\ntags: project\n---\n\n# Beta\n",
        )
        .expect("beta");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        (temp_dir, paths)
    }

    /// Every Markdown file in the vault, by path.
    fn markdown_snapshot(paths: &VaultPaths) -> BTreeMap<String, String> {
        markdown_note_paths(paths)
            .expect("notes")
            .into_iter()
            .map(|path| {
                let contents = fs::read_to_string(paths.vault_root().join(&path)).expect("read");
                (path, contents)
            })
            .collect()
    }

    type Refactor = fn(&VaultPaths) -> Result<(), RefactorError>;

    /// Each refactor kind, run against [`refactors_vault`]; every one rewrites at least two files.
    fn refactor_kinds() -> Vec<(&'static str, Refactor)> {
        vec![
            ("rename_property", |paths| {
                rename_property(paths, "status", "phase", false).map(drop)
            }),
            ("merge_tags", |paths| {
                merge_tags(paths, "project", "initiative", false).map(drop)
            }),
            ("rename_heading", |paths| {
                rename_heading(paths, "Projects/Alpha.md", "Status", "Progress", false).map(drop)
            }),
            ("rename_block_ref", |paths| {
                rename_block_ref(
                    paths,
                    "Projects/Alpha.md",
                    "alpha-status",
                    "alpha-progress",
                    false,
                )
                .map(drop)
            }),
            ("bulk_set_property", |paths| {
                bulk_set_property(
                    paths,
                    &["status != null".to_string()],
                    "owner",
                    Some("me"),
                    false,
                )
                .map(drop)
            }),
            ("bulk_set_property_on_paths", |paths| {
                bulk_set_property_on_paths(
                    paths,
                    &["Home.md".to_string(), "Projects/Alpha.md".to_string()],
                    "owner",
                    Some("me"),
                    false,
                )
                .map(drop)
            }),
        ]
    }

    #[test]
    fn every_refactor_kind_rolls_back_a_crash_between_files_at_the_next_scan() {
        for (kind, refactor) in refactor_kinds() {
            let (_temp_dir, paths) = refactors_vault();
            let before = markdown_snapshot(&paths);
            crate::rewrite_journal::interrupt_after_steps_for_tests(Some(1));

            let error = refactor(&paths).expect_err("killed after the first file");

            assert!(
                matches!(
                    error,
                    RefactorError::Journal(RewriteJournalError::Interrupted)
                ),
                "{kind}: {error}"
            );
            let changed = markdown_snapshot(&paths)
                .iter()
                .filter(|(path, contents)| before.get(*path) != Some(contents))
                .count();
            assert_eq!(changed, 1, "{kind}: one file rewritten before the crash");

            scan_vault(&paths, ScanMode::Incremental).expect("scan should succeed");

            assert_eq!(markdown_snapshot(&paths), before, "{kind}");
            assert!(
                !crate::rewrite_journal::journal_exists(&paths).expect("journal"),
                "{kind}"
            );
        }
    }

    #[test]
    fn every_refactor_kind_rolls_back_a_crash_at_the_next_refactor() {
        for (kind, refactor) in refactor_kinds() {
            let (_temp_dir, paths) = refactors_vault();
            let before = markdown_snapshot(&paths);
            crate::rewrite_journal::interrupt_after_steps_for_tests(Some(1));
            refactor(&paths).expect_err("killed after the first file");

            // The next refactor repairs the vault before planning, then applies in full.
            rename_alias(&paths, "Home.md", "Start", "Landing", false)
                .expect("next refactor should succeed");

            let after = markdown_snapshot(&paths);
            for (path, contents) in &before {
                if path == "Home.md" {
                    assert_eq!(
                        after[path],
                        contents.replace("  - Start\n", "  - Landing\n"),
                        "{kind}"
                    );
                } else {
                    assert_eq!(&after[path], contents, "{kind}: {path}");
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_refactor_that_fails_part_way_restores_the_files_it_wrote() {
        use std::os::unix::fs::PermissionsExt;
        let (_temp_dir, paths) = refactors_vault();
        let before = markdown_snapshot(&paths);
        // Home.md is rewritten first; Projects/ then refuses the replacement of Beta.md.
        let projects = paths.vault_root().join("Projects");
        fs::set_permissions(&projects, fs::Permissions::from_mode(0o555)).expect("read-only");
        if fs::write(projects.join("probe"), "").is_ok() {
            // Running with privileges that ignore directory permissions.
            return;
        }

        let error = rename_property(&paths, "status", "phase", false).expect_err("unwritable");

        fs::set_permissions(&projects, fs::Permissions::from_mode(0o755)).expect("writable");
        assert!(
            matches!(
                error,
                RefactorError::Journal(RewriteJournalError::RolledBack { .. })
            ),
            "{error}"
        );
        assert_eq!(markdown_snapshot(&paths), before);
        assert!(!crate::rewrite_journal::journal_exists(&paths).expect("journal"));
    }

    #[test]
    fn a_refactor_refuses_a_file_edited_after_planning() {
        let (_temp_dir, paths) = refactors_vault();
        let plans = prepare_merge_tags(&paths, "project", "initiative").expect("plan");
        assert_eq!(plans.len(), 3);
        fs::write(paths.vault_root().join("Projects/Beta.md"), "user edit\n").expect("edit");

        let error = finalize_refactor(&paths, false, "merge_tags", plans).expect_err("stale file");

        assert!(
            matches!(
                error,
                RefactorError::Journal(RewriteJournalError::ConcurrentModification(ref path))
                    if path == "Projects/Beta.md"
            ),
            "{error}"
        );
        assert!(fs::read_to_string(paths.vault_root().join("Home.md"))
            .expect("home")
            .contains("#project"));
    }

    #[test]
    fn merge_tags_updates_frontmatter_and_inline_tags() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("refactors", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        let report =
            merge_tags(&paths, "project", "initiative", false).expect("merge should succeed");

        assert_eq!(report.files.len(), 2);
        let home = fs::read_to_string(vault_root.join("Home.md")).expect("home should read");
        let alpha =
            fs::read_to_string(vault_root.join("Projects/Alpha.md")).expect("alpha should read");
        assert!(home.contains("initiative"));
        assert!(home.contains("#initiative"));
        assert!(alpha.contains("tags: initiative"));
        assert!(!home.contains("#project"));
    }

    #[test]
    fn rename_alias_heading_and_block_ref_update_note_graph() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("refactors", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        rename_alias(&paths, "Home.md", "Start", "Landing", false)
            .expect("alias rename should succeed");
        assert_eq!(
            resolve_note_reference(&paths, "Landing")
                .expect("alias should resolve")
                .path,
            "Home.md"
        );

        rename_heading(&paths, "Projects/Alpha.md", "Status", "Progress", false)
            .expect("heading rename should succeed");
        rename_block_ref(
            &paths,
            "Projects/Alpha.md",
            "alpha-status",
            "alpha-progress",
            false,
        )
        .expect("block ref rename should succeed");

        let home = fs::read_to_string(vault_root.join("Home.md")).expect("home should read");
        let alpha =
            fs::read_to_string(vault_root.join("Projects/Alpha.md")).expect("alpha should read");
        assert!(home.contains("[[Projects/Alpha#Progress]]"));
        assert!(home.contains("[[Projects/Alpha#^alpha-progress]]"));
        assert!(alpha.contains("Self link [[#Progress]]."));
        assert!(alpha.contains("^alpha-progress"));
        assert_eq!(
            doctor_vault(&paths)
                .expect("doctor should succeed")
                .summary
                .unresolved_links,
            0
        );
    }

    #[test]
    fn heading_rename_percent_encodes_spaces_in_markdown_link_fragments() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::write(vault_root.join("Target.md"), "# Status open\n\nBody\n")
            .expect("target should write");
        fs::write(
            vault_root.join("Source.md"),
            "[a](Target.md#Status%20open) [b](<Target.md#Status open>) [[Target#Status open]]\n",
        )
        .expect("source should write");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        rename_heading(
            &paths,
            "Target.md",
            "Status open",
            "Status: done 100%",
            false,
        )
        .expect("heading rename should succeed");

        let source = fs::read_to_string(vault_root.join("Source.md")).expect("source should read");
        assert_eq!(
            source,
            "[a](Target.md#Status:%20done%20100%25) [b](<Target.md#Status: done 100%>) \
             [[Target#Status: done 100%]]\n"
        );
        assert_eq!(
            doctor_vault(&paths)
                .expect("doctor should succeed")
                .summary
                .unresolved_links,
            0
        );
    }

    #[test]
    fn heading_and_block_rename_plans_match_applied_renames_without_writing() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("refactors", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let home = fs::read_to_string(vault_root.join("Home.md")).expect("home should read");

        let plan = plan_rename_heading(&paths, "Projects/Alpha.md", "Status", "Progress")
            .expect("heading plan should succeed");
        assert!(plan.report.dry_run);
        assert_eq!(plan.report.action, "rename_heading");
        let planned_home = plan
            .changes
            .iter()
            .find(|change| change.path == "Home.md")
            .expect("home is rewritten");
        assert_eq!(planned_home.before.as_deref(), Some(home.as_str()));
        assert!(planned_home
            .after
            .as_deref()
            .is_some_and(|after| after.contains("[[Projects/Alpha#Progress]]")));
        assert_eq!(
            fs::read_to_string(vault_root.join("Home.md")).expect("home should read"),
            home
        );
        let paths_in_report = plan
            .report
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>();
        let paths_in_changes = plan
            .changes
            .iter()
            .map(|change| change.path.as_str())
            .collect::<Vec<_>>();
        assert_eq!(paths_in_report, paths_in_changes);

        let plan = plan_rename_block_ref(&paths, "Projects/Alpha.md", "alpha-status", "alpha-x")
            .expect("block plan should succeed");
        assert!(plan.changes.iter().any(|change| change
            .after
            .as_deref()
            .is_some_and(|after| after.contains("[[Projects/Alpha#^alpha-x]]"))));
    }

    #[test]
    fn rename_alias_dry_run_preserves_source_files() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("refactors", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let before = fs::read_to_string(vault_root.join("Home.md")).expect("home should read");

        let report = rename_alias(&paths, "Home.md", "Start", "Landing", true)
            .expect("dry run should succeed");

        assert!(report.dry_run);
        assert_eq!(
            fs::read_to_string(vault_root.join("Home.md")).expect("home should read"),
            before
        );
    }

    #[test]
    fn set_note_property_updates_frontmatter_and_reindexes() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("mixed-properties", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = set_note_property(&paths, "Done", "status", Some("shipped"), false)
            .expect("property update should succeed");

        assert_eq!(report.files.len(), 1);
        let done = fs::read_to_string(vault_root.join("Done.md")).expect("done note should read");
        assert!(done.contains("status: shipped"));
        let notes = query_notes(
            &paths,
            &NoteQuery {
                filters: vec!["status = shipped".to_string()],
                sort_by: None,
                sort_descending: false,
            },
        )
        .expect("notes query should succeed");
        assert_eq!(notes.notes.len(), 1);
        assert_eq!(notes.notes[0].document_path, "Done.md");
    }

    #[test]
    fn set_note_property_creates_frontmatter_when_missing() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        fs::write(
            vault_root.join("Scratch.md"),
            "# Scratch\n\nNo frontmatter yet.\n",
        )
        .expect("scratch note should be written");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = set_note_property(&paths, "Scratch", "owner", Some("alice"), false)
            .expect("property creation should succeed");
        assert_eq!(report.files.len(), 1);
        let scratch =
            fs::read_to_string(vault_root.join("Scratch.md")).expect("scratch should read");
        assert!(scratch.starts_with("---\nowner: alice\n---\n"));
        let notes = query_notes(
            &paths,
            &NoteQuery {
                filters: vec!["owner = alice".to_string()],
                sort_by: None,
                sort_descending: false,
            },
        )
        .expect("notes query should succeed");
        assert_eq!(notes.notes[0].document_path, "Scratch.md");
    }

    #[test]
    fn set_note_property_with_empty_value_removes_property() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("mixed-properties", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        set_note_property(&paths, "Done", "reviewed", Some(""), false)
            .expect("property removal should succeed");

        let done = fs::read_to_string(vault_root.join("Done.md")).expect("done note should read");
        assert!(!done.contains("reviewed: true"));
        let notes = query_notes(
            &paths,
            &NoteQuery {
                filters: vec!["reviewed = true".to_string()],
                sort_by: None,
                sort_descending: false,
            },
        )
        .expect("notes query should succeed");
        assert!(notes.notes.is_empty());
    }

    // === Surgical editing unit tests ===

    #[test]
    fn surgical_rename_preserves_all_other_formatting() {
        let yaml = "# comment\nstatus: active\n# another comment\nestimate: 8\nreviewed: false\nrelated:\n- item1\n- item2\n";
        let result = surgical_rename_key(yaml, "status", "phase").expect("should rename");
        // Key name changed
        assert!(result.contains("phase: active\n"));
        assert!(!result.contains("status: active\n"));
        // All other lines preserved byte-for-byte
        assert!(result.contains("# comment\n"));
        assert!(result.contains("# another comment\n"));
        assert!(result.contains("estimate: 8\n"));
        assert!(result.contains("reviewed: false\n"));
        assert!(result.contains("related:\n"));
        assert!(result.contains("- item1\n"));
        assert!(result.contains("- item2\n"));
    }

    #[test]
    fn surgical_rename_returns_none_when_key_absent() {
        let yaml = "status: active\nestimate: 8\n";
        assert!(surgical_rename_key(yaml, "nonexistent", "new").is_none());
    }

    #[test]
    fn surgical_set_scalar_preserves_other_keys() {
        let yaml = "status: backlog\nestimate: 8\n# note below\nreviewed: false\n";
        let new_value = YamlValue::String("done".to_string());
        let result = surgical_set_key(yaml, "status", Some(&new_value)).expect("should set");
        assert!(result.contains("status: done\n"));
        assert!(!result.contains("status: backlog\n"));
        // Other keys byte-for-byte
        assert!(result.contains("estimate: 8\n"));
        assert!(result.contains("# note below\n"));
        assert!(result.contains("reviewed: false\n"));
    }

    #[test]
    fn surgical_remove_key_leaves_others_intact() {
        let yaml = "status: backlog\nestimate: 8\nreviewed: false\n";
        let result = surgical_set_key(yaml, "estimate", None).expect("should remove");
        assert!(!result.contains("estimate:"));
        assert!(result.contains("status: backlog\n"));
        assert!(result.contains("reviewed: false\n"));
    }

    #[test]
    fn surgical_set_block_list_replaces_only_that_key() {
        let yaml = "status: backlog\nrelated:\n- item1\n- item2\nreviewed: false\n";
        let new_value = YamlValue::Sequence(vec![
            YamlValue::String("new1".to_string()),
            YamlValue::String("new2".to_string()),
        ]);
        let result = surgical_set_key(yaml, "related", Some(&new_value)).expect("should set");
        assert!(result.contains("related:\n"));
        assert!(result.contains("- new1\n"));
        assert!(result.contains("- new2\n"));
        assert!(!result.contains("- item1\n"));
        assert!(result.contains("status: backlog\n"));
        assert!(result.contains("reviewed: false\n"));
    }

    #[test]
    fn rename_property_diff_is_minimal() {
        // After surgical rename, only the key line should change; all other bytes are identical.
        let old_yaml = "# top comment\nstatus: active\nestimate: 8\nrelated:\n  - '[[Done]]'\n";
        let new_yaml = surgical_rename_key(old_yaml, "status", "phase").expect("should rename");
        // Only one line changed
        let changed_lines: Vec<_> = old_yaml
            .lines()
            .zip(new_yaml.lines())
            .filter(|(a, b)| a != b)
            .collect();
        assert_eq!(
            changed_lines.len(),
            1,
            "surgical rename should change exactly one line"
        );
        assert_eq!(changed_lines[0].0, "status: active");
        assert_eq!(changed_lines[0].1, "phase: active");
    }

    #[test]
    fn set_note_property_produces_minimal_diff_for_scalar() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("mixed-properties", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let before =
            fs::read_to_string(vault_root.join("Backlog.md")).expect("backlog should read");
        set_note_property(&paths, "Backlog", "status", Some("done"), false)
            .expect("set should succeed");
        let after = fs::read_to_string(vault_root.join("Backlog.md")).expect("backlog should read");

        // Count changed lines (only the `status:` line should differ)
        let before_lines: Vec<_> = before.lines().collect();
        let after_lines: Vec<_> = after.lines().collect();
        assert_eq!(
            before_lines.len(),
            after_lines.len(),
            "surgical set should not change the number of lines"
        );
        let changed: Vec<_> = before_lines
            .iter()
            .zip(after_lines.iter())
            .filter(|(a, b)| a != b)
            .collect();
        assert_eq!(
            changed.len(),
            1,
            "only the status line should change: {changed:?}"
        );
    }

    #[test]
    fn repeated_set_property_is_stable() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("mixed-properties", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        set_note_property(&paths, "Backlog", "status", Some("done"), false)
            .expect("first set should succeed");
        let first = fs::read_to_string(vault_root.join("Backlog.md")).expect("backlog should read");

        // Second identical set should produce no changes
        let report = set_note_property(&paths, "Backlog", "status", Some("done"), false)
            .expect("second set should succeed");
        let second =
            fs::read_to_string(vault_root.join("Backlog.md")).expect("backlog should read");

        assert_eq!(report.files.len(), 0, "second set should be a no-op");
        assert_eq!(
            first, second,
            "file should be identical after idempotent set"
        );
    }

    #[test]
    fn rename_property_preserves_comments_and_list_formatting() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        let paths = VaultPaths::new(&vault_root);
        fs::create_dir_all(&vault_root).expect("vault dir should create");

        // Write a note with a comment and a list property
        fs::write(
            vault_root.join("Note.md"),
            "---\n# status metadata\nstatus: active\nrelated:\n  - '[[A]]'\n  - '[[B]]'\ncreated: 2026-01-01\n---\n# Body\n",
        )
        .expect("note should write");

        let before = fs::read_to_string(vault_root.join("Note.md")).expect("note should read");
        rename_property(&paths, "status", "phase", false).expect("rename should succeed");
        let after = fs::read_to_string(vault_root.join("Note.md")).expect("note should read");

        assert!(after.contains("phase: active\n"));
        assert!(!after.contains("status: active\n"));
        // Comments and list values are preserved byte-for-byte
        assert!(after.contains("# status metadata\n"));
        assert!(
            after.contains("  - '[[A]]'\n"),
            "list indent should be preserved"
        );
        assert!(
            after.contains("  - '[[B]]'\n"),
            "list indent should be preserved"
        );
        assert!(after.contains("created: 2026-01-01\n"));
        // Only the key line changed
        let before_lines: Vec<_> = before.lines().collect();
        let after_lines: Vec<_> = after.lines().collect();
        let changed: Vec<_> = before_lines
            .iter()
            .zip(after_lines.iter())
            .filter(|(a, b)| a != b)
            .collect();
        assert_eq!(changed.len(), 1, "only the key line should change");
    }

    fn copy_fixture_vault(name: &str, destination: &Path) {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/vaults")
            .join(name);
        copy_dir_recursive(&source, destination);
        fs::create_dir_all(destination.join(".vulcan")).expect(".vulcan dir should be created");
    }

    fn copy_dir_recursive(source: &Path, destination: &Path) {
        fs::create_dir_all(destination).expect("destination should exist");
        for entry in fs::read_dir(source).expect("source dir should read") {
            let entry = entry.expect("entry should read");
            let file_type = entry.file_type().expect("file type should read");
            let target = destination.join(entry.file_name());
            if file_type.is_dir() {
                copy_dir_recursive(&entry.path(), &target);
            } else if file_type.is_file() {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).expect("parent should exist");
                }
                fs::copy(entry.path(), target).expect("file should copy");
            }
        }
    }
}
