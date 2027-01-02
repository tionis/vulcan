use crate::collab::moves::ConnectorMoves;
use crate::integrations::contract::{PlanAction, PlanVerb};
use crate::keyed_state::{KeyedStateStore, TrackedMap, TrackedSet};
use crate::outline_markdown::{
    outline_document_links_to_obsidian, outline_to_obsidian_markdown,
    rewrite_markdown_link_destinations,
};
use crate::publish::outline::shared_bindings::OutlineSharedBindingsReport;
use crate::publish::outline::{OutlineApi, OutlineRemoteDocument};
use crate::AppError;
use pulldown_cmark::{Event, Options as MarkdownOptions, Parser, Tag, TagEnd};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;
use vulcan_core::paths::{secure_read, secure_read_to_string, secure_write};
use vulcan_core::VaultPaths;

const STATE_VERSION: u32 = 1;
const DOCUMENTS: &str = "documents";
const PENDING_ACTIONS: &str = "pending_actions";
const DUPLICATE_LOCAL_PATH: &str =
    "Outline pull state maps multiple objects to the same local path";
pub const DEFAULT_ATTACHMENT_MAX_BYTES: usize = 25 * 1024 * 1024;
pub const DEFAULT_REMOTE_CONTENT_MAX_BYTES: usize = 256 * 1024 * 1024;
pub const DEFAULT_ATTACHMENT_COUNT_MAX: usize = 10_000;
pub const DEFAULT_TOTAL_ATTACHMENT_MAX_BYTES: usize = 1024 * 1024 * 1024;

mod shared_bindings;
pub use shared_bindings::outline_pull_shared_bindings_relative_path;

static OUTLINE_ATTACHMENT_DESTINATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:https?://[^/]+)?/api/attachments\.redirect(?:[/?#].*)?$")
        .expect("Outline attachment destination regex should compile")
});

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutlinePullConflictResolution {
    OverwriteLocal,
    ConflictMarkers,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutlinePullConflictPolicy {
    resolutions: BTreeMap<String, OutlinePullConflictResolution>,
    default: Option<OutlinePullConflictResolution>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlinePullOptions {
    pub apply_remote_moves: bool,
    pub missing_policy: OutlinePullMissingPolicy,
    pub confirmed_delete_count: Option<usize>,
    pub scope: OutlinePullScope,
    pub stale_attachment_policy: OutlinePullStaleAttachmentPolicy,
    pub confirmed_stale_attachment_delete_count: Option<usize>,
    pub connector_identity: Option<String>,
    /// Explicit remote-document-id to local Markdown path mappings.
    pub path_overrides: BTreeMap<String, String>,
    /// A frontmatter block (with its `---` lines) for notes pulled for the
    /// first time. Existing notes always keep their own frontmatter.
    pub new_note_frontmatter: Option<String>,
    /// Generate new notes' paths from the scope's root documents instead of
    /// the collection's top: a root document `R` becomes `<destination>/R.md`
    /// and its children `<destination>/R/...`, without `R`'s remote
    /// ancestors. Integration routes use this.
    pub paths_from_scope_roots: bool,
    /// Keep a committable copy of the mappings in
    /// `.vulcan/bindings/outline-pull/<route>.json`; integration routes with
    /// `shared_bindings = true` set it.
    pub shared_bindings: bool,
    pub max_remote_documents: usize,
    pub max_remote_content_bytes: usize,
    pub max_attachments: usize,
    pub max_attachment_bytes: usize,
    pub max_total_attachment_bytes: usize,
}

impl Default for OutlinePullOptions {
    fn default() -> Self {
        Self {
            apply_remote_moves: false,
            missing_policy: OutlinePullMissingPolicy::default(),
            confirmed_delete_count: None,
            scope: OutlinePullScope::default(),
            stale_attachment_policy: OutlinePullStaleAttachmentPolicy::default(),
            confirmed_stale_attachment_delete_count: None,
            connector_identity: None,
            path_overrides: BTreeMap::new(),
            new_note_frontmatter: None,
            paths_from_scope_roots: false,
            shared_bindings: false,
            max_remote_documents: 10_000,
            max_remote_content_bytes: DEFAULT_REMOTE_CONTENT_MAX_BYTES,
            max_attachments: DEFAULT_ATTACHMENT_COUNT_MAX,
            max_attachment_bytes: DEFAULT_ATTACHMENT_MAX_BYTES,
            max_total_attachment_bytes: DEFAULT_TOTAL_ATTACHMENT_MAX_BYTES,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum OutlinePullStaleAttachmentPolicy {
    #[default]
    Retain,
    Archive {
        directory: String,
    },
    Delete,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutlinePullScope {
    pub root_document_ids: BTreeSet<String>,
    pub excluded_document_ids: BTreeSet<String>,
    pub max_depth: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutlinePullMissingResolution {
    Retain,
    Archive { directory: String },
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlinePullMissingPolicy {
    resolutions: BTreeMap<String, OutlinePullMissingResolution>,
    default: OutlinePullMissingResolution,
}

impl Default for OutlinePullMissingPolicy {
    fn default() -> Self {
        Self::retain()
    }
}

impl OutlinePullMissingPolicy {
    #[must_use]
    pub fn retain() -> Self {
        Self {
            resolutions: BTreeMap::new(),
            default: OutlinePullMissingResolution::Retain,
        }
    }

    #[must_use]
    pub fn archive_all(directory: String) -> Self {
        Self {
            resolutions: BTreeMap::new(),
            default: OutlinePullMissingResolution::Archive { directory },
        }
    }

    #[must_use]
    pub fn delete_all() -> Self {
        Self {
            resolutions: BTreeMap::new(),
            default: OutlinePullMissingResolution::Delete,
        }
    }

    #[must_use]
    pub fn selected(
        resolutions: impl IntoIterator<Item = (String, OutlinePullMissingResolution)>,
    ) -> Self {
        Self {
            resolutions: resolutions.into_iter().collect(),
            default: OutlinePullMissingResolution::Retain,
        }
    }

    fn resolution(&self, remote_id: &str) -> &OutlinePullMissingResolution {
        self.resolutions.get(remote_id).unwrap_or(&self.default)
    }
}

impl OutlinePullConflictPolicy {
    #[must_use]
    pub fn abort() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn overwrite_all() -> Self {
        Self {
            resolutions: BTreeMap::new(),
            default: Some(OutlinePullConflictResolution::OverwriteLocal),
        }
    }

    #[must_use]
    pub fn markers_all() -> Self {
        Self {
            resolutions: BTreeMap::new(),
            default: Some(OutlinePullConflictResolution::ConflictMarkers),
        }
    }

    #[must_use]
    pub fn selected(
        resolutions: impl IntoIterator<Item = (String, OutlinePullConflictResolution)>,
    ) -> Self {
        Self {
            resolutions: resolutions.into_iter().collect(),
            default: None,
        }
    }

    fn resolution(&self, path: &str) -> Option<OutlinePullConflictResolution> {
        self.resolutions.get(path).copied().or(self.default)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutlinePullActionKind {
    Create,
    Update,
    Move,
    Unchanged,
    Conflict,
    WriteConflictMarkers,
    AutoMerge,
    RemoteMissing,
    ArchiveMissing,
    DeleteMissing,
    OutOfScope,
    StaleAttachment,
    ArchiveStaleAttachment,
    DeleteStaleAttachment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutlinePullDiagnosticKind {
    PreservedHtml,
    PreservedUnsupportedDirective,
    UnrewrittenAttachmentDestination,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutlinePullDiagnostic {
    pub remote_document_id: String,
    pub kind: OutlinePullDiagnosticKind,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct OutlinePullAction {
    pub kind: OutlinePullActionKind,
    pub remote_document_id: String,
    pub local_path: String,
    pub reason: String,
    pub local_changed: bool,
    pub remote_changed: bool,
    pub source_local_path: Option<String>,
    pub rewritten_local_paths: Vec<String>,
    pub attachment_paths: Vec<String>,
    pub downloaded_attachment_paths: Vec<String>,
    pub preserves_local_changes: bool,
    pub conflict_markers_available: bool,
    pub diagnostics: Vec<OutlinePullDiagnostic>,
    #[serde(skip)]
    desired_content: Option<String>,
    #[serde(skip)]
    merged_content: Option<String>,
    #[serde(skip)]
    local_content: Option<String>,
    #[serde(skip)]
    attachments: Vec<OutlinePullAttachmentPlan>,
    #[serde(skip)]
    stale_attachment_url: Option<String>,
}

impl PlanAction for OutlinePullAction {
    fn verb(&self) -> PlanVerb {
        match self.kind {
            OutlinePullActionKind::Create => PlanVerb::Create,
            OutlinePullActionKind::Update => PlanVerb::Update,
            OutlinePullActionKind::Move => PlanVerb::Move,
            OutlinePullActionKind::Unchanged => PlanVerb::Unchanged,
            OutlinePullActionKind::Conflict | OutlinePullActionKind::WriteConflictMarkers => {
                PlanVerb::Conflict
            }
            OutlinePullActionKind::AutoMerge => PlanVerb::Merge,
            OutlinePullActionKind::RemoteMissing | OutlinePullActionKind::StaleAttachment => {
                PlanVerb::Retain
            }
            OutlinePullActionKind::ArchiveMissing
            | OutlinePullActionKind::ArchiveStaleAttachment => PlanVerb::Archive,
            OutlinePullActionKind::DeleteMissing | OutlinePullActionKind::DeleteStaleAttachment => {
                PlanVerb::Delete
            }
            OutlinePullActionKind::OutOfScope => PlanVerb::Skip,
        }
    }

    fn local_path(&self) -> Option<&str> {
        Some(&self.local_path)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutlinePullReport {
    pub profile: String,
    pub collection_id: String,
    pub destination: String,
    pub dry_run: bool,
    pub applied: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    pub resumed_operation: bool,
    pub conflicts: usize,
    pub created: usize,
    pub updated: usize,
    pub moved: usize,
    pub unchanged: usize,
    pub conflict_markers_written: usize,
    pub auto_merged: usize,
    pub remote_missing: usize,
    pub archived_missing: usize,
    pub deleted_missing: usize,
    pub out_of_scope: usize,
    pub attachments_planned: usize,
    pub attachments_downloaded: usize,
    pub stale_attachments: usize,
    pub archived_stale_attachments: usize,
    pub deleted_stale_attachments: usize,
    pub diagnostics: Vec<OutlinePullDiagnostic>,
    pub remote_capabilities: OutlinePullRemoteCapabilities,
    pub actions: Vec<OutlinePullAction>,
    /// What the run did with the route's shared bindings, when enabled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shared_bindings: Option<OutlineSharedBindingsReport>,
    /// Editors who have a note the pull moves or deletes open in the web
    /// app, by the note's path: they follow a move, and a delete closes the
    /// note for them and keeps their text as a recovery record.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub live_editors: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutlinePullMetadataCoverage {
    Complete,
    Absent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutlinePullRemoteCapabilities {
    pub contract: String,
    pub markdown_documents: bool,
    pub complete_hierarchy: bool,
    pub revision_metadata: OutlinePullMetadataCoverage,
    pub updated_at_metadata: OutlinePullMetadataCoverage,
    pub snapshot_relisted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutlinePullPhase {
    ListingRemote,
    Planning,
    Applying,
    DownloadingAttachments,
    Scanning,
    Completed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutlinePullProgress {
    pub phase: OutlinePullPhase,
    pub processed: usize,
    pub total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutlinePullConflictFile {
    pub remote_document_id: String,
    pub local_path: String,
    pub marker_blocks: usize,
    pub malformed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutlinePullConflictStatusReport {
    pub profile: String,
    pub collection_id: String,
    pub destination: String,
    pub dry_run: bool,
    pub applied: bool,
    pub found_conflict_files: usize,
    pub malformed_conflict_files: usize,
    pub restored_local_files: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub incomplete_operation_id: Option<String>,
    pub files: Vec<OutlinePullConflictFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OutlinePullState {
    version: u32,
    profile: String,
    collection_id: String,
    destination: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connector_identity: Option<String>,
    /// One durable row per remote document; only mutated rows are rewritten.
    #[serde(default)]
    documents: TrackedMap<OutlinePullMapping>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    incomplete_operation: Option<OutlinePullOperationJournal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_completed_operation_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OutlinePullOperationJournal {
    operation_id: String,
    pending_actions: TrackedSet,
    completed_actions: usize,
}

/// The journal fields stored as one meta value; pending actions are rows.
#[derive(Serialize, Deserialize)]
struct StoredJournalHeader {
    operation_id: String,
    completed_actions: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OutlinePullMapping {
    local_path: String,
    last_remote_content_hash: String,
    #[serde(default)]
    last_remote_source_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_remote_source: Option<String>,
    #[serde(default)]
    last_remote_revision: Option<u64>,
    #[serde(default)]
    last_remote_updated_at: Option<String>,
    last_remote_title: String,
    last_remote_parent_id: Option<String>,
    last_materialized_local_hash: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    base_content: String,
    #[serde(default)]
    attachments: BTreeMap<String, OutlinePullAttachmentMapping>,
}

impl OutlinePullMapping {
    /// Whether the local note holds anything but the text Outline last sent.
    /// `last_materialized_local_hash` cannot tell: up to 0.7.2 it was the
    /// merge itself after a pull merged local edits.
    fn locally_edited(&self, hash: &str) -> bool {
        hash != self.last_remote_content_hash
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OutlinePullAttachmentMapping {
    local_path: String,
    content_hash: String,
    content_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutlinePulledBinding {
    pub local_path: String,
    pub remote_document_id: String,
    pub last_remote_source_hash: String,
    pub last_remote_title: String,
    pub last_remote_parent_id: Option<String>,
    pub attachments: Vec<OutlinePulledAttachmentBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutlinePulledAttachmentBinding {
    pub local_path: String,
    pub remote_url: String,
    pub content_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutlineDocumentBindingReport {
    pub profile: String,
    pub collection_id: String,
    pub remote_document_id: String,
    pub local_path: String,
    pub action: String,
    pub dry_run: bool,
    pub applied: bool,
}

/// Adopts an existing local note as the canonical local representation of an existing Outline
/// document. This records identity and a three-way baseline without changing either side.
#[allow(clippy::too_many_arguments)]
pub fn adopt_outline_document_binding(
    paths: &VaultPaths,
    api: &dyn OutlineApi,
    profile: &str,
    collection_id: &str,
    destination: &str,
    remote_document_id: &str,
    local_path: &str,
    connector_identity: Option<&str>,
    dry_run: bool,
) -> Result<OutlineDocumentBindingReport, AppError> {
    let destination = validate_destination(destination)?;
    validate_managed_path(&destination, local_path)?;
    let local_content = secure_read_to_string(paths.vault_root(), Path::new(local_path))
        .map_err(AppError::operation)?;
    let remote = api.document_info(remote_document_id)?;
    if remote.id != remote_document_id
        || remote.collection_id != collection_id
        || remote.archived_at.is_some()
    {
        return Err(AppError::operation(
            "Outline document binding target is missing, archived, or outside the configured collection",
        ));
    }
    let action = if dry_run { "would_adopt" } else { "adopted" };
    if !dry_run {
        let _write_lock =
            vulcan_core::write_lock::acquire_write_lock(paths).map_err(AppError::operation)?;
        let mut lock = StateLock::acquire(paths, profile)?;
        let mut state = load_state(
            paths,
            profile,
            collection_id,
            &destination,
            connector_identity,
        )?;
        if state.incomplete_operation.is_some() {
            return Err(AppError::operation(
                "cannot change Outline bindings while a pull operation is incomplete",
            ));
        }
        if let Some((existing_remote, _)) = state.documents.iter().find(|(id, mapping)| {
            id.as_str() != remote_document_id
                && portable_path_key(&mapping.local_path) == portable_path_key(local_path)
        }) {
            return Err(AppError::operation(format!(
                "local path `{local_path}` is already bound to Outline document `{existing_remote}`"
            )));
        }
        let hash = content_hash(&local_content);
        state.documents.insert(
            remote_document_id.to_string(),
            OutlinePullMapping {
                local_path: local_path.to_string(),
                last_remote_content_hash: hash.clone(),
                last_remote_source_hash: Some(content_hash(&remote.text)),
                last_remote_source: Some(remote.text.clone()),
                last_remote_revision: remote.revision,
                last_remote_updated_at: remote.updated_at.clone(),
                last_remote_title: remote.title,
                last_remote_parent_id: remote.parent_document_id,
                last_materialized_local_hash: hash,
                base_content: local_content,
                attachments: BTreeMap::new(),
            },
        );
        if state.connector_identity.is_none() {
            state.connector_identity = connector_identity.map(str::to_string);
        }
        lock.save(&mut state)?;
    }
    Ok(OutlineDocumentBindingReport {
        profile: profile.to_string(),
        collection_id: collection_id.to_string(),
        remote_document_id: remote_document_id.to_string(),
        local_path: local_path.to_string(),
        action: action.to_string(),
        dry_run,
        applied: !dry_run,
    })
}

/// What adopting another pull state into a route would bind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutlinePullStateAdoptionReport {
    pub from_profile: String,
    pub profile: String,
    pub collection_id: String,
    /// Remote document ID to the local path it is bound to.
    pub adopted: BTreeMap<String, String>,
    /// Bindings of the source left out because their document lies outside
    /// the route's remote roots and is not one of its document bindings.
    pub outside_scope: usize,
    /// Bindings of the source left out because their (mapped) path lies
    /// outside the route's local root.
    pub outside_destination: usize,
    /// Attachments left out because they lie outside the local root; they
    /// are downloaded again if the documents still reference them.
    pub dropped_attachments: usize,
    pub dry_run: bool,
    pub applied: bool,
}

/// The part of a route an earlier pull's bindings are adopted into: its
/// remote root documents (all of the collection when empty) and its exact
/// document bindings (remote ID to local path).
#[derive(Debug, Clone, Default)]
pub struct OutlinePullAdoptionScope {
    pub root_document_ids: BTreeSet<String>,
    pub document_bindings: BTreeMap<String, String>,
}

/// Take over the bindings another pull profile recorded for documents in
/// the route's remote scope under `destination`, so a route continues from
/// that pull instead of treating its notes as unmanaged collisions. Each binding keeps the
/// source's last pulled revision as its base, so local edits made since
/// show as local changes. `map` gives current paths of notes moved since
/// that pull (remote document ID to path); every ID in it must be bound by
/// the source.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn adopt_outline_pull_state(
    paths: &VaultPaths,
    from_profile: &str,
    profile: &str,
    collection_id: &str,
    destination: &str,
    connector_identity: Option<&str>,
    scope: &OutlinePullAdoptionScope,
    map: &BTreeMap<String, String>,
    dry_run: bool,
) -> Result<OutlinePullStateAdoptionReport, AppError> {
    let destination = validate_destination(destination)?;
    let source = read_state(paths, from_profile)?.ok_or_else(|| {
        AppError::operation(format!(
            "Outline pull profile `{from_profile}` has no pull state"
        ))
    })?;
    let source_destination = source.destination.clone();
    source.validate(from_profile, collection_id, &source_destination, None)?;
    if source.incomplete_operation.is_some() {
        return Err(AppError::operation(format!(
            "pull profile `{from_profile}` has an incomplete operation; rerun it first"
        )));
    }
    if let Some(unknown) = map.keys().find(|id| !source.documents.contains_key(*id)) {
        return Err(AppError::operation(format!(
            "adoption map names remote document `{unknown}`, which `{from_profile}` does not bind"
        )));
    }
    // A document is in the route's scope when it or one of its ancestors
    // (as the source last saw them) is a remote root, or the route binds it.
    let in_scope = |remote_id: &str| {
        if scope.document_bindings.contains_key(remote_id) || scope.root_document_ids.is_empty() {
            return true;
        }
        let mut current = Some(remote_id.to_string());
        let mut seen = BTreeSet::new();
        while let Some(id) = current {
            if scope.root_document_ids.contains(&id) {
                return true;
            }
            if !seen.insert(id.clone()) {
                return false;
            }
            current = source
                .documents
                .get(&id)
                .and_then(|mapping| mapping.last_remote_parent_id.clone());
        }
        false
    };
    let mut adopted = BTreeMap::new();
    let mut mappings = Vec::new();
    let mut outside_scope = 0;
    let mut outside_destination = 0;
    let mut dropped_attachments = 0;
    for (remote_id, mapping) in &source.documents {
        if !in_scope(remote_id) {
            outside_scope += 1;
            continue;
        }
        let local_path = scope
            .document_bindings
            .get(remote_id)
            .or_else(|| map.get(remote_id))
            .cloned()
            .unwrap_or_else(|| mapping.local_path.clone());
        if validate_managed_path(&destination, &local_path).is_err() {
            outside_destination += 1;
            continue;
        }
        let base = mapping_base_content(paths, from_profile, mapping)?.into_owned();
        let mut adopted_mapping = mapping.clone();
        adopted_mapping.local_path.clone_from(&local_path);
        adopted_mapping.base_content = base;
        let before = adopted_mapping.attachments.len();
        adopted_mapping.attachments.retain(|_, attachment| {
            validate_managed_asset_path(&destination, &attachment.local_path).is_ok()
        });
        dropped_attachments += before - adopted_mapping.attachments.len();
        adopted.insert(remote_id.clone(), local_path);
        mappings.push((remote_id.clone(), adopted_mapping));
    }
    if !dry_run && !mappings.is_empty() {
        let _write_lock =
            vulcan_core::write_lock::acquire_write_lock(paths).map_err(AppError::operation)?;
        let mut lock = StateLock::acquire(paths, profile)?;
        let mut state = load_state(
            paths,
            profile,
            collection_id,
            &destination,
            connector_identity,
        )?;
        if state.incomplete_operation.is_some() {
            return Err(AppError::operation(
                "cannot change Outline bindings while a pull operation is incomplete",
            ));
        }
        for (remote_id, mapping) in &mappings {
            if let Some(existing) = state.documents.get(remote_id) {
                if existing.local_path != mapping.local_path {
                    return Err(AppError::operation(format!(
                        "Outline document `{remote_id}` is already bound to `{}`",
                        existing.local_path
                    )));
                }
            }
            if let Some((other, _)) = state.documents.iter().find(|(id, existing)| {
                id.as_str() != remote_id
                    && portable_path_key(&existing.local_path)
                        == portable_path_key(&mapping.local_path)
            }) {
                return Err(AppError::operation(format!(
                    "local path `{}` is already bound to Outline document `{other}`",
                    mapping.local_path
                )));
            }
        }
        for (remote_id, mapping) in mappings {
            if !state.documents.contains_key(&remote_id) {
                state.documents.insert(remote_id, mapping);
            }
        }
        if state.connector_identity.is_none() {
            state.connector_identity = source
                .connector_identity
                .clone()
                .or_else(|| connector_identity.map(str::to_string));
        }
        lock.save(&mut state)?;
    }
    Ok(OutlinePullStateAdoptionReport {
        from_profile: from_profile.to_string(),
        profile: profile.to_string(),
        collection_id: collection_id.to_string(),
        adopted,
        outside_scope,
        outside_destination,
        dropped_attachments,
        dry_run,
        applied: !dry_run,
    })
}

/// Removes durable identity state without deleting the local or remote document.
pub fn remove_outline_document_binding(
    paths: &VaultPaths,
    profile: &str,
    collection_id: &str,
    destination: &str,
    remote_document_id: &str,
    connector_identity: Option<&str>,
    dry_run: bool,
) -> Result<OutlineDocumentBindingReport, AppError> {
    let destination = validate_destination(destination)?;
    let _write_lock = (!dry_run)
        .then(|| vulcan_core::write_lock::acquire_write_lock(paths))
        .transpose()
        .map_err(AppError::operation)?;
    let mut lock = (!dry_run)
        .then(|| StateLock::acquire(paths, profile))
        .transpose()?;
    let mut state = load_state(
        paths,
        profile,
        collection_id,
        &destination,
        connector_identity,
    )?;
    if state.incomplete_operation.is_some() {
        return Err(AppError::operation(
            "cannot change Outline bindings while a pull operation is incomplete",
        ));
    }
    let mapping = state.documents.get(remote_document_id).ok_or_else(|| {
        AppError::operation(format!(
            "Outline document `{remote_document_id}` is not bound by profile `{profile}`"
        ))
    })?;
    let local_path = mapping.local_path.clone();
    if !dry_run {
        state.documents.remove(remote_document_id);
        lock.as_mut()
            .expect("live removal has a state lock")
            .save(&mut state)?;
    }
    Ok(OutlineDocumentBindingReport {
        profile: profile.to_string(),
        collection_id: collection_id.to_string(),
        remote_document_id: remote_document_id.to_string(),
        local_path,
        action: if dry_run { "would_remove" } else { "removed" }.to_string(),
        dry_run,
        applied: !dry_run,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OutlinePullAttachmentPlan {
    remote_url: String,
    local_path: String,
    needs_download: bool,
    local_changed: bool,
    unmanaged_collision: bool,
}

impl OutlinePullState {
    fn empty(
        profile: &str,
        collection_id: &str,
        destination: &str,
        connector_identity: Option<&str>,
    ) -> Self {
        Self {
            version: STATE_VERSION,
            profile: profile.to_string(),
            collection_id: collection_id.to_string(),
            destination: destination.to_string(),
            connector_identity: connector_identity.map(str::to_string),
            documents: TrackedMap::default(),
            incomplete_operation: None,
            last_completed_operation_id: None,
        }
    }

    fn validate(
        &self,
        profile: &str,
        collection_id: &str,
        destination: &str,
        connector_identity: Option<&str>,
    ) -> Result<(), AppError> {
        if self.version != STATE_VERSION
            || self.profile != profile
            || self.collection_id != collection_id
            || self.destination != destination
        {
            return Err(AppError::operation(
                "Outline pull state belongs to a different route, collection, or destination",
            ));
        }
        if let (Some(stored), Some(requested)) =
            (self.connector_identity.as_deref(), connector_identity)
        {
            if stored != requested {
                return Err(AppError::operation(
                    "Outline pull state belongs to a different connector server",
                ));
            }
        }
        if self
            .connector_identity
            .as_deref()
            .is_some_and(str::is_empty)
        {
            return Err(AppError::operation(
                "Outline pull state contains an empty connector identity",
            ));
        }
        if self.documents.iter().any(|(remote_id, mapping)| {
            remote_id.is_empty()
                || mapping.local_path.is_empty()
                || mapping.last_remote_content_hash.is_empty()
                || mapping.last_materialized_local_hash.is_empty()
        }) {
            return Err(AppError::operation(
                "Outline pull state contains an incomplete document mapping",
            ));
        }
        let mut local_paths = BTreeSet::new();
        for mapping in self.documents.values() {
            if mapping.last_remote_source.as_deref().is_some_and(|source| {
                mapping.last_remote_source_hash.as_deref() != Some(content_hash(source).as_str())
            }) {
                return Err(AppError::operation(
                    "Outline pull state remote source does not match its recorded hash",
                ));
            }
            validate_managed_path(destination, &mapping.local_path)?;
            if !local_paths.insert(portable_path_key(&mapping.local_path)) {
                return Err(AppError::operation(
                    "Outline pull state maps multiple documents to the same local path",
                ));
            }
            for (remote_url, attachment) in &mapping.attachments {
                if remote_url.is_empty() || attachment.content_hash.is_empty() {
                    return Err(AppError::operation(
                        "Outline pull state contains an incomplete attachment mapping",
                    ));
                }
                validate_managed_asset_path(destination, &attachment.local_path)?;
                if !local_paths.insert(portable_path_key(&attachment.local_path)) {
                    return Err(AppError::operation(
                        "Outline pull state maps multiple objects to the same local path",
                    ));
                }
            }
        }
        if self.incomplete_operation.as_ref().is_some_and(|operation| {
            operation.operation_id.is_empty()
                || operation.pending_actions.iter().any(String::is_empty)
        }) {
            return Err(AppError::operation(
                "Outline pull state contains an invalid operation journal",
            ));
        }
        Ok(())
    }
}

/// Inspects managed pull notes for unresolved Vulcan diff3 marker blocks without contacting
/// Outline. The durable operation journal is reported independently because marker-writing pulls
/// may have completed successfully while leaving conflicts for a person to resolve.
pub fn outline_pull_conflict_status(
    paths: &VaultPaths,
    profile: &str,
    collection_id: &str,
    destination: &str,
) -> Result<OutlinePullConflictStatusReport, AppError> {
    let destination = validate_destination(destination)?;
    let state = load_state(paths, profile, collection_id, &destination, None)?;
    Ok(conflict_status_report(paths, &state, false, false, 0))
}

/// Aborts unresolved marker files by restoring the LOCAL side of every complete Vulcan diff3
/// block. All files are validated and authorized before any write occurs.
pub fn abort_outline_pull_conflicts(
    paths: &VaultPaths,
    profile: &str,
    collection_id: &str,
    destination: &str,
    dry_run: bool,
    authorize_write: &dyn Fn(&str) -> Result<(), AppError>,
) -> Result<OutlinePullConflictStatusReport, AppError> {
    let destination = validate_destination(destination)?;
    let _write_lock =
        vulcan_core::write_lock::acquire_write_lock(paths).map_err(AppError::operation)?;
    let _state_lock = StateLock::acquire(paths, profile)?;
    let state = load_state(paths, profile, collection_id, &destination, None)?;
    let mut restorations = Vec::new();
    for (remote_document_id, mapping) in &state.documents {
        let Ok(content) = secure_read_to_string(paths.vault_root(), Path::new(&mapping.local_path))
        else {
            continue;
        };
        match parse_local_diff3(&content) {
            Ok(Some((local, marker_blocks))) => {
                authorize_write(&mapping.local_path)?;
                restorations.push((
                    remote_document_id.clone(),
                    mapping.local_path.clone(),
                    local,
                    marker_blocks,
                ));
            }
            Err(()) => {
                return Err(AppError::operation(format!(
                    "managed Outline pull note `{}` contains malformed conflict markers; repair it manually before aborting",
                    mapping.local_path
                )));
            }
            Ok(None) => {}
        }
    }
    if !dry_run {
        for (_, local_path, local, _) in &restorations {
            secure_write(paths.vault_root(), Path::new(local_path), local.as_bytes())
                .map_err(AppError::operation)?;
        }
        if !restorations.is_empty() {
            vulcan_core::scan::scan_vault_unlocked(paths, vulcan_core::ScanMode::Incremental)
                .map_err(AppError::operation)?;
        }
    }
    let files = restorations
        .iter()
        .map(
            |(remote_document_id, local_path, _, marker_blocks)| OutlinePullConflictFile {
                remote_document_id: remote_document_id.clone(),
                local_path: local_path.clone(),
                marker_blocks: *marker_blocks,
                malformed: false,
            },
        )
        .collect::<Vec<_>>();
    Ok(OutlinePullConflictStatusReport {
        profile: profile.to_string(),
        collection_id: collection_id.to_string(),
        destination,
        dry_run,
        applied: !dry_run,
        found_conflict_files: files.len(),
        malformed_conflict_files: 0,
        restored_local_files: if dry_run { 0 } else { files.len() },
        incomplete_operation_id: state
            .incomplete_operation
            .as_ref()
            .map(|operation| operation.operation_id.clone()),
        files,
    })
}

fn conflict_status_report(
    paths: &VaultPaths,
    state: &OutlinePullState,
    dry_run: bool,
    applied: bool,
    restored_local_files: usize,
) -> OutlinePullConflictStatusReport {
    let mut files = Vec::new();
    for (remote_document_id, mapping) in &state.documents {
        let Ok(content) = secure_read_to_string(paths.vault_root(), Path::new(&mapping.local_path))
        else {
            continue;
        };
        match parse_local_diff3(&content) {
            Ok(Some((_, marker_blocks))) => files.push(OutlinePullConflictFile {
                remote_document_id: remote_document_id.clone(),
                local_path: mapping.local_path.clone(),
                marker_blocks,
                malformed: false,
            }),
            Err(()) => files.push(OutlinePullConflictFile {
                remote_document_id: remote_document_id.clone(),
                local_path: mapping.local_path.clone(),
                marker_blocks: 0,
                malformed: true,
            }),
            Ok(None) => {}
        }
    }
    let malformed_conflict_files = files.iter().filter(|file| file.malformed).count();
    OutlinePullConflictStatusReport {
        profile: state.profile.clone(),
        collection_id: state.collection_id.clone(),
        destination: state.destination.clone(),
        dry_run,
        applied,
        found_conflict_files: files.len(),
        malformed_conflict_files,
        restored_local_files,
        incomplete_operation_id: state
            .incomplete_operation
            .as_ref()
            .map(|operation| operation.operation_id.clone()),
        files,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn pull_outline(
    paths: &VaultPaths,
    api: &dyn OutlineApi,
    profile: &str,
    collection_id: &str,
    destination: &str,
    dry_run: bool,
    conflict_policy: &OutlinePullConflictPolicy,
) -> Result<OutlinePullReport, AppError> {
    pull_outline_with_options_and_write_authorizer(
        paths,
        api,
        profile,
        collection_id,
        destination,
        dry_run,
        conflict_policy,
        &OutlinePullOptions::default(),
        &|_| Ok(()),
    )
}

/// Pulls an Outline collection while authorizing every path from the fresh live plan before any
/// note is written.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn pull_outline_with_write_authorizer(
    paths: &VaultPaths,
    api: &dyn OutlineApi,
    profile: &str,
    collection_id: &str,
    destination: &str,
    dry_run: bool,
    conflict_policy: &OutlinePullConflictPolicy,
    authorize_write: &dyn Fn(&str) -> Result<(), AppError>,
) -> Result<OutlinePullReport, AppError> {
    pull_outline_with_options_and_write_authorizer(
        paths,
        api,
        profile,
        collection_id,
        destination,
        dry_run,
        conflict_policy,
        &OutlinePullOptions::default(),
        authorize_write,
    )
}

/// Pulls an Outline collection with explicit reconciliation options and live-plan authorization.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn pull_outline_with_options_and_write_authorizer(
    paths: &VaultPaths,
    api: &dyn OutlineApi,
    profile: &str,
    collection_id: &str,
    destination: &str,
    dry_run: bool,
    conflict_policy: &OutlinePullConflictPolicy,
    options: &OutlinePullOptions,
    authorize_write: &dyn Fn(&str) -> Result<(), AppError>,
) -> Result<OutlinePullReport, AppError> {
    pull_outline_with_options_progress_and_write_authorizer(
        paths,
        api,
        profile,
        collection_id,
        destination,
        dry_run,
        conflict_policy,
        options,
        authorize_write,
        &mut |_| {},
        &|| false,
    )
}

/// Pulls an Outline collection with progress events and cooperative cancellation.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn pull_outline_with_options_progress_and_write_authorizer(
    paths: &VaultPaths,
    api: &dyn OutlineApi,
    profile: &str,
    collection_id: &str,
    destination: &str,
    dry_run: bool,
    conflict_policy: &OutlinePullConflictPolicy,
    options: &OutlinePullOptions,
    authorize_write: &dyn Fn(&str) -> Result<(), AppError>,
    on_progress: &mut dyn FnMut(&OutlinePullProgress),
    is_cancelled: &dyn Fn() -> bool,
) -> Result<OutlinePullReport, AppError> {
    let destination = validate_destination(destination)?;
    emit_pull_progress(
        on_progress,
        OutlinePullPhase::ListingRemote,
        0,
        0,
        None,
        None,
    );
    if dry_run {
        let mut state = load_state(
            paths,
            profile,
            collection_id,
            &destination,
            options.connector_identity.as_deref(),
        )?;
        let shared_bindings = options
            .shared_bindings
            .then(|| shared_bindings::load_shared_pull_bindings(paths, &mut state))
            .transpose()?;
        let remote = api.list_collection_documents(collection_id)?;
        validate_remote_work_limit(&remote, options)?;
        let remote_capabilities = validate_remote_conformance(&remote, collection_id, false)?;
        ensure_pull_not_cancelled(is_cancelled, None)?;
        emit_pull_progress(
            on_progress,
            OutlinePullPhase::Planning,
            0,
            remote.len(),
            None,
            None,
        );
        let actions = plan_pull(paths, &remote, &state, conflict_policy, options, false)?;
        validate_attachment_work_limit(&actions, options)?;
        let operation_id = state
            .incomplete_operation
            .as_ref()
            .map(|operation| operation.operation_id.clone());
        let editors = live_editors(paths, &actions);
        let mut report = report(
            profile,
            collection_id,
            &destination,
            true,
            false,
            operation_id,
            state.incomplete_operation.is_some(),
            remote_capabilities,
            actions,
        );
        report.shared_bindings = shared_bindings;
        report.live_editors = editors;
        emit_pull_progress(
            on_progress,
            OutlinePullPhase::Completed,
            report.actions.len(),
            report.actions.len(),
            None,
            report.operation_id.as_deref(),
        );
        return Ok(report);
    }

    let mut live = prepare_live_moves(
        paths,
        api,
        profile,
        collection_id,
        &destination,
        conflict_policy,
        options,
    )?;
    let _write_lock =
        vulcan_core::write_lock::acquire_write_lock(paths).map_err(AppError::operation)?;
    let mut lock = StateLock::acquire(paths, profile)?;
    let mut state = load_state(
        paths,
        profile,
        collection_id,
        &destination,
        options.connector_identity.as_deref(),
    )?;
    let mut shared_bindings = options
        .shared_bindings
        .then(|| shared_bindings::load_shared_pull_bindings(paths, &mut state))
        .transpose()?;
    let remote = api.list_collection_documents(collection_id)?;
    validate_remote_work_limit(&remote, options)?;
    let mut remote_capabilities = validate_remote_conformance(&remote, collection_id, false)?;
    ensure_pull_not_cancelled(is_cancelled, None)?;
    emit_pull_progress(
        on_progress,
        OutlinePullPhase::Planning,
        0,
        remote.len(),
        None,
        None,
    );
    let mut actions = plan_pull(paths, &remote, &state, conflict_policy, options, true)?;
    validate_attachment_work_limit(&actions, options)?;
    if actions
        .iter()
        .any(|action| action.kind == OutlinePullActionKind::Conflict)
    {
        let operation_id = state
            .incomplete_operation
            .as_ref()
            .map(|operation| operation.operation_id.clone());
        let editors = live_editors(paths, &actions);
        let mut stopped = report(
            profile,
            collection_id,
            &destination,
            false,
            false,
            operation_id,
            state.incomplete_operation.is_some(),
            remote_capabilities,
            actions,
        );
        stopped.shared_bindings = shared_bindings;
        stopped.live_editors = editors;
        return Ok(stopped);
    }
    let verified_remote = api.list_collection_documents(collection_id)?;
    validate_remote_work_limit(&verified_remote, options)?;
    if !same_remote_snapshot(&remote, &verified_remote) {
        return Err(AppError::operation(
            "Outline collection changed between planning and the live pre-apply conformance check; retry the pull",
        ));
    }
    remote_capabilities = validate_remote_conformance(&verified_remote, collection_id, true)?;
    let delete_count = actions
        .iter()
        .filter(|action| action.kind == OutlinePullActionKind::DeleteMissing)
        .count();
    if delete_count > 0 && options.confirmed_delete_count != Some(delete_count) {
        return Err(AppError::operation(format!(
            "Outline pull planned {delete_count} permanent deletion(s); confirm that exact live count"
        )));
    }
    let stale_attachment_delete_count = actions
        .iter()
        .filter(|action| action.kind == OutlinePullActionKind::DeleteStaleAttachment)
        .count();
    if stale_attachment_delete_count > 0
        && options.confirmed_stale_attachment_delete_count != Some(stale_attachment_delete_count)
    {
        return Err(AppError::operation(format!(
            "Outline pull planned {stale_attachment_delete_count} permanent stale attachment deletion(s); confirm that exact live count"
        )));
    }
    for action in &actions {
        if matches!(
            action.kind,
            OutlinePullActionKind::Create
                | OutlinePullActionKind::Update
                | OutlinePullActionKind::Move
                | OutlinePullActionKind::WriteConflictMarkers
                | OutlinePullActionKind::AutoMerge
                | OutlinePullActionKind::ArchiveMissing
                | OutlinePullActionKind::DeleteMissing
                | OutlinePullActionKind::ArchiveStaleAttachment
                | OutlinePullActionKind::DeleteStaleAttachment
        ) {
            if let Some(source_path) = action.source_local_path.as_deref() {
                authorize_write(source_path)?;
            }
            authorize_write(&action.local_path)?;
            for rewritten_path in &action.rewritten_local_paths {
                authorize_write(rewritten_path)?;
            }
            for attachment_path in &action.attachment_paths {
                authorize_write(attachment_path)?;
            }
        }
    }
    let resumed_operation = state.incomplete_operation.is_some();
    let operation_id = state.incomplete_operation.as_ref().map_or_else(
        || ulid::Ulid::new().to_string(),
        |journal| journal.operation_id.clone(),
    );
    let completed_actions = state
        .incomplete_operation
        .as_ref()
        .map_or(0, |journal| journal.completed_actions);
    state.incomplete_operation = Some(OutlinePullOperationJournal {
        operation_id: operation_id.clone(),
        pending_actions: actions
            .iter()
            .filter(|action| pull_action_mutates(action.kind))
            .map(pull_action_journal_key)
            .collect(),
        completed_actions,
    });
    if state.connector_identity.is_none() {
        state
            .connector_identity
            .clone_from(&options.connector_identity);
    }
    lock.save(&mut state)?;
    let mutation_total = actions
        .iter()
        .filter(|action| pull_action_mutates(action.kind))
        .count();
    let attachment_total = actions
        .iter()
        .map(|action| {
            action
                .attachments
                .iter()
                .filter(|attachment| {
                    attachment.needs_download
                        || (attachment.local_changed && !action.preserves_local_changes)
                        || attachment.unmanaged_collision
                })
                .count()
        })
        .sum();
    let mut mutations_processed = 0usize;
    let mut attachments_processed = 0usize;
    let mut attachment_bytes_downloaded = 0usize;
    emit_pull_progress(
        on_progress,
        OutlinePullPhase::Applying,
        0,
        mutation_total,
        None,
        Some(&operation_id),
    );
    let remote_by_id = remote
        .iter()
        .map(|document| (document.id.as_str(), document))
        .collect::<BTreeMap<_, _>>();
    for action in &mut actions {
        if pull_action_mutates(action.kind) {
            ensure_pull_not_cancelled(is_cancelled, Some(&operation_id))?;
            emit_pull_progress(
                on_progress,
                OutlinePullPhase::Applying,
                mutations_processed,
                mutation_total,
                Some(&action.local_path),
                Some(&operation_id),
            );
        }
        if matches!(
            action.kind,
            OutlinePullActionKind::ArchiveStaleAttachment
                | OutlinePullActionKind::DeleteStaleAttachment
        ) {
            if action.kind == OutlinePullActionKind::ArchiveStaleAttachment {
                if let Some(source_path) = action.source_local_path.as_deref() {
                    let bytes = secure_read(paths.vault_root(), Path::new(source_path))
                        .map_err(AppError::operation)?;
                    secure_write(paths.vault_root(), Path::new(&action.local_path), &bytes)
                        .map_err(AppError::operation)?;
                    remove_managed_file(paths, source_path)?;
                }
            } else {
                remove_managed_file(paths, &action.local_path)?;
            }
            let remote_url = action.stale_attachment_url.as_deref().ok_or_else(|| {
                AppError::operation("stale Outline attachment action omitted its remote URL")
            })?;
            if let Some(mapping) = state.documents.get_mut(&action.remote_document_id) {
                mapping.attachments.remove(remote_url);
            }
            complete_journal_action(&mut state, action);
            lock.save(&mut state)?;
            mutations_processed += 1;
            emit_pull_progress(
                on_progress,
                OutlinePullPhase::Applying,
                mutations_processed,
                mutation_total,
                None,
                Some(&operation_id),
            );
            continue;
        }
        if matches!(
            action.kind,
            OutlinePullActionKind::ArchiveMissing | OutlinePullActionKind::DeleteMissing
        ) {
            if action.kind == OutlinePullActionKind::ArchiveMissing {
                if let Some(source_path) = action.source_local_path.as_deref() {
                    let moved = move_note(paths, &mut live, source_path, &action.local_path)?;
                    action.rewritten_local_paths = moved
                        .rewritten_files
                        .into_iter()
                        .map(|file| file.path)
                        .collect();
                }
            } else {
                // Open editors save, are closed, and keep their text as a
                // recovery record (web co-editing design §9.4).
                live.before_delete(paths, &action.local_path)?;
                remove_managed_file(paths, &action.local_path)?;
                for attachment_path in &action.attachment_paths {
                    remove_managed_file(paths, attachment_path)?;
                }
            }
            state.documents.remove(&action.remote_document_id);
            complete_journal_action(&mut state, action);
            lock.save(&mut state)?;
            mutations_processed += 1;
            emit_pull_progress(
                on_progress,
                OutlinePullPhase::Applying,
                mutations_processed,
                mutation_total,
                None,
                Some(&operation_id),
            );
            continue;
        }
        if !matches!(
            action.kind,
            OutlinePullActionKind::Create
                | OutlinePullActionKind::Update
                | OutlinePullActionKind::Move
                | OutlinePullActionKind::WriteConflictMarkers
                | OutlinePullActionKind::AutoMerge
        ) {
            continue;
        }
        let remote = remote_by_id
            .get(action.remote_document_id.as_str())
            .ok_or_else(|| AppError::operation("planned Outline pull document disappeared"))?;
        if action.kind == OutlinePullActionKind::Move {
            let source_path = action
                .source_local_path
                .as_deref()
                .ok_or_else(|| AppError::operation("Outline pull move omitted its source path"))?;
            let moved = move_note(paths, &mut live, source_path, &action.local_path)?;
            action.rewritten_local_paths = moved
                .rewritten_files
                .into_iter()
                .map(|file| file.path)
                .collect();
        }
        let desired = action
            .desired_content
            .as_deref()
            .ok_or_else(|| AppError::operation("Outline pull action omitted desired content"))?;
        let mut attachment_mappings = state
            .documents
            .get(&action.remote_document_id)
            .map_or_else(BTreeMap::new, |mapping| mapping.attachments.clone());
        if action.kind == OutlinePullActionKind::WriteConflictMarkers {
            complete_journal_action(&mut state, action);
            lock.save(&mut state)?;
        } else {
            for attachment in &action.attachments {
                if attachment.needs_download
                    || (attachment.local_changed && !action.preserves_local_changes)
                    || attachment.unmanaged_collision
                {
                    ensure_pull_not_cancelled(is_cancelled, Some(&operation_id))?;
                    emit_pull_progress(
                        on_progress,
                        OutlinePullPhase::DownloadingAttachments,
                        attachments_processed,
                        attachment_total,
                        Some(&attachment.local_path),
                        Some(&operation_id),
                    );
                    let downloaded = api.download_attachment(
                        &attachment.remote_url,
                        options.max_attachment_bytes,
                    )?;
                    attachment_bytes_downloaded = attachment_bytes_downloaded
                        .checked_add(downloaded.bytes.len())
                        .filter(|total| *total <= options.max_total_attachment_bytes)
                        .ok_or_else(|| {
                            AppError::operation(format!(
                                "Outline pull attachment downloads exceed the configured total byte limit of {}",
                                options.max_total_attachment_bytes
                            ))
                        })?;
                    secure_write(
                        paths.vault_root(),
                        Path::new(&attachment.local_path),
                        &downloaded.bytes,
                    )
                    .map_err(AppError::operation)?;
                    attachment_mappings.insert(
                        attachment.remote_url.clone(),
                        OutlinePullAttachmentMapping {
                            local_path: attachment.local_path.clone(),
                            content_hash: bytes_hash(&downloaded.bytes),
                            content_type: downloaded.content_type,
                        },
                    );
                    action
                        .downloaded_attachment_paths
                        .push(attachment.local_path.clone());
                    attachments_processed += 1;
                    emit_pull_progress(
                        on_progress,
                        OutlinePullPhase::DownloadingAttachments,
                        attachments_processed,
                        attachment_total,
                        None,
                        Some(&operation_id),
                    );
                }
            }
        }
        let written = if matches!(
            action.kind,
            OutlinePullActionKind::WriteConflictMarkers | OutlinePullActionKind::AutoMerge
        ) {
            action.merged_content.clone().ok_or_else(|| {
                AppError::operation("Outline merge action omitted its merged content")
            })?
        } else {
            desired.to_string()
        };
        if !action.preserves_local_changes {
            secure_write(
                paths.vault_root(),
                Path::new(&action.local_path),
                written.as_bytes(),
            )
            .map_err(AppError::operation)?;
        }
        if action.kind != OutlinePullActionKind::WriteConflictMarkers {
            let previous_materialized_hash = state
                .documents
                .get(&action.remote_document_id)
                .map(|mapping| mapping.last_materialized_local_hash.clone());
            state.documents.insert(
                action.remote_document_id.clone(),
                OutlinePullMapping {
                    local_path: action.local_path.clone(),
                    last_remote_content_hash: content_hash(desired),
                    last_remote_source_hash: Some(content_hash(&remote.text)),
                    last_remote_source: Some(remote.text.clone()),
                    last_remote_revision: remote.revision,
                    last_remote_updated_at: remote.updated_at.clone(),
                    last_remote_title: remote.title.clone(),
                    last_remote_parent_id: remote.parent_document_id.clone(),
                    last_materialized_local_hash: if action.preserves_local_changes {
                        previous_materialized_hash.ok_or_else(|| {
                            AppError::operation(
                                "Outline pull move cannot preserve changes without a baseline",
                            )
                        })?
                    } else {
                        // A merge still holds local edits: recording what
                        // Outline sent, not the merge, keeps the note
                        // counted as edited.
                        content_hash(desired)
                    },
                    base_content: desired.to_string(),
                    attachments: attachment_mappings,
                },
            );
            complete_journal_action(&mut state, action);
            lock.save(&mut state)?;
        }
        mutations_processed += 1;
        emit_pull_progress(
            on_progress,
            OutlinePullPhase::Applying,
            mutations_processed,
            mutation_total,
            None,
            Some(&operation_id),
        );
    }
    ensure_pull_not_cancelled(is_cancelled, Some(&operation_id))?;
    emit_pull_progress(
        on_progress,
        OutlinePullPhase::Scanning,
        0,
        1,
        None,
        Some(&operation_id),
    );
    vulcan_core::scan::scan_vault_unlocked(paths, vulcan_core::ScanMode::Incremental)
        .map_err(AppError::operation)?;
    state.last_completed_operation_id = Some(operation_id.clone());
    state.incomplete_operation = None;
    lock.save(&mut state)?;
    if let Some(shared) = shared_bindings.as_mut() {
        shared_bindings::write_shared_pull_bindings(paths, &state, shared)?;
    }
    emit_pull_progress(
        on_progress,
        OutlinePullPhase::Scanning,
        1,
        1,
        None,
        Some(&operation_id),
    );
    let mut report = report(
        profile,
        collection_id,
        &destination,
        false,
        true,
        Some(operation_id),
        resumed_operation,
        remote_capabilities,
        actions,
    );
    report.shared_bindings = shared_bindings;
    emit_pull_progress(
        on_progress,
        OutlinePullPhase::Completed,
        report.actions.len(),
        report.actions.len(),
        None,
        report.operation_id.as_deref(),
    );
    Ok(report)
}

#[allow(clippy::too_many_lines)]
fn plan_pull(
    paths: &VaultPaths,
    remote: &[OutlineRemoteDocument],
    state: &OutlinePullState,
    conflict_policy: &OutlinePullConflictPolicy,
    options: &OutlinePullOptions,
    write_lock_held: bool,
) -> Result<Vec<OutlinePullAction>, AppError> {
    let mut remote_ids = BTreeSet::new();
    for document in remote {
        if document.id.is_empty() || !remote_ids.insert(document.id.as_str()) {
            return Err(AppError::operation(
                "Outline returned an empty or duplicate document ID",
            ));
        }
        if document.collection_id != state.collection_id {
            return Err(AppError::operation(
                "Outline returned a document outside the configured collection",
            ));
        }
    }
    let active = remote
        .iter()
        .filter(|document| document.archived_at.is_none())
        .cloned()
        .collect::<Vec<_>>();
    let selected_ids = select_remote_documents(&active, &options.scope)?;
    let selected = active
        .iter()
        .filter(|document| selected_ids.contains(&document.id))
        .cloned()
        .collect::<Vec<_>>();
    for (remote_id, local_path) in &options.path_overrides {
        if !selected_ids.contains(remote_id) {
            return Err(AppError::operation(format!(
                "explicit Outline binding `{remote_id}` -> `{local_path}` is outside the selected remote scope"
            )));
        }
        validate_managed_path(&state.destination, local_path)?;
    }
    let empty_roots = BTreeSet::new();
    let generated_paths = generate_paths(
        &active,
        &selected_ids,
        &state.destination,
        if options.paths_from_scope_roots {
            &options.scope.root_document_ids
        } else {
            &empty_roots
        },
    )?;
    let local_paths = active
        .iter()
        .filter_map(|document| {
            if !selected_ids.contains(&document.id) {
                return state
                    .documents
                    .get(&document.id)
                    .map(|mapping| (document.id.clone(), mapping.local_path.clone()));
            }
            let path = if let Some(path) = options.path_overrides.get(&document.id) {
                path.clone()
            } else if options.apply_remote_moves {
                generated_paths[&document.id].clone()
            } else {
                state.documents.get(&document.id).map_or_else(
                    || generated_paths[&document.id].clone(),
                    |mapping| mapping.local_path.clone(),
                )
            };
            Some((document.id.clone(), path))
        })
        .collect::<BTreeMap<_, _>>();
    let mut seen_local_paths = BTreeMap::<String, String>::new();
    for (remote_id, local_path) in &local_paths {
        validate_managed_path(&state.destination, local_path)?;
        if let Some(existing) =
            seen_local_paths.insert(portable_path_key(local_path), remote_id.clone())
        {
            return Err(AppError::operation(format!(
                "Outline documents `{existing}` and `{remote_id}` map to the same portable local path `{local_path}`"
            )));
        }
    }
    let mut actions = Vec::with_capacity(selected.len() + state.documents.len());
    for document in &selected {
        let local_path = local_paths[&document.id].clone();
        let mapped_path = state
            .documents
            .get(&document.id)
            .map(|mapping| mapping.local_path.as_str());
        let move_source = mapped_path.filter(|path| *path != local_path);
        let translated = outline_document_links_to_obsidian(
            &outline_to_obsidian_markdown(&document.text),
            |remote_id| local_paths.get(remote_id).cloned(),
        );
        let mapping = state.documents.get(&document.id);
        let (desired, attachments) = plan_document_attachments(
            paths,
            &state.destination,
            document,
            &local_path,
            &translated,
            mapping,
        )?;
        let mut diagnostics = outline_conversion_diagnostics(document);
        diagnostics.extend(
            attachments
                .iter()
                .filter(|attachment| desired.contains(&attachment.remote_url))
                .map(|attachment| OutlinePullDiagnostic {
                    remote_document_id: document.id.clone(),
                    kind: OutlinePullDiagnosticKind::UnrewrittenAttachmentDestination,
                    message: format!(
                        "preserved attachment destination `{}` because its source span could not be rewritten safely",
                        attachment.remote_url
                    ),
                }),
        );
        let content_path = move_source.unwrap_or(&local_path);
        let local_content = match secure_read_to_string(paths.vault_root(), Path::new(content_path))
        {
            Ok(content) => Some(content),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(AppError::operation(error)),
        };
        let desired = with_local_frontmatter(
            desired,
            local_content.as_deref(),
            options.new_note_frontmatter.as_deref(),
        );
        let desired_hash = content_hash(&desired);
        let local_hash = local_content.as_deref().map(content_hash);
        let note_local_changed = match (mapping, local_hash.as_deref()) {
            (Some(mapping), Some(hash)) => mapping.locally_edited(hash),
            (Some(_), None) | (None, Some(_)) => true,
            (None, None) => false,
        };
        let attachment_local_changed = attachments
            .iter()
            .any(|attachment| attachment.local_changed || attachment.unmanaged_collision);
        let local_changed = note_local_changed || attachment_local_changed;
        let local_note_missing = mapping.is_some() && local_content.is_none();
        let attachment_needs_download = attachments
            .iter()
            .any(|attachment| attachment.needs_download);
        let remote_content_changed = mapping.is_none_or(|mapping| {
            mapping.last_remote_source_hash.as_ref().map_or_else(
                || desired_hash != mapping.last_remote_content_hash,
                |hash| content_hash(&document.text) != *hash,
            )
        });
        let remote_changed = mapping.is_none_or(|mapping| {
            remote_content_changed
                || document.title != mapping.last_remote_title
                || document.parent_document_id != mapping.last_remote_parent_id
        });
        let desired_matches_local = local_hash.as_deref() == Some(desired_hash.as_str());
        let collision = (mapping.is_none() && local_content.is_some() && !desired_matches_local)
            || (move_source.is_some() && paths.vault_root().join(&local_path).exists())
            || attachments
                .iter()
                .any(|attachment| attachment.unmanaged_collision);
        let conflicted = collision
            || local_note_missing
            || (attachment_local_changed && remote_content_changed)
            || (note_local_changed && remote_content_changed && !desired_matches_local);
        let conflict_markers_available = !attachment_local_changed
            && !local_note_missing
            && move_source.is_none()
            && local_content.is_some();
        let reviewed_merge = (conflicted
            && conflict_policy.resolution(&local_path)
                == Some(OutlinePullConflictResolution::ConflictMarkers)
            && conflict_markers_available)
            .then(|| {
                let base = mapping
                    .map(|mapping| mapping_base_content(paths, &state.profile, mapping))
                    .transpose()?;
                crate::text_merge::three_way_merge(
                    &extract_local_from_diff3(local_content.as_deref().unwrap_or_default()),
                    base.as_deref().unwrap_or_default(),
                    &desired,
                    &format!("OUTLINE {}", document.id),
                )
            })
            .transpose()?;
        let (kind, reason) = if conflicted {
            match conflict_policy.resolution(&local_path) {
                Some(OutlinePullConflictResolution::OverwriteLocal) => (
                    if move_source.is_some() && local_content.is_some() {
                        OutlinePullActionKind::Move
                    } else if mapping.is_some() {
                        OutlinePullActionKind::Update
                    } else {
                        OutlinePullActionKind::Create
                    },
                    "overwrite the reviewed local conflict with Outline",
                ),
                Some(OutlinePullConflictResolution::ConflictMarkers)
                    if conflict_markers_available =>
                {
                    if reviewed_merge
                        .as_ref()
                        .is_some_and(|merge| merge.has_conflicts)
                    {
                        (
                            OutlinePullActionKind::WriteConflictMarkers,
                            "write localized diff3 markers for overlapping edits",
                        )
                    } else {
                        (
                            OutlinePullActionKind::AutoMerge,
                            "automatically merge non-overlapping local and Outline edits",
                        )
                    }
                }
                _ => (
                    OutlinePullActionKind::Conflict,
                    if collision {
                        "an unmanaged local note or attachment occupies an Outline destination"
                    } else if local_note_missing {
                        "the managed local note is missing while its Outline document still exists"
                    } else if attachment_local_changed {
                        "a local attachment changed while the Outline document also changed"
                    } else {
                        "local and Outline content changed since the last successful pull"
                    },
                ),
            }
        } else if mapping.is_none() {
            (
                OutlinePullActionKind::Create,
                if desired_matches_local {
                    "adopt an existing local file that already matches Outline"
                } else {
                    "materialize a new Outline document"
                },
            )
        } else if move_source.is_some() && local_content.is_some() {
            (
                OutlinePullActionKind::Move,
                "apply the reviewed Outline title or hierarchy path",
            )
        } else if remote_changed && (!local_changed || desired_matches_local) {
            (
                OutlinePullActionKind::Update,
                if desired_matches_local {
                    "adopt a resolved local file that matches the current Outline document"
                } else {
                    "Outline document changed"
                },
            )
        } else if attachment_needs_download {
            (
                OutlinePullActionKind::Update,
                "repair missing materialized Outline attachments",
            )
        } else {
            (
                OutlinePullActionKind::Unchanged,
                if local_changed {
                    "local content changed while Outline remained unchanged"
                } else {
                    "local and Outline content match the pull baseline"
                },
            )
        };
        let rewritten_local_paths = if kind == OutlinePullActionKind::Move {
            let source_path = move_source.expect("move action has source");
            plan_pull_move(paths, source_path, &local_path, write_lock_held)?
                .rewritten_files
                .into_iter()
                .map(|file| file.path)
                .collect()
        } else {
            Vec::new()
        };
        let preserves_local_changes =
            kind == OutlinePullActionKind::Move && local_changed && !remote_content_changed;
        let stale_attachment_actions =
            plan_stale_attachment_actions(paths, document, mapping, &attachments, options)?;
        actions.push(OutlinePullAction {
            kind,
            remote_document_id: document.id.clone(),
            local_path,
            reason: reason.to_string(),
            local_changed,
            remote_changed,
            source_local_path: (kind == OutlinePullActionKind::Move)
                .then(|| move_source.expect("move action has source").to_string()),
            rewritten_local_paths,
            attachment_paths: attachments
                .iter()
                .map(|attachment| attachment.local_path.clone())
                .collect(),
            downloaded_attachment_paths: Vec::new(),
            preserves_local_changes,
            conflict_markers_available,
            diagnostics,
            desired_content: Some(desired),
            merged_content: reviewed_merge.map(|merge| merge.content),
            local_content,
            attachments,
            stale_attachment_url: None,
        });
        actions.extend(stale_attachment_actions);
    }
    for (remote_id, mapping) in &state.documents {
        if !active.iter().any(|document| document.id == *remote_id) {
            let local_content =
                match secure_read_to_string(paths.vault_root(), Path::new(&mapping.local_path)) {
                    Ok(content) => Some(content),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                    Err(error) => return Err(AppError::operation(error)),
                };
            let local_changed = local_content
                .as_deref()
                .is_none_or(|content| mapping.locally_edited(&content_hash(content)));
            let (kind, local_path, source_local_path, rewritten_local_paths, reason) = match options
                .missing_policy
                .resolution(remote_id)
            {
                OutlinePullMissingResolution::Retain => (
                    OutlinePullActionKind::RemoteMissing,
                    mapping.local_path.clone(),
                    None,
                    Vec::new(),
                    "managed Outline document is no longer in scope; local file retained",
                ),
                OutlinePullMissingResolution::Archive { directory } => {
                    let directory = validate_destination(directory)?;
                    let archive_path =
                        missing_archive_path(&directory, remote_id, &mapping.local_path);
                    validate_managed_path(&directory, &archive_path)?;
                    let rewritten = if local_content.is_some() {
                        plan_pull_move(paths, &mapping.local_path, &archive_path, write_lock_held)?
                            .rewritten_files
                            .into_iter()
                            .map(|file| file.path)
                            .collect()
                    } else {
                        Vec::new()
                    };
                    (
                        OutlinePullActionKind::ArchiveMissing,
                        archive_path,
                        local_content.as_ref().map(|_| mapping.local_path.clone()),
                        rewritten,
                        "archive the missing remote document at a recoverable local path",
                    )
                }
                OutlinePullMissingResolution::Delete => (
                    OutlinePullActionKind::DeleteMissing,
                    mapping.local_path.clone(),
                    local_content.as_ref().map(|_| mapping.local_path.clone()),
                    Vec::new(),
                    "permanently delete the explicitly confirmed missing remote document",
                ),
            };
            actions.push(OutlinePullAction {
                kind,
                remote_document_id: remote_id.clone(),
                local_path,
                reason: reason.to_string(),
                local_changed,
                remote_changed: true,
                source_local_path,
                rewritten_local_paths,
                attachment_paths: mapping
                    .attachments
                    .values()
                    .map(|attachment| attachment.local_path.clone())
                    .collect(),
                downloaded_attachment_paths: Vec::new(),
                preserves_local_changes: false,
                conflict_markers_available: false,
                diagnostics: Vec::new(),
                desired_content: None,
                merged_content: None,
                local_content: None,
                attachments: Vec::new(),
                stale_attachment_url: None,
            });
        } else if !selected_ids.contains(remote_id) {
            actions.push(OutlinePullAction {
                kind: OutlinePullActionKind::OutOfScope,
                remote_document_id: remote_id.clone(),
                local_path: mapping.local_path.clone(),
                reason: "managed Outline document is outside this pull's selected scope"
                    .to_string(),
                local_changed: false,
                remote_changed: false,
                source_local_path: None,
                rewritten_local_paths: Vec::new(),
                attachment_paths: Vec::new(),
                downloaded_attachment_paths: Vec::new(),
                preserves_local_changes: true,
                conflict_markers_available: false,
                diagnostics: Vec::new(),
                desired_content: None,
                merged_content: None,
                local_content: None,
                attachments: Vec::new(),
                stale_attachment_url: None,
            });
        }
    }
    actions.sort_by(|left, right| left.local_path.cmp(&right.local_path));
    refuse_mdbase_record_writes(paths, &actions)?;
    Ok(actions)
}

/// Refuse a pull that would write, move, or rewrite an mdbase collection
/// record. The pull applies its own journaled plan under the vault write
/// lock, outside mdbase's validated transaction, so it must not touch a
/// record; the destination belongs outside the collection or in its
/// `settings.exclude`.
fn refuse_mdbase_record_writes(
    paths: &VaultPaths,
    actions: &[OutlinePullAction],
) -> Result<(), AppError> {
    let mut touched = Vec::new();
    for action in actions
        .iter()
        .filter(|action| pull_action_mutates(action.kind))
    {
        touched.push(action.local_path.clone());
        if let Some(source) = action.source_local_path.as_deref() {
            touched.push(source.to_string());
            if matches!(
                action.kind,
                OutlinePullActionKind::Move | OutlinePullActionKind::ArchiveMissing
            ) {
                touched.extend(
                    vulcan_core::move_rewrite::move_candidate_paths(
                        paths,
                        source,
                        &action.local_path,
                    )
                    .map_err(AppError::operation)?,
                );
            }
        }
    }
    crate::note_writes::refuse_mdbase_record_paths(
        paths,
        touched.iter().map(String::as_str),
        "Outline pull",
    )
}

fn generate_paths(
    remote: &[OutlineRemoteDocument],
    selected_ids: &BTreeSet<String>,
    destination: &str,
    scope_roots: &BTreeSet<String>,
) -> Result<BTreeMap<String, String>, AppError> {
    let by_id = remote
        .iter()
        .map(|document| (document.id.as_str(), document))
        .collect::<BTreeMap<_, _>>();
    let component_names = allocate_portable_component_names(remote);
    let mut paths = BTreeMap::new();
    for document in remote
        .iter()
        .filter(|document| selected_ids.contains(&document.id))
    {
        let mut titles = vec![component_names[&document.id].clone()];
        let mut parent = document.parent_document_id.as_deref();
        let mut seen = BTreeSet::from([document.id.as_str()]);
        let mut current = document.id.as_str();
        while let Some(parent_id) = parent {
            if scope_roots.contains(current) {
                break;
            }
            if !seen.insert(parent_id) {
                return Err(AppError::operation(
                    "Outline hierarchy contains a parent cycle",
                ));
            }
            let Some(parent_document) = by_id.get(parent_id) else {
                return Err(AppError::operation(format!(
                    "Outline document `{}` references missing or archived parent `{parent_id}`",
                    document.id
                )));
            };
            titles.push(component_names[&parent_document.id].clone());
            current = parent_document.id.as_str();
            parent = parent_document.parent_document_id.as_deref();
        }
        titles.reverse();
        let file = titles.pop().expect("document title exists");
        let mut path = PathBuf::from(destination);
        path.extend(titles);
        path.push(format!("{file}.md"));
        validate_portable_generated_path(&path)?;
        paths.insert(
            document.id.clone(),
            path.to_string_lossy().replace('\\', "/"),
        );
    }
    let mut seen = BTreeMap::<String, String>::new();
    for (remote_id, path) in &paths {
        if let Some(existing) = seen.insert(portable_path_key(path), remote_id.clone()) {
            return Err(AppError::operation(format!(
                "Outline hierarchy maps remote documents `{existing}` and `{remote_id}` to the same portable local path `{path}`"
            )));
        }
    }
    Ok(paths)
}

fn allocate_portable_component_names(remote: &[OutlineRemoteDocument]) -> BTreeMap<String, String> {
    let mut groups = BTreeMap::<(Option<&str>, String), Vec<&OutlineRemoteDocument>>::new();
    for document in remote {
        let title = safe_title(&document.title, &document.id);
        groups
            .entry((
                document.parent_document_id.as_deref(),
                portable_path_key(&title),
            ))
            .or_default()
            .push(document);
    }
    let mut allocated = BTreeMap::new();
    for documents in groups.values() {
        for document in documents {
            let title = safe_title(&document.title, &document.id);
            let name = if documents.len() == 1 {
                title
            } else {
                let hash = bytes_hash(document.id.as_bytes());
                let suffix = format!("-{}", &hash[..8]);
                format!(
                    "{}{}",
                    truncate_utf8_bytes(&title, 120 - suffix.len()),
                    suffix
                )
            };
            allocated.insert(document.id.clone(), name);
        }
    }
    allocated
}

fn plan_pull_move(
    paths: &VaultPaths,
    source: &str,
    destination: &str,
    write_lock_held: bool,
) -> Result<vulcan_core::MoveSummary, AppError> {
    if write_lock_held {
        vulcan_core::move_rewrite::move_note_unlocked(paths, source, destination, true)
            .map_err(AppError::operation)
    } else {
        vulcan_core::move_note(paths, source, destination, true).map_err(AppError::operation)
    }
}

fn select_remote_documents(
    active: &[OutlineRemoteDocument],
    scope: &OutlinePullScope,
) -> Result<BTreeSet<String>, AppError> {
    let by_id = active
        .iter()
        .map(|document| (document.id.as_str(), document))
        .collect::<BTreeMap<_, _>>();
    for remote_id in scope
        .root_document_ids
        .iter()
        .chain(&scope.excluded_document_ids)
    {
        if !by_id.contains_key(remote_id.as_str()) {
            return Err(AppError::operation(format!(
                "Outline pull scope references missing or archived document `{remote_id}`"
            )));
        }
    }
    if scope.max_depth.is_some() && scope.root_document_ids.is_empty() {
        return Err(AppError::operation(
            "Outline pull max depth requires at least one root document",
        ));
    }

    let distance_to = |document: &OutlineRemoteDocument,
                       targets: &BTreeSet<String>|
     -> Result<Option<usize>, AppError> {
        let mut current = Some(document.id.as_str());
        let mut depth = 0usize;
        let mut seen = BTreeSet::new();
        while let Some(remote_id) = current {
            if !seen.insert(remote_id) {
                return Err(AppError::operation(
                    "Outline hierarchy contains a parent cycle",
                ));
            }
            if targets.contains(remote_id) {
                return Ok(Some(depth));
            }
            current = by_id
                .get(remote_id)
                .and_then(|parent| parent.parent_document_id.as_deref());
            depth += 1;
        }
        Ok(None)
    };

    let mut selected = BTreeSet::new();
    for document in active {
        let included = if scope.root_document_ids.is_empty() {
            true
        } else {
            distance_to(document, &scope.root_document_ids)?
                .is_some_and(|depth| scope.max_depth.is_none_or(|maximum| depth <= maximum))
        };
        let excluded = distance_to(document, &scope.excluded_document_ids)?.is_some();
        if included && !excluded {
            selected.insert(document.id.clone());
        }
    }
    Ok(selected)
}

fn plan_document_attachments(
    paths: &VaultPaths,
    destination: &str,
    document: &OutlineRemoteDocument,
    note_path: &str,
    source: &str,
    mapping: Option<&OutlinePullMapping>,
) -> Result<(String, Vec<OutlinePullAttachmentPlan>), AppError> {
    let labels = outline_attachment_links(source);
    let mut attachments = Vec::with_capacity(labels.len());
    let mut replacements = BTreeMap::new();
    for (remote_url, label) in labels {
        let existing = mapping.and_then(|mapping| mapping.attachments.get(&remote_url));
        let local_path = existing.map_or_else(
            || attachment_path(destination, &document.id, &remote_url, &label),
            |attachment| attachment.local_path.clone(),
        );
        validate_managed_asset_path(destination, &local_path)?;
        let (needs_download, local_changed, unmanaged_collision) =
            match secure_read(paths.vault_root(), Path::new(&local_path)) {
                Ok(bytes) => existing.map_or((true, false, true), |attachment| {
                    (false, bytes_hash(&bytes) != attachment.content_hash, false)
                }),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (true, false, false),
                Err(error) => return Err(AppError::operation(error)),
            };
        replacements.insert(
            remote_url.clone(),
            relative_markdown_path(note_path, &local_path)?,
        );
        attachments.push(OutlinePullAttachmentPlan {
            remote_url,
            local_path,
            needs_download,
            local_changed,
            unmanaged_collision,
        });
    }
    let desired = rewrite_markdown_link_destinations(source, |destination| {
        replacements.get(destination).cloned()
    });
    Ok((desired, attachments))
}

pub(crate) fn outline_attachment_links(source: &str) -> BTreeMap<String, String> {
    let mut labels = BTreeMap::new();
    let mut current = None::<(String, String)>;
    for event in Parser::new_ext(source, MarkdownOptions::all()) {
        match event {
            Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. })
                if OUTLINE_ATTACHMENT_DESTINATION.is_match(&dest_url) =>
            {
                current = Some((dest_url.to_string(), String::new()));
            }
            Event::Text(text) | Event::Code(text) => {
                if let Some((_, label)) = current.as_mut() {
                    label.push_str(&text);
                }
            }
            Event::End(TagEnd::Link | TagEnd::Image) => {
                if let Some((destination, label)) = current.take() {
                    labels.entry(destination).or_insert(label);
                }
            }
            _ => {}
        }
    }
    labels
}

fn outline_conversion_diagnostics(document: &OutlineRemoteDocument) -> Vec<OutlinePullDiagnostic> {
    let mut diagnostics = Vec::new();
    if Parser::new_ext(&document.text, MarkdownOptions::all())
        .any(|event| matches!(event, Event::Html(_) | Event::InlineHtml(_)))
    {
        diagnostics.push(OutlinePullDiagnostic {
            remote_document_id: document.id.clone(),
            kind: OutlinePullDiagnosticKind::PreservedHtml,
            message: "preserved raw HTML verbatim; Obsidian rendering and safety policy may differ"
                .to_string(),
        });
    }
    if document.text.lines().any(|line| {
        let directive = line.trim();
        directive.starts_with(":::")
            && directive != ":::"
            && !matches!(
                directive,
                ":::info" | ":::tip" | ":::success" | ":::warning"
            )
    }) {
        diagnostics.push(OutlinePullDiagnostic {
            remote_document_id: document.id.clone(),
            kind: OutlinePullDiagnosticKind::PreservedUnsupportedDirective,
            message: "preserved an unsupported Outline fenced directive verbatim".to_string(),
        });
    }
    diagnostics
}

fn plan_stale_attachment_actions(
    paths: &VaultPaths,
    document: &OutlineRemoteDocument,
    mapping: Option<&OutlinePullMapping>,
    selected: &[OutlinePullAttachmentPlan],
    options: &OutlinePullOptions,
) -> Result<Vec<OutlinePullAction>, AppError> {
    let Some(mapping) = mapping else {
        return Ok(Vec::new());
    };
    let selected_urls = selected
        .iter()
        .map(|attachment| attachment.remote_url.as_str())
        .collect::<BTreeSet<_>>();
    mapping
        .attachments
        .iter()
        .filter(|(remote_url, _)| !selected_urls.contains(remote_url.as_str()))
        .map(|(remote_url, attachment)| {
            let bytes = match secure_read(paths.vault_root(), Path::new(&attachment.local_path)) {
                Ok(bytes) => Some(bytes),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(AppError::operation(error)),
            };
            let local_changed = bytes
                .as_deref()
                .is_some_and(|bytes| bytes_hash(bytes) != attachment.content_hash);
            let (kind, local_path, source_local_path, reason) =
                match &options.stale_attachment_policy {
                    OutlinePullStaleAttachmentPolicy::Retain => (
                        OutlinePullActionKind::StaleAttachment,
                        attachment.local_path.clone(),
                        None,
                        "remote document no longer references this managed attachment; local file retained",
                    ),
                    OutlinePullStaleAttachmentPolicy::Archive { directory } => {
                        let directory = validate_destination(directory)?;
                        let archive_path = stale_attachment_archive_path(
                            &directory,
                            &document.id,
                            &attachment.local_path,
                        );
                        validate_contained_file_path(&directory, &archive_path)?;
                        if bytes.is_some() && paths.vault_root().join(&archive_path).exists() {
                            return Err(AppError::operation(format!(
                                "stale Outline attachment archive destination `{archive_path}` already exists"
                            )));
                        }
                        (
                            OutlinePullActionKind::ArchiveStaleAttachment,
                            archive_path,
                            bytes.as_ref().map(|_| attachment.local_path.clone()),
                            "archive the stale managed attachment at a recoverable local path",
                        )
                    }
                    OutlinePullStaleAttachmentPolicy::Delete => (
                        OutlinePullActionKind::DeleteStaleAttachment,
                        attachment.local_path.clone(),
                        bytes.as_ref().map(|_| attachment.local_path.clone()),
                        "permanently delete the explicitly confirmed stale managed attachment",
                    ),
                };
            Ok(OutlinePullAction {
                kind,
                remote_document_id: document.id.clone(),
                local_path,
                reason: reason.to_string(),
                local_changed,
                remote_changed: true,
                source_local_path,
                rewritten_local_paths: Vec::new(),
                attachment_paths: Vec::new(),
                downloaded_attachment_paths: Vec::new(),
                preserves_local_changes: kind == OutlinePullActionKind::StaleAttachment,
                conflict_markers_available: false,
                diagnostics: Vec::new(),
                desired_content: None,
                merged_content: None,
                local_content: None,
                attachments: Vec::new(),
                stale_attachment_url: Some(remote_url.clone()),
            })
        })
        .collect()
}

fn attachment_path(destination: &str, document_id: &str, remote_url: &str, label: &str) -> String {
    let document_hash = bytes_hash(document_id.as_bytes());
    let url_hash = bytes_hash(remote_url.as_bytes());
    let label = Path::new(label)
        .file_name()
        .and_then(|name| name.to_str())
        .map_or("attachment.bin", |name| name);
    let mut filename = safe_title(label, &url_hash);
    if !filename.contains('.') {
        filename.push_str(".bin");
    }
    let filename = truncate_filename_preserving_extension(&filename, 96);
    format!(
        "{destination}/_attachments/{}/{}-{filename}",
        &document_hash[..16],
        &url_hash[..12]
    )
}

fn missing_archive_path(directory: &str, remote_id: &str, source_path: &str) -> String {
    let remote_hash = bytes_hash(remote_id.as_bytes());
    let filename = Path::new(source_path)
        .file_name()
        .and_then(|filename| filename.to_str())
        .unwrap_or("missing.md");
    format!("{directory}/{}-{filename}", &remote_hash[..12])
}

fn stale_attachment_archive_path(directory: &str, remote_id: &str, source_path: &str) -> String {
    let remote_hash = bytes_hash(remote_id.as_bytes());
    let filename = Path::new(source_path)
        .file_name()
        .and_then(|filename| filename.to_str())
        .unwrap_or("attachment.bin");
    format!("{directory}/{}/{}", &remote_hash[..12], filename)
}

fn relative_markdown_path(note_path: &str, target_path: &str) -> Result<String, AppError> {
    let note_parent = Path::new(note_path)
        .parent()
        .ok_or_else(|| AppError::operation("Outline pull note path has no parent"))?;
    let source = note_parent.components().collect::<Vec<_>>();
    let target = Path::new(target_path).components().collect::<Vec<_>>();
    let common = source
        .iter()
        .zip(&target)
        .take_while(|(left, right)| left == right)
        .count();
    let mut relative = PathBuf::new();
    for _ in common..source.len() {
        relative.push("..");
    }
    for component in &target[common..] {
        relative.push(component.as_os_str());
    }
    Ok(relative.to_string_lossy().replace('\\', "/"))
}

pub(crate) fn safe_title(title: &str, remote_id: &str) -> String {
    let title = title
        .chars()
        .map(|character| {
            if character.is_control()
                || matches!(
                    character,
                    '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
                )
            {
                '-'
            } else {
                character
            }
        })
        .collect::<String>();
    let title = title.trim().trim_matches('.').trim_end_matches([' ', '.']);
    let title = if title.is_empty() {
        format!("untitled-{}", &remote_id[..remote_id.len().min(8)])
    } else {
        title.to_string()
    };
    let title = if is_windows_reserved_component(&title) {
        format!("_{title}")
    } else {
        title
    };
    truncate_filename_preserving_extension(&title, 120)
}

fn is_windows_reserved_component(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or(component);
    let upper = stem.to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || upper
            .strip_prefix("COM")
            .or_else(|| upper.strip_prefix("LPT"))
            .is_some_and(|number| {
                matches!(number, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
            })
}

fn truncate_utf8_bytes(value: &str, maximum: usize) -> &str {
    if value.len() <= maximum {
        return value;
    }
    let mut boundary = maximum;
    while !value.is_char_boundary(boundary) {
        boundary -= 1;
    }
    value[..boundary].trim_end_matches([' ', '.'])
}

fn truncate_filename_preserving_extension(value: &str, maximum: usize) -> String {
    if value.len() <= maximum {
        return value.to_string();
    }
    let Some((stem, extension)) = value.rsplit_once('.') else {
        return truncate_utf8_bytes(value, maximum).to_string();
    };
    let suffix = format!(".{extension}");
    if suffix.len() >= maximum {
        return truncate_utf8_bytes(value, maximum).to_string();
    }
    format!(
        "{}{}",
        truncate_utf8_bytes(stem, maximum - suffix.len()),
        suffix
    )
}

fn portable_path_key(path: &str) -> String {
    path.nfkc().flat_map(char::to_lowercase).collect()
}

fn validate_portable_generated_path(path: &Path) -> Result<(), AppError> {
    let rendered = path.to_string_lossy().replace('\\', "/");
    if rendered.len() > 240 {
        return Err(AppError::operation(format!(
            "Outline hierarchy generates a local path longer than the portable 240-byte limit: `{rendered}`"
        )));
    }
    Ok(())
}

fn validate_destination(destination: &str) -> Result<String, AppError> {
    let normalized = destination.trim().replace('\\', "/");
    let destination = normalized.trim_end_matches('/');
    let path = Path::new(destination);
    if destination.is_empty()
        || path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
        || destination == ".vulcan"
        || destination.starts_with(".vulcan/")
    {
        return Err(AppError::operation(
            "Outline pull destination must be a non-internal relative vault directory",
        ));
    }
    Ok(destination.to_string())
}

fn validate_managed_path(destination: &str, local_path: &str) -> Result<(), AppError> {
    let path = Path::new(local_path);
    if local_path.contains('\\')
        || path.is_absolute()
        || !vulcan_core::paths::has_markdown_extension(path)
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
        || !path.starts_with(Path::new(destination))
    {
        return Err(AppError::operation(
            "Outline pull state contains an unsafe local path",
        ));
    }
    Ok(())
}

fn validate_managed_asset_path(destination: &str, local_path: &str) -> Result<(), AppError> {
    let path = Path::new(local_path);
    if local_path.contains('\\')
        || path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
        || !path.starts_with(Path::new(destination).join("_attachments"))
    {
        return Err(AppError::operation(
            "Outline pull state contains an unsafe attachment path",
        ));
    }
    Ok(())
}

fn validate_contained_file_path(directory: &str, local_path: &str) -> Result<(), AppError> {
    let path = Path::new(local_path);
    if local_path.contains('\\')
        || path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
        || !path.starts_with(Path::new(directory))
        || path == Path::new(directory)
    {
        return Err(AppError::operation(
            "Outline pull planned an unsafe contained file path",
        ));
    }
    Ok(())
}

/// Moves a note under the held write lock; open editors follow it (web
/// co-editing design §9.4).
fn move_note(
    paths: &VaultPaths,
    live: &mut ConnectorMoves,
    from: &str,
    to: &str,
) -> Result<vulcan_core::MoveSummary, AppError> {
    let guard = live.before_move(paths, from, to)?;
    let moved = vulcan_core::move_rewrite::move_note_unlocked(paths, from, to, false)
        .map_err(AppError::operation);
    guard.finish(moved.is_ok());
    moved
}

fn remove_managed_file(paths: &VaultPaths, local_path: &str) -> Result<(), AppError> {
    match secure_read(paths.vault_root(), Path::new(local_path)) {
        Ok(_) => fs::remove_file(paths.vault_root().join(local_path)).map_err(AppError::operation),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(AppError::operation(error)),
    }
}

fn pull_action_mutates(kind: OutlinePullActionKind) -> bool {
    matches!(
        kind,
        OutlinePullActionKind::Create
            | OutlinePullActionKind::Update
            | OutlinePullActionKind::Move
            | OutlinePullActionKind::WriteConflictMarkers
            | OutlinePullActionKind::AutoMerge
            | OutlinePullActionKind::ArchiveMissing
            | OutlinePullActionKind::DeleteMissing
            | OutlinePullActionKind::ArchiveStaleAttachment
            | OutlinePullActionKind::DeleteStaleAttachment
    )
}

fn pull_action_journal_key(action: &OutlinePullAction) -> String {
    format!(
        "{:?}:{}:{}",
        action.kind, action.remote_document_id, action.local_path
    )
}

fn complete_journal_action(state: &mut OutlinePullState, action: &OutlinePullAction) {
    if let Some(journal) = state.incomplete_operation.as_mut() {
        if journal
            .pending_actions
            .remove(&pull_action_journal_key(action))
        {
            journal.completed_actions += 1;
        }
    }
}

fn ensure_pull_not_cancelled(
    is_cancelled: &dyn Fn() -> bool,
    operation_id: Option<&str>,
) -> Result<(), AppError> {
    if is_cancelled() {
        Err(AppError::operation(operation_id.map_or_else(
            || "Outline pull cancelled before mutation".to_string(),
            |operation_id| {
                format!(
                    "Outline pull operation `{operation_id}` cancelled; its durable journal will be resumed by the next live pull"
                )
            },
        )))
    } else {
        Ok(())
    }
}

fn emit_pull_progress(
    on_progress: &mut dyn FnMut(&OutlinePullProgress),
    phase: OutlinePullPhase,
    processed: usize,
    total: usize,
    current_path: Option<&str>,
    operation_id: Option<&str>,
) {
    on_progress(&OutlinePullProgress {
        phase,
        processed,
        total,
        current_path: current_path.map(str::to_string),
        operation_id: operation_id.map(str::to_string),
    });
}

fn extract_local_from_diff3(content: &str) -> String {
    parse_local_diff3(content)
        .ok()
        .flatten()
        .map_or_else(|| content.to_string(), |(local, _)| local)
}

fn parse_local_diff3(content: &str) -> Result<Option<(String, usize)>, ()> {
    crate::text_merge::local_side(content, "OUTLINE ")
}

#[allow(clippy::too_many_arguments)]
fn report(
    profile: &str,
    collection_id: &str,
    destination: &str,
    dry_run: bool,
    applied: bool,
    operation_id: Option<String>,
    resumed_operation: bool,
    remote_capabilities: OutlinePullRemoteCapabilities,
    actions: Vec<OutlinePullAction>,
) -> OutlinePullReport {
    let count = |kind| actions.iter().filter(|action| action.kind == kind).count();
    let attachments_planned = actions.iter().map(|action| action.attachments.len()).sum();
    let attachments_downloaded = actions
        .iter()
        .map(|action| action.downloaded_attachment_paths.len())
        .sum();
    let diagnostics = actions
        .iter()
        .flat_map(|action| action.diagnostics.iter().cloned())
        .collect();
    OutlinePullReport {
        profile: profile.to_string(),
        collection_id: collection_id.to_string(),
        destination: destination.to_string(),
        dry_run,
        applied,
        operation_id,
        resumed_operation,
        conflicts: count(OutlinePullActionKind::Conflict),
        created: count(OutlinePullActionKind::Create),
        updated: count(OutlinePullActionKind::Update),
        moved: count(OutlinePullActionKind::Move),
        unchanged: count(OutlinePullActionKind::Unchanged),
        conflict_markers_written: count(OutlinePullActionKind::WriteConflictMarkers),
        auto_merged: count(OutlinePullActionKind::AutoMerge),
        remote_missing: count(OutlinePullActionKind::RemoteMissing),
        archived_missing: count(OutlinePullActionKind::ArchiveMissing),
        deleted_missing: count(OutlinePullActionKind::DeleteMissing),
        out_of_scope: count(OutlinePullActionKind::OutOfScope),
        attachments_planned,
        attachments_downloaded,
        stale_attachments: count(OutlinePullActionKind::StaleAttachment),
        archived_stale_attachments: count(OutlinePullActionKind::ArchiveStaleAttachment),
        deleted_stale_attachments: count(OutlinePullActionKind::DeleteStaleAttachment),
        diagnostics,
        remote_capabilities,
        actions,
        shared_bindings: None,
        live_editors: BTreeMap::new(),
    }
}

/// The notes a pull's actions move or delete: (`from`, `to`) for moves,
/// the path for deletes.
fn moved_and_deleted(actions: &[OutlinePullAction]) -> (Vec<(&str, &str)>, Vec<&str>) {
    let mut moves = Vec::new();
    let mut deletes = Vec::new();
    for action in actions {
        match action.kind {
            OutlinePullActionKind::Move | OutlinePullActionKind::ArchiveMissing => {
                if let Some(from) = action.source_local_path.as_deref() {
                    moves.push((from, action.local_path.as_str()));
                }
            }
            OutlinePullActionKind::DeleteMissing => deletes.push(action.local_path.as_str()),
            _ => {}
        }
    }
    (moves, deletes)
}

/// Editors per note the actions move or delete, for a plan.
fn live_editors(paths: &VaultPaths, actions: &[OutlinePullAction]) -> BTreeMap<String, usize> {
    let (moves, deletes) = moved_and_deleted(actions);
    crate::collab::moves::live_editors_of(
        paths,
        moves.into_iter().map(|(from, _)| from).chain(deletes),
    )
}

/// Before the write lock, which an editor's save needs (web co-editing
/// design §9.4): when someone co-edits a note under the destination, plans
/// once without the lock and has the open notes the pull moves or deletes
/// save and get ready, so the locked plan sees what they saved. The planned
/// deletes are prepared only when their count is confirmed, as the run
/// checks before it applies anything.
fn prepare_live_moves(
    paths: &VaultPaths,
    api: &dyn OutlineApi,
    profile: &str,
    collection_id: &str,
    destination: &str,
    conflict_policy: &OutlinePullConflictPolicy,
    options: &OutlinePullOptions,
) -> Result<ConnectorMoves, AppError> {
    let prefix = format!("{destination}/");
    let co_edited = crate::integrations::sessions::active_sessions(paths)?
        .into_iter()
        .filter(|record| {
            record.connector == crate::integrations::sessions::APP_CONNECTOR
                && record.path.starts_with(&prefix)
        })
        .map(|record| record.path)
        .collect::<BTreeSet<_>>();
    if co_edited.is_empty() {
        return Ok(ConnectorMoves::default());
    }
    let state = load_state(
        paths,
        profile,
        collection_id,
        destination,
        options.connector_identity.as_deref(),
    )?;
    let remote = api.list_collection_documents(collection_id)?;
    validate_remote_work_limit(&remote, options)?;
    let actions = plan_pull(paths, &remote, &state, conflict_policy, options, false)?;
    if actions
        .iter()
        .any(|action| action.kind == OutlinePullActionKind::Conflict)
    {
        return Ok(ConnectorMoves::default());
    }
    let (moves, deletes) = moved_and_deleted(&actions);
    let deletes = if options.confirmed_delete_count == Some(deletes.len()) {
        deletes
    } else {
        Vec::new()
    };
    ConnectorMoves::prepare(
        paths,
        moves
            .into_iter()
            .filter(|(from, _)| co_edited.contains(*from)),
        deletes.into_iter().filter(|path| co_edited.contains(*path)),
    )
}

fn content_hash(content: &str) -> String {
    bytes_hash(content.as_bytes())
}

fn validate_remote_work_limit(
    remote: &[OutlineRemoteDocument],
    options: &OutlinePullOptions,
) -> Result<(), AppError> {
    if options.max_remote_documents == 0 || options.max_remote_content_bytes == 0 {
        return Err(AppError::operation(
            "Outline pull document and content byte limits must be greater than zero",
        ));
    }
    if remote.len() > options.max_remote_documents {
        return Err(AppError::operation(format!(
            "Outline collection contains {} documents, exceeding the configured pull limit of {}",
            remote.len(),
            options.max_remote_documents
        )));
    }
    let content_bytes = remote.iter().try_fold(0usize, |total, document| {
        total.checked_add(document.text.len())
    });
    if content_bytes.is_none_or(|total| total > options.max_remote_content_bytes) {
        return Err(AppError::operation(format!(
            "Outline collection content exceeds the configured pull byte limit of {}",
            options.max_remote_content_bytes
        )));
    }
    Ok(())
}

fn validate_remote_conformance(
    remote: &[OutlineRemoteDocument],
    collection_id: &str,
    snapshot_relisted: bool,
) -> Result<OutlinePullRemoteCapabilities, AppError> {
    let mut documents = BTreeMap::new();
    for document in remote {
        if document.id.trim().is_empty() || document.title.trim().is_empty() {
            return Err(AppError::operation(
                "Outline returned a document without a stable ID or title",
            ));
        }
        if document.collection_id != collection_id {
            return Err(AppError::operation(format!(
                "Outline returned document `{}` outside the requested collection",
                document.id
            )));
        }
        if document.parent_document_id.as_deref() == Some(document.id.as_str()) {
            return Err(AppError::operation(format!(
                "Outline document `{}` is its own parent",
                document.id
            )));
        }
        if documents.insert(document.id.as_str(), document).is_some() {
            return Err(AppError::operation(format!(
                "Outline returned duplicate document ID `{}`",
                document.id
            )));
        }
    }
    for document in remote {
        if let Some(parent_id) = document.parent_document_id.as_deref() {
            if !documents.contains_key(parent_id) {
                return Err(AppError::operation(format!(
                    "Outline document `{}` references missing parent `{parent_id}`",
                    document.id
                )));
            }
            let mut visited = BTreeSet::new();
            let mut current = Some(document.id.as_str());
            while let Some(id) = current {
                if !visited.insert(id) {
                    return Err(AppError::operation(format!(
                        "Outline hierarchy contains a cycle through document `{id}`"
                    )));
                }
                current = documents
                    .get(id)
                    .and_then(|ancestor| ancestor.parent_document_id.as_deref());
            }
        }
    }
    let coverage = |present: usize, field: &str| {
        if present == 0 {
            Ok(OutlinePullMetadataCoverage::Absent)
        } else if present == remote.len() {
            Ok(OutlinePullMetadataCoverage::Complete)
        } else {
            Err(AppError::operation(format!(
                "Outline returned inconsistent `{field}` metadata coverage across the collection"
            )))
        }
    };
    Ok(OutlinePullRemoteCapabilities {
        contract: "outline-rpc-markdown-v1".to_string(),
        markdown_documents: true,
        complete_hierarchy: true,
        revision_metadata: coverage(
            remote
                .iter()
                .filter(|document| document.revision.is_some())
                .count(),
            "revision",
        )?,
        updated_at_metadata: coverage(
            remote
                .iter()
                .filter(|document| document.updated_at.is_some())
                .count(),
            "updatedAt",
        )?,
        snapshot_relisted,
    })
}

fn same_remote_snapshot(left: &[OutlineRemoteDocument], right: &[OutlineRemoteDocument]) -> bool {
    let mut left = left.iter().collect::<Vec<_>>();
    let mut right = right.iter().collect::<Vec<_>>();
    left.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    right.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    left == right
}

fn validate_attachment_work_limit(
    actions: &[OutlinePullAction],
    options: &OutlinePullOptions,
) -> Result<(), AppError> {
    if options.max_attachments == 0
        || options.max_attachment_bytes == 0
        || options.max_total_attachment_bytes == 0
    {
        return Err(AppError::operation(
            "Outline pull attachment limits must be greater than zero",
        ));
    }
    let count = actions
        .iter()
        .map(|action| action.attachments.len())
        .sum::<usize>();
    if count > options.max_attachments {
        return Err(AppError::operation(format!(
            "Outline pull references {count} attachments, exceeding the configured limit of {}",
            options.max_attachments
        )));
    }
    Ok(())
}

fn bytes_hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn state_path(paths: &VaultPaths, profile: &str) -> Result<PathBuf, AppError> {
    validate_state_profile(profile)?;
    crate::device_state::path(
        paths,
        &PathBuf::from("integrations/outline-pull").join(format!("{profile}.sqlite")),
    )
}

fn validate_state_profile(profile: &str) -> Result<(), AppError> {
    if profile.is_empty()
        || !profile
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
    {
        return Err(AppError::operation(
            "Outline profile names may contain only ASCII letters, digits, '-' and '_'",
        ));
    }
    Ok(())
}

/// The JSON file used before the keyed store, still read for migration.
fn legacy_state_relative_path(profile: &str) -> PathBuf {
    PathBuf::from("integrations/outline-pull").join(format!("{profile}.json"))
}

fn snapshot_directory(state_path: &Path) -> PathBuf {
    state_path
        .parent()
        .expect("state path has a parent")
        .join("sources")
}

/// Reads pull state without locking or migrating. Mappings carry content
/// hashes only; content stays in snapshots until a merge needs it (see
/// [`mapping_base_content`]), so loading costs no more than the mapping rows.
fn read_state(paths: &VaultPaths, profile: &str) -> Result<Option<OutlinePullState>, AppError> {
    validate_state_profile(profile)?;
    let path = state_path(paths, profile)?;
    if let Some(store) = KeyedStateStore::open_read_only(&path)? {
        return load_from_store(&store).map(Some);
    }
    // State written before the keyed store is read until the next locked
    // operation migrates it.
    let legacy_path = legacy_state_path(paths, profile)?;
    if !legacy_path.exists() {
        return Ok(None);
    }
    parse_legacy_state(&legacy_path).map(Some)
}

fn legacy_state_path(paths: &VaultPaths, profile: &str) -> Result<PathBuf, AppError> {
    crate::device_state::readable_path(paths, &legacy_state_relative_path(profile))
}

/// The snapshot directory of whichever state `read_state` would read.
fn current_snapshot_directory(paths: &VaultPaths, profile: &str) -> Result<PathBuf, AppError> {
    let path = state_path(paths, profile)?;
    if KeyedStateStore::open_read_only(&path)?.is_some() {
        return Ok(snapshot_directory(&path));
    }
    Ok(snapshot_directory(&legacy_state_path(paths, profile)?))
}

/// A mapping's diff3 base: the in-memory content when this run produced it,
/// otherwise its content-addressed snapshot, verified against the recorded
/// hash. Only conflicted documents that need a merge read their base.
fn mapping_base_content<'a>(
    paths: &VaultPaths,
    profile: &str,
    mapping: &'a OutlinePullMapping,
) -> Result<std::borrow::Cow<'a, str>, AppError> {
    if !mapping.base_content.is_empty() {
        return Ok(std::borrow::Cow::Borrowed(&mapping.base_content));
    }
    let directory = current_snapshot_directory(paths, profile)?;
    let snapshot = snapshot_path(&directory, &mapping.last_remote_content_hash)?;
    let content = fs::read_to_string(snapshot).map_err(|_| {
        AppError::operation(
            "Outline pull state is missing a required base snapshot (state seeded from shared bindings has none until this device pulls the document); keep the local note or overwrite it instead",
        )
    })?;
    if content_hash(&content) != mapping.last_remote_content_hash {
        return Err(AppError::operation(
            "Outline pull base snapshot does not match its recorded hash",
        ));
    }
    Ok(std::borrow::Cow::Owned(content))
}

fn parse_legacy_state(path: &Path) -> Result<OutlinePullState, AppError> {
    let bytes = fs::read(path).map_err(AppError::operation)?;
    serde_json::from_slice(&bytes)
        .map_err(|_| AppError::operation("Outline pull state contains malformed JSON"))
}

fn load_from_store(store: &KeyedStateStore) -> Result<OutlinePullState, AppError> {
    let incomplete_operation = store
        .meta::<StoredJournalHeader>("incomplete_operation")?
        .map(|header| -> Result<_, AppError> {
            Ok(OutlinePullOperationJournal {
                operation_id: header.operation_id,
                pending_actions: store.load_set(PENDING_ACTIONS)?,
                completed_actions: header.completed_actions,
            })
        })
        .transpose()?;
    Ok(OutlinePullState {
        version: required_meta(store, "version")?,
        profile: required_meta(store, "profile")?,
        collection_id: required_meta(store, "collection_id")?,
        destination: required_meta(store, "destination")?,
        connector_identity: store.meta("connector_identity")?.flatten(),
        documents: store.load_map(DOCUMENTS)?,
        incomplete_operation,
        last_completed_operation_id: store.meta("last_completed_operation_id")?.flatten(),
    })
}

fn required_meta<T: serde::de::DeserializeOwned>(
    store: &KeyedStateStore,
    key: &str,
) -> Result<T, AppError> {
    store
        .meta(key)?
        .ok_or_else(|| AppError::operation(format!("Outline pull state is missing `{key}`")))
}

fn load_state(
    paths: &VaultPaths,
    profile: &str,
    collection_id: &str,
    destination: &str,
    connector_identity: Option<&str>,
) -> Result<OutlinePullState, AppError> {
    let Some(state) = read_state(paths, profile)? else {
        return Ok(OutlinePullState::empty(
            profile,
            collection_id,
            destination,
            connector_identity,
        ));
    };
    state.validate(profile, collection_id, destination, connector_identity)?;
    Ok(state)
}

/// Loads durable pull bindings for an explicit, fail-closed publisher adoption.
/// Render route `pull_properties` as a frontmatter block, or `None` when
/// there are none.
pub fn render_pull_properties(
    properties: &BTreeMap<String, serde_json::Value>,
) -> Result<Option<String>, AppError> {
    if properties.is_empty() {
        return Ok(None);
    }
    let yaml = vulcan_core::frontmatter_yaml::to_string(properties).map_err(AppError::operation)?;
    Ok(Some(format!(
        "---\n{}---\n",
        yaml.trim_start_matches("---\n")
    )))
}

/// The frontmatter block at the start of `content`, with its delimiter
/// lines and the closing line's newline.
fn frontmatter_block(content: &str) -> Option<&str> {
    let rest = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("---\r\n"))?;
    let mut offset = content.len() - rest.len();
    for line in rest.split_inclusive('\n') {
        offset += line.len();
        if matches!(line.trim_end_matches(['\r', '\n']), "---" | "...") {
            return Some(&content[..offset]);
        }
    }
    None
}

/// Outline documents carry no frontmatter, so a pulled note keeps the
/// frontmatter it has locally (tags, audience, other properties), and a
/// note pulled for the first time gets the configured defaults.
fn with_local_frontmatter(desired: String, local: Option<&str>, defaults: Option<&str>) -> String {
    if frontmatter_block(&desired).is_some() {
        return desired;
    }
    let block = match local {
        Some(local) => frontmatter_block(local),
        None => defaults,
    };
    match block {
        Some(block) => {
            let separator = if block.ends_with('\n') { "" } else { "\n" };
            format!("{block}{separator}{desired}")
        }
        None => desired,
    }
}

/// Parse an adoption map: remote Outline document IDs to the vault paths
/// their pulled notes have now, for notes moved after the pull. Accepts a
/// JSON object (`{"<remote-id>": "<path>"}`) or lines of
/// `<remote-id><TAB or spaces><path>`; blank lines and `#` comments are
/// ignored.
pub fn parse_outline_adoption_map(source: &str) -> Result<BTreeMap<String, String>, AppError> {
    let trimmed = source.trim_start();
    let raw = if trimmed.starts_with('{') {
        serde_json::from_str::<BTreeMap<String, String>>(trimmed).map_err(|error| {
            AppError::operation(format!(
                "adoption map is not a JSON object of strings: {error}"
            ))
        })?
    } else {
        let mut map = BTreeMap::new();
        for (index, line) in source.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((remote_id, path)) = line.split_once(['\t', ' ']) else {
                return Err(AppError::operation(format!(
                    "adoption map line {}: expected `<remote-id> <path>`",
                    index + 1
                )));
            };
            if map
                .insert(remote_id.trim().to_string(), path.trim().to_string())
                .is_some()
            {
                return Err(AppError::operation(format!(
                    "adoption map line {}: remote document `{}` is listed twice",
                    index + 1,
                    remote_id.trim()
                )));
            }
        }
        map
    };
    let mut map = BTreeMap::new();
    let mut seen_paths = BTreeMap::new();
    for (remote_id, path) in raw {
        let normalized = path.trim().trim_start_matches("./").replace('\\', "/");
        if normalized.is_empty()
            || normalized.starts_with('/')
            || normalized.split('/').any(|part| part == "..")
        {
            return Err(AppError::operation(format!(
                "adoption map: `{path}` for remote document `{remote_id}` is not a vault-relative path"
            )));
        }
        if let Some(other) = seen_paths.insert(normalized.clone(), remote_id.clone()) {
            return Err(AppError::operation(format!(
                "adoption map: `{normalized}` is mapped from both `{other}` and `{remote_id}`"
            )));
        }
        map.insert(remote_id, normalized);
    }
    Ok(map)
}

/// Point pulled bindings at the paths `map` gives for their remote
/// documents. Every mapped remote document must be one of the bindings, so
/// a typo or a document from another collection fails instead of being
/// ignored.
pub fn remap_outline_pulled_bindings(
    mut bindings: Vec<OutlinePulledBinding>,
    map: &BTreeMap<String, String>,
) -> Result<Vec<OutlinePulledBinding>, AppError> {
    let known = bindings
        .iter()
        .map(|binding| binding.remote_document_id.clone())
        .collect::<BTreeSet<_>>();
    if let Some(unknown) = map.keys().find(|remote_id| !known.contains(*remote_id)) {
        return Err(AppError::operation(format!(
            "adoption map names remote document `{unknown}`, which the pull state does not bind"
        )));
    }
    for binding in &mut bindings {
        if let Some(path) = map.get(&binding.remote_document_id) {
            binding.local_path.clone_from(path);
        }
    }
    Ok(bindings)
}

/// The vault paths a pull profile or route has materialized, with their
/// remote document IDs, when its state belongs to `collection_id`. Empty
/// when it has no state.
pub fn load_outline_pulled_paths(
    paths: &VaultPaths,
    profile: &str,
    collection_id: &str,
) -> Result<BTreeMap<String, String>, AppError> {
    let Some(state) = read_state(paths, profile)? else {
        // Another device runs the route; its committed bindings still say
        // which notes it pulled.
        return shared_bindings::shared_pulled_paths(paths, profile, collection_id);
    };
    let destination = state.destination.clone();
    state.validate(profile, collection_id, &destination, None)?;
    Ok(state
        .documents
        .into_iter()
        .map(|(remote_document_id, mapping)| (mapping.local_path, remote_document_id))
        .collect())
}

pub fn load_outline_pulled_bindings(
    paths: &VaultPaths,
    profile: &str,
    collection_id: &str,
) -> Result<Vec<OutlinePulledBinding>, AppError> {
    let Some(state) = read_state(paths, profile)? else {
        return Ok(Vec::new());
    };
    let destination = state.destination.clone();
    state.validate(profile, collection_id, &destination, None)?;
    state
        .documents
        .into_iter()
        .map(|(remote_document_id, mapping)| {
            let last_remote_source_hash = mapping.last_remote_source_hash.ok_or_else(|| {
                AppError::operation(format!(
                    "pulled Outline document `{remote_document_id}` predates adoption-safe remote baselines; pull it again before adoption"
                ))
            })?;
            Ok(OutlinePulledBinding {
                local_path: mapping.local_path,
                remote_document_id,
                last_remote_source_hash,
                last_remote_title: mapping.last_remote_title,
                last_remote_parent_id: mapping.last_remote_parent_id,
                attachments: mapping
                    .attachments
                    .into_iter()
                    .map(|(remote_url, attachment)| OutlinePulledAttachmentBinding {
                        local_path: attachment.local_path,
                        remote_url,
                        content_hash: attachment.content_hash,
                    })
                    .collect(),
            })
        })
        .collect()
}

struct StateLock {
    _lock: crate::state_lock::StateLock,
    state_path: PathBuf,
    store: KeyedStateStore,
}

impl StateLock {
    fn acquire(paths: &VaultPaths, profile: &str) -> Result<Self, AppError> {
        let state_path = state_path(paths, profile)?;
        let directory = state_path.parent().expect("state path has a parent");
        fs::create_dir_all(directory).map_err(AppError::operation)?;
        let lock = crate::state_lock::StateLock::acquire(
            &directory.join(format!("{profile}.lock")),
            || "Outline pull state is locked by another process".to_string(),
        )?;
        let mut store = KeyedStateStore::open(&state_path)?;
        if !store.is_initialized()? {
            crate::device_state::migrate_flat_directory(
                paths,
                Path::new("integrations/outline-pull/sources"),
            )?;
            let legacy = legacy_state_relative_path(profile);
            crate::device_state::migrate_file(paths, &legacy)?;
            migrate_legacy_state(
                &crate::device_state::path(paths, &legacy)?,
                &state_path,
                &mut store,
            )?;
        }
        Ok(Self {
            _lock: lock,
            state_path,
            store,
        })
    }

    /// Persists the documents and journal entries changed since the last save
    /// in one transaction, after writing their content snapshots.
    fn save(&mut self, state: &mut OutlinePullState) -> Result<(), AppError> {
        persist_state(
            &mut self.store,
            &snapshot_directory(&self.state_path),
            state,
        )
    }
}

/// Imports a JSON pull state into the keyed store, then keeps the file as a
/// `.json.migrated` backup. A failed import leaves the JSON file authoritative.
fn migrate_legacy_state(
    legacy_path: &Path,
    state_path: &Path,
    store: &mut KeyedStateStore,
) -> Result<(), AppError> {
    if !legacy_path.is_file() {
        return Ok(());
    }
    let mut state = parse_legacy_state(legacy_path)?;
    let directory = snapshot_directory(state_path);
    let destination = state.destination.clone();
    state.validate(
        &state.profile.clone(),
        &state.collection_id.clone(),
        &destination,
        None,
    )?;
    persist_state(store, &directory, &mut state)?;
    fs::rename(legacy_path, legacy_path.with_extension("json.migrated"))
        .map_err(AppError::operation)
}

fn persist_state(
    store: &mut KeyedStateStore,
    snapshot_directory: &Path,
    state: &mut OutlinePullState,
) -> Result<(), AppError> {
    let changed = if state.documents.is_replaced() {
        state.documents.keys().collect::<Vec<_>>()
    } else {
        state.documents.dirty_keys().iter().collect()
    };
    // Snapshots are content-addressed, so writing them before the rows keeps
    // every committed row backed by its content.
    for key in changed {
        let Some(mapping) = state.documents.get(key) else {
            continue;
        };
        if let Some(source) = &mapping.last_remote_source {
            let hash = mapping
                .last_remote_source_hash
                .as_deref()
                .ok_or_else(|| AppError::operation("remote source snapshot omitted its hash"))?;
            write_content_snapshot(snapshot_directory, hash, source)?;
        }
        if mapping.base_content.is_empty() {
            // Every committed row must stay backed by its diff3 base.
            if !snapshot_path(snapshot_directory, &mapping.last_remote_content_hash)?.is_file() {
                return Err(AppError::operation(
                    "Outline pull state is missing a required base snapshot",
                ));
            }
        } else {
            write_content_snapshot(
                snapshot_directory,
                &mapping.last_remote_content_hash,
                &mapping.base_content,
            )?;
        }
    }
    store.write(|writer| {
        writer.set_meta("version", &state.version)?;
        writer.set_meta("profile", &state.profile)?;
        writer.set_meta("collection_id", &state.collection_id)?;
        writer.set_meta("destination", &state.destination)?;
        writer.set_meta("connector_identity", &state.connector_identity)?;
        writer.set_meta(
            "last_completed_operation_id",
            &state.last_completed_operation_id,
        )?;
        if let Some(journal) = &state.incomplete_operation {
            writer.set_meta(
                "incomplete_operation",
                &StoredJournalHeader {
                    operation_id: journal.operation_id.clone(),
                    completed_actions: journal.completed_actions,
                },
            )?;
            writer.write_dirty(
                PENDING_ACTIONS,
                journal.pending_actions.tracked(),
                |()| Vec::new(),
                "Outline pull journal contains a duplicate action",
            )?;
        } else {
            writer.delete_meta("incomplete_operation")?;
            writer.clear_namespace(PENDING_ACTIONS)?;
        }
        writer.write_dirty_as(
            DOCUMENTS,
            &state.documents,
            |mapping| serde_json::to_string(&stored_mapping(mapping)),
            local_path_claims,
            DUPLICATE_LOCAL_PATH,
        )?;
        writer.mark_initialized()
    })?;
    state.documents.mark_persisted();
    if let Some(journal) = state.incomplete_operation.as_mut() {
        journal.pending_actions.mark_persisted();
    }
    Ok(())
}

/// The row form of a mapping: content lives in snapshot files, not rows.
fn stored_mapping(mapping: &OutlinePullMapping) -> OutlinePullMapping {
    OutlinePullMapping {
        local_path: mapping.local_path.clone(),
        last_remote_content_hash: mapping.last_remote_content_hash.clone(),
        last_remote_source_hash: mapping.last_remote_source_hash.clone(),
        last_remote_source: None,
        last_remote_revision: mapping.last_remote_revision,
        last_remote_updated_at: mapping.last_remote_updated_at.clone(),
        last_remote_title: mapping.last_remote_title.clone(),
        last_remote_parent_id: mapping.last_remote_parent_id.clone(),
        last_materialized_local_hash: mapping.last_materialized_local_hash.clone(),
        base_content: String::new(),
        attachments: mapping.attachments.clone(),
    }
}

/// Portable local paths a mapping occupies, which must be unique across the
/// documents and attachments of one pull profile.
fn local_path_claims(mapping: &OutlinePullMapping) -> Vec<String> {
    std::iter::once(&mapping.local_path)
        .chain(
            mapping
                .attachments
                .values()
                .map(|attachment| &attachment.local_path),
        )
        .map(|path| portable_path_key(path))
        .collect()
}

fn snapshot_path(directory: &Path, hash: &str) -> Result<PathBuf, AppError> {
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(AppError::operation(
            "Outline pull state contains an invalid snapshot hash",
        ));
    }
    Ok(directory.join(format!("{hash}.md")))
}

fn write_content_snapshot(directory: &Path, hash: &str, content: &str) -> Result<(), AppError> {
    let path = snapshot_path(directory, hash)?;
    let created = vulcan_core::durable::create_new(
        &path,
        content.as_bytes(),
        vulcan_core::durable::Durability::Full,
    )
    .map_err(AppError::operation)?;
    // Snapshots are content-addressed: an existing one must hold these bytes.
    if !created {
        let existing = fs::read(&path).map_err(AppError::operation)?;
        if bytes_hash(&existing) != hash {
            return Err(AppError::operation(
                "Outline pull content snapshot hash mismatch",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::publish::outline::{OutlineDownloadedAttachment, OutlineRemoteAttachment};
    use std::cell::Cell;
    use tempfile::tempdir;
    use vulcan_core::initialize_vulcan_dir;

    #[test]
    fn adoption_maps_parse_json_and_lines_and_rebind_moved_notes() {
        let json = parse_outline_adoption_map(r#"{"a1": "./Worlds/Town.md"}"#).expect("json map");
        assert_eq!(json.get("a1").map(String::as_str), Some("Worlds/Town.md"));
        let lines = parse_outline_adoption_map(
            "# remote id, current path\na1\tWorlds/Town.md\n\nb2 Worlds/Old Mill.md\n",
        )
        .expect("line map");
        assert_eq!(
            lines.get("b2").map(String::as_str),
            Some("Worlds/Old Mill.md")
        );
        assert!(parse_outline_adoption_map("a1 ../outside.md").is_err());
        assert!(parse_outline_adoption_map("a1 A.md\nb2 A.md").is_err());
        assert!(parse_outline_adoption_map("a1 A.md\na1 B.md").is_err());

        let binding = |remote: &str, path: &str| OutlinePulledBinding {
            local_path: path.to_string(),
            remote_document_id: remote.to_string(),
            last_remote_source_hash: "hash".to_string(),
            last_remote_title: "Title".to_string(),
            last_remote_parent_id: None,
            attachments: Vec::new(),
        };
        let bindings = vec![
            binding("a1", "_inbox/outline/Town.md"),
            binding("c3", "_inbox/outline/Keep.md"),
        ];
        let remapped = remap_outline_pulled_bindings(bindings.clone(), &lines_without_b2(&lines))
            .expect("remap");
        assert_eq!(remapped[0].local_path, "Worlds/Town.md");
        assert_eq!(remapped[1].local_path, "_inbox/outline/Keep.md");
        let error = remap_outline_pulled_bindings(bindings, &lines).expect_err("unknown id");
        assert!(error.to_string().contains("`b2`"), "{error}");
    }

    fn lines_without_b2(map: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        map.iter()
            .filter(|(remote, _)| remote.as_str() != "b2")
            .map(|(remote, path)| (remote.clone(), path.clone()))
            .collect()
    }

    #[test]
    fn managed_paths_accept_markdown_in_any_letter_case() {
        assert!(validate_managed_path("Wiki", "Wiki/Page.md").is_ok());
        assert!(validate_managed_path("Wiki", "Wiki/Page.MD").is_ok());
        assert!(validate_managed_path("Wiki", "Wiki/page.txt").is_err());
        assert!(validate_managed_path("Wiki", "Other/Page.md").is_err());
    }

    pub(crate) struct MockApi {
        documents: Vec<OutlineRemoteDocument>,
        second_documents: Option<Vec<OutlineRemoteDocument>>,
        list_count: Cell<usize>,
        download_count: Cell<usize>,
    }

    impl OutlineApi for MockApi {
        fn list_collection_documents(
            &self,
            _collection_id: &str,
        ) -> Result<Vec<OutlineRemoteDocument>, AppError> {
            let count = self.list_count.get();
            self.list_count.set(count + 1);
            Ok(if count > 0 {
                self.second_documents
                    .clone()
                    .unwrap_or_else(|| self.documents.clone())
            } else {
                self.documents.clone()
            })
        }

        fn document_info(&self, id: &str) -> Result<OutlineRemoteDocument, AppError> {
            self.documents
                .iter()
                .find(|document| document.id == id)
                .cloned()
                .ok_or_else(|| AppError::operation("missing mock document"))
        }

        fn create_document(
            &self,
            _id: &str,
            _collection_id: &str,
            _parent_document_id: Option<&str>,
            _title: &str,
            _text: &str,
        ) -> Result<OutlineRemoteDocument, AppError> {
            unreachable!()
        }

        fn update_document(
            &self,
            _id: &str,
            _title: &str,
            _text: &str,
        ) -> Result<OutlineRemoteDocument, AppError> {
            unreachable!()
        }

        fn move_document(
            &self,
            _id: &str,
            _collection_id: &str,
            _parent_document_id: Option<&str>,
        ) -> Result<OutlineRemoteDocument, AppError> {
            unreachable!()
        }

        fn archive_document(&self, _id: &str) -> Result<OutlineRemoteDocument, AppError> {
            unreachable!()
        }

        fn upload_attachment(
            &self,
            _document_id: &str,
            _name: &str,
            _content_type: &str,
            _bytes: &[u8],
        ) -> Result<OutlineRemoteAttachment, AppError> {
            unreachable!()
        }

        fn download_attachment(
            &self,
            _url: &str,
            max_bytes: usize,
        ) -> Result<OutlineDownloadedAttachment, AppError> {
            let bytes = b"downloaded image".to_vec();
            assert!(bytes.len() <= max_bytes);
            self.download_count.set(self.download_count.get() + 1);
            Ok(OutlineDownloadedAttachment {
                bytes,
                content_type: Some("image/png".to_string()),
            })
        }
    }

    pub(crate) fn api(documents: Vec<OutlineRemoteDocument>) -> MockApi {
        MockApi {
            documents,
            second_documents: None,
            list_count: Cell::new(0),
            download_count: Cell::new(0),
        }
    }

    pub(crate) fn document(
        id: &str,
        title: &str,
        text: &str,
        parent: Option<&str>,
    ) -> OutlineRemoteDocument {
        OutlineRemoteDocument {
            id: id.to_string(),
            title: title.to_string(),
            text: text.to_string(),
            collection_id: "collection".to_string(),
            parent_document_id: parent.map(str::to_string),
            archived_at: None,
            deleted_at: None,
            revision: None,
            updated_at: None,
        }
    }

    fn stored_pull_mapping(local_path: &str, base: &str) -> OutlinePullMapping {
        OutlinePullMapping {
            local_path: local_path.to_string(),
            last_remote_content_hash: content_hash(base),
            last_remote_source_hash: None,
            last_remote_source: None,
            last_remote_revision: None,
            last_remote_updated_at: None,
            last_remote_title: "Title".to_string(),
            last_remote_parent_id: None,
            last_materialized_local_hash: content_hash(base),
            base_content: base.to_string(),
            attachments: BTreeMap::new(),
        }
    }

    #[test]
    fn pull_state_saves_touch_only_changed_documents() {
        let temp = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temp.path());
        let mut lock = StateLock::acquire(&paths, "wiki").unwrap();
        let mut state = OutlinePullState::empty("wiki", "collection", "Imported", None);
        for index in 0..20 {
            state.documents.insert(
                format!("doc-{index}"),
                stored_pull_mapping(
                    &format!("Imported/Note {index}.md"),
                    &format!("base {index}\n"),
                ),
            );
        }
        lock.save(&mut state).unwrap();

        // Corrupt another document's snapshot. Neither saving a changed document
        // nor loading the state may read it; reading that base detects it.
        let sources = snapshot_directory(&state_path(&paths, "wiki").unwrap());
        let untouched = snapshot_path(&sources, &content_hash("base 7\n")).unwrap();
        fs::write(&untouched, "damaged\n").unwrap();
        let changed = state.documents.get_mut("doc-3").unwrap();
        changed.base_content = "updated base\n".to_string();
        changed.last_remote_content_hash = content_hash("updated base\n");
        lock.save(&mut state).unwrap();
        state.documents.remove("doc-4");
        lock.save(&mut state).unwrap();
        drop(lock);

        let reloaded = load_state(&paths, "wiki", "collection", "Imported", None).unwrap();
        assert_eq!(reloaded.documents.len(), 19);
        assert!(reloaded
            .documents
            .values()
            .all(|mapping| mapping.base_content.is_empty()));
        assert_eq!(
            mapping_base_content(&paths, "wiki", &reloaded.documents["doc-3"]).unwrap(),
            "updated base\n"
        );
        let damaged =
            mapping_base_content(&paths, "wiki", &reloaded.documents["doc-7"]).unwrap_err();
        assert!(damaged.to_string().contains("recorded hash"), "{damaged}");
        assert!(!reloaded.documents.contains_key("doc-4"));
        fs::write(&untouched, "base 7\n").unwrap();

        let mut lock = StateLock::acquire(&paths, "wiki").unwrap();
        let mut state = reloaded;
        state.documents.insert(
            "intruder".to_string(),
            stored_pull_mapping("Imported/Note 1.md", "other\n"),
        );
        let error = lock.save(&mut state).unwrap_err();
        assert!(error.to_string().contains("same local path"), "{error}");
    }

    #[test]
    fn pull_state_loads_without_content_and_keeps_rows_backed_by_snapshots() {
        let temp = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temp.path());
        let mut lock = StateLock::acquire(&paths, "wiki").unwrap();
        let mut state = OutlinePullState::empty("wiki", "collection", "Imported", None);
        state.documents.insert(
            "home".to_string(),
            stored_pull_mapping("Imported/Home.md", "base\n"),
        );
        lock.save(&mut state).unwrap();
        let sources = snapshot_directory(&state_path(&paths, "wiki").unwrap());
        fs::remove_dir_all(&sources).unwrap();

        let mut reloaded = load_state(&paths, "wiki", "collection", "Imported", None)
            .expect("loading reads no content");
        assert!(
            mapping_base_content(&paths, "wiki", &reloaded.documents["home"])
                .unwrap_err()
                .to_string()
                .contains("missing a required base snapshot")
        );
        reloaded
            .documents
            .get_mut("home")
            .unwrap()
            .last_remote_title = "Renamed".to_string();
        let error = lock.save(&mut reloaded).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("missing a required base snapshot"),
            "a changed row must stay backed by its base: {error}"
        );
    }

    #[test]
    fn rebuilt_pull_journal_replaces_its_stored_pending_actions() {
        let temp = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temp.path());
        let mut lock = StateLock::acquire(&paths, "wiki").unwrap();
        let mut state = OutlinePullState::empty("wiki", "collection", "Imported", None);
        state.incomplete_operation = Some(OutlinePullOperationJournal {
            operation_id: "operation".to_string(),
            pending_actions: ["a".to_string(), "b".to_string()].into_iter().collect(),
            completed_actions: 0,
        });
        lock.save(&mut state).unwrap();
        let journal = state.incomplete_operation.as_mut().unwrap();
        assert!(journal.pending_actions.remove("a"));
        journal.completed_actions += 1;
        lock.save(&mut state).unwrap();
        let reloaded = load_state(&paths, "wiki", "collection", "Imported", None).unwrap();
        let pending = |state: &OutlinePullState| {
            state
                .incomplete_operation
                .as_ref()
                .map(|journal| journal.pending_actions.iter().cloned().collect::<Vec<_>>())
        };
        assert_eq!(pending(&reloaded), Some(vec!["b".to_string()]));

        // A resumed run rebuilds the journal under the same operation ID.
        state.incomplete_operation = Some(OutlinePullOperationJournal {
            operation_id: "operation".to_string(),
            pending_actions: ["c".to_string()].into_iter().collect(),
            completed_actions: 1,
        });
        lock.save(&mut state).unwrap();
        let reloaded = load_state(&paths, "wiki", "collection", "Imported", None).unwrap();
        assert_eq!(pending(&reloaded), Some(vec!["c".to_string()]));

        state.incomplete_operation = None;
        state.last_completed_operation_id = Some("operation".to_string());
        lock.save(&mut state).unwrap();
        let reloaded = load_state(&paths, "wiki", "collection", "Imported", None).unwrap();
        assert!(reloaded.incomplete_operation.is_none());
        assert_eq!(
            reloaded.last_completed_operation_id.as_deref(),
            Some("operation")
        );
    }

    #[test]
    fn legacy_json_pull_state_is_migrated_with_its_snapshots() {
        let temp = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temp.path());
        let legacy =
            crate::device_state::path(&paths, &legacy_state_relative_path("wiki")).unwrap();
        let sources = snapshot_directory(&legacy);
        let mut legacy_state = OutlinePullState::empty("wiki", "collection", "Imported", None);
        legacy_state.documents.insert(
            "home".to_string(),
            stored_pull_mapping("Imported/Home.md", "legacy base\n"),
        );
        write_content_snapshot(&sources, &content_hash("legacy base\n"), "legacy base\n").unwrap();
        let mut stored = legacy_state.clone();
        stored.documents = stored
            .documents
            .iter()
            .map(|(key, mapping)| (key.clone(), stored_mapping(mapping)))
            .collect();
        fs::write(&legacy, serde_json::to_vec_pretty(&stored).unwrap()).unwrap();
        assert_eq!(
            load_state(&paths, "wiki", "collection", "Imported", None).unwrap(),
            stored
        );

        let loaded = load_state(&paths, "wiki", "collection", "Imported", None).unwrap();
        assert_eq!(
            mapping_base_content(&paths, "wiki", &loaded.documents["home"]).unwrap(),
            "legacy base\n"
        );

        drop(StateLock::acquire(&paths, "wiki").unwrap());
        assert!(!legacy.exists());
        assert!(legacy.with_extension("json.migrated").is_file());
        assert_eq!(
            load_state(&paths, "wiki", "collection", "Imported", None).unwrap(),
            stored
        );
    }

    #[test]
    fn pull_materializes_hierarchy_reverse_markdown_and_links_idempotently() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let api = api(vec![
            document(
                "parent",
                "THE ÒRÌSHÀ",
                ":::warning\nCareful\n:::\n\n[Yemoja](/doc/child)",
                None,
            ),
            document("child", "Yemoja", "# Water\n", Some("parent")),
        ]);

        let first = pull_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("initial pull");
        assert!(first.applied);
        assert_eq!(first.created, 2);
        assert!(first.remote_capabilities.snapshot_relisted);
        assert_eq!(
            first.remote_capabilities.revision_metadata,
            OutlinePullMetadataCoverage::Absent
        );
        let parent =
            fs::read_to_string(temp.path().join("Imported/THE ÒRÌSHÀ.md")).expect("parent note");
        assert!(parent.contains("> [!warning]"));
        assert!(parent.contains("[[Imported/THE ÒRÌSHÀ/Yemoja]]"));
        assert!(temp.path().join("Imported/THE ÒRÌSHÀ/Yemoja.md").is_file());
        let bindings = load_outline_pulled_bindings(&paths, "wiki", "collection")
            .expect("durable pulled bindings");
        assert_eq!(bindings.len(), 2);
        assert!(bindings.iter().any(|binding| {
            binding.remote_document_id == "child"
                && binding.local_path == "Imported/THE ÒRÌSHÀ/Yemoja.md"
        }));

        let second = pull_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("idempotent pull");
        assert!(second.applied);
        assert_eq!(second.unchanged, 2);
    }

    fn copy_tree(from: &Path, to: &Path) {
        fs::create_dir_all(to).expect("create directory");
        for entry in fs::read_dir(from).expect("read directory") {
            let entry = entry.expect("directory entry");
            let target = to.join(entry.file_name());
            if entry.file_type().expect("file type").is_dir() {
                copy_tree(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), target).expect("copy file");
            }
        }
    }

    #[test]
    fn shared_pull_bindings_let_another_device_continue_the_route() {
        let options = OutlinePullOptions {
            shared_bindings: true,
            ..OutlinePullOptions::default()
        };
        let run =
            |paths: &VaultPaths, api: &MockApi, dry_run, policy: &OutlinePullConflictPolicy| {
                pull_outline_with_options_progress_and_write_authorizer(
                    paths,
                    api,
                    "logs",
                    "collection",
                    "Logs",
                    dry_run,
                    policy,
                    &options,
                    &|_| Ok(()),
                    &mut |_| {},
                    &|| false,
                )
                .expect("pull")
            };
        let documents = vec![
            document("parent", "Sessions", "[First](/doc/child)", None),
            document("child", "First", "Notes\n", Some("parent")),
        ];
        let owner = tempdir().expect("owner vault");
        let owner_paths = VaultPaths::new(owner.path());
        initialize_vulcan_dir(&owner_paths).expect("initialize owner vault");
        let first = run(
            &owner_paths,
            &api(documents.clone()),
            false,
            &OutlinePullConflictPolicy::abort(),
        );
        assert_eq!(first.created, 2);
        let shared = first.shared_bindings.expect("shared bindings report");
        assert!(shared.written);
        assert_eq!(shared.path, ".vulcan/bindings/outline-pull/logs.json");
        let text = fs::read_to_string(owner.path().join(&shared.path)).expect("bindings file");
        assert!(text.contains("\"remote_document_id\": \"child\""), "{text}");
        assert!(!text.contains("Notes"), "no document bodies: {text}");
        // Pulling again changes nothing, so the file is not rewritten.
        let again = run(
            &owner_paths,
            &api(documents.clone()),
            false,
            &OutlinePullConflictPolicy::abort(),
        );
        assert!(!again.shared_bindings.expect("report").written);

        // A clone gets the notes and the bindings through Git, not the state.
        let clone = tempdir().expect("clone vault");
        let clone_paths = VaultPaths::new(clone.path());
        initialize_vulcan_dir(&clone_paths).expect("initialize clone vault");
        copy_tree(&owner.path().join("Logs"), &clone.path().join("Logs"));
        copy_tree(
            &owner.path().join(".vulcan/bindings"),
            &clone.path().join(".vulcan/bindings"),
        );
        let pulled = load_outline_pulled_paths(&clone_paths, "logs", "collection")
            .expect("pulled paths from bindings");
        assert_eq!(
            pulled.get("Logs/Sessions/First.md").map(String::as_str),
            Some("child")
        );

        let dry = run(
            &clone_paths,
            &api(documents.clone()),
            true,
            &OutlinePullConflictPolicy::abort(),
        );
        assert!(dry.shared_bindings.expect("report").loaded);
        assert_eq!((dry.created, dry.conflicts, dry.unchanged), (0, 0, 2));

        // Edits on both sides are still a conflict there, and without a
        // local base it says how to resolve instead of merging.
        fs::write(clone.path().join("Logs/Sessions/First.md"), "Local edit\n").expect("local edit");
        let changed = vec![
            documents[0].clone(),
            document("child", "First", "Remote edit\n", Some("parent")),
        ];
        let conflicted = run(
            &clone_paths,
            &api(changed.clone()),
            true,
            &OutlinePullConflictPolicy::abort(),
        );
        assert_eq!(conflicted.conflicts, 1);
        let error = pull_outline_with_options_progress_and_write_authorizer(
            &clone_paths,
            &api(changed),
            "logs",
            "collection",
            "Logs",
            true,
            &OutlinePullConflictPolicy::markers_all(),
            &options,
            &|_| Ok(()),
            &mut |_| {},
            &|| false,
        )
        .expect_err("no base to merge with");
        assert!(
            error.to_string().contains("seeded from shared bindings"),
            "{error}"
        );
    }

    #[test]
    fn pull_refuses_to_write_mdbase_records_until_the_destination_is_excluded() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        fs::write(temp.path().join("mdbase.yaml"), "spec_version: '0.3.0'\n").expect("collection");
        let api = api(vec![document("doc", "Home", "# Home\n", None)]);
        let pull = |dry_run| {
            pull_outline(
                &paths,
                &api,
                "wiki",
                "collection",
                "Imported",
                dry_run,
                &OutlinePullConflictPolicy::abort(),
            )
        };
        for dry_run in [true, false] {
            let error = pull(dry_run).expect_err("a record would be written");
            assert_eq!(error.code(), Some("mdbase_collection"), "{error}");
            assert!(error.to_string().contains("settings.exclude"), "{error}");
        }
        assert!(!temp.path().join("Imported").exists());

        fs::write(
            temp.path().join("mdbase.yaml"),
            "spec_version: '0.3.0'\nsettings:\n  exclude:\n  - Imported/**\n",
        )
        .expect("exclude the destination");
        assert!(pull(false).expect("excluded pull").applied);
        assert!(temp.path().join("Imported/Home.md").is_file());
    }

    #[test]
    fn exact_binding_adopts_and_unbinds_without_changing_either_document() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        fs::create_dir_all(temp.path().join("Players")).unwrap();
        fs::write(temp.path().join("Players/Yemoja.md"), "# Local Yemoja\n").unwrap();
        let api = api(vec![document(
            "remote-yemoja",
            "Yemoja",
            "# Remote\n",
            None,
        )]);

        let preview = adopt_outline_document_binding(
            &paths,
            &api,
            "wiki",
            "collection",
            "Players",
            "remote-yemoja",
            "Players/Yemoja.md",
            Some("https://outline.example"),
            true,
        )
        .expect("binding preview should succeed");
        assert!(!preview.applied);
        assert!(read_state(&paths, "wiki").unwrap().is_none());

        let adopted = adopt_outline_document_binding(
            &paths,
            &api,
            "wiki",
            "collection",
            "Players",
            "remote-yemoja",
            "Players/Yemoja.md",
            Some("https://outline.example"),
            false,
        )
        .expect("binding should be adopted");
        assert!(adopted.applied);
        assert_eq!(
            fs::read_to_string(temp.path().join("Players/Yemoja.md")).unwrap(),
            "# Local Yemoja\n"
        );
        let bindings = load_outline_pulled_bindings(&paths, "wiki", "collection").unwrap();
        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0].remote_document_id, "remote-yemoja");
        assert_eq!(bindings[0].local_path, "Players/Yemoja.md");

        let removed = remove_outline_document_binding(
            &paths,
            "wiki",
            "collection",
            "Players",
            "remote-yemoja",
            Some("https://outline.example"),
            false,
        )
        .expect("binding should be removed");
        assert!(removed.applied);
        assert!(load_outline_pulled_bindings(&paths, "wiki", "collection")
            .unwrap()
            .is_empty());
        assert!(temp.path().join("Players/Yemoja.md").is_file());
    }

    #[test]
    fn exact_path_override_routes_a_remote_document_to_an_existing_note() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        fs::create_dir_all(temp.path().join("Players")).unwrap();
        fs::write(temp.path().join("Players/Yemoja.md"), "# Existing\n").unwrap();
        let api = api(vec![document(
            "remote-yemoja",
            "Different title",
            "# Remote\n",
            None,
        )]);
        let options = OutlinePullOptions {
            scope: OutlinePullScope {
                root_document_ids: BTreeSet::from(["remote-yemoja".to_string()]),
                max_depth: Some(0),
                ..OutlinePullScope::default()
            },
            path_overrides: BTreeMap::from([(
                "remote-yemoja".to_string(),
                "Players/Yemoja.md".to_string(),
            )]),
            ..OutlinePullOptions::default()
        };

        let report = pull_outline_with_options_and_write_authorizer(
            &paths,
            &api,
            "wiki",
            "collection",
            "Players",
            true,
            &OutlinePullConflictPolicy::abort(),
            &options,
            &|_| Ok(()),
        )
        .expect("override should plan");
        assert_eq!(report.actions[0].local_path, "Players/Yemoja.md");
        assert_eq!(report.actions[0].kind, OutlinePullActionKind::Conflict);
    }

    #[test]
    fn pull_rejects_nonconforming_and_pre_apply_drifting_remote_snapshots() {
        let partial_metadata = vec![
            OutlineRemoteDocument {
                revision: Some(1),
                ..document("one", "One", "one", None)
            },
            document("two", "Two", "two", None),
        ];
        assert!(
            validate_remote_conformance(&partial_metadata, "collection", false)
                .unwrap_err()
                .to_string()
                .contains("inconsistent `revision`")
        );
        let cycle = vec![
            document("one", "One", "one", Some("two")),
            document("two", "Two", "two", Some("one")),
        ];
        assert!(validate_remote_conformance(&cycle, "collection", false)
            .unwrap_err()
            .to_string()
            .contains("cycle"));

        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let drifting = MockApi {
            documents: vec![document("home", "Home", "first\n", None)],
            second_documents: Some(vec![document("home", "Home", "second\n", None)]),
            list_count: Cell::new(0),
            download_count: Cell::new(0),
        };
        let error = pull_outline(
            &paths,
            &drifting,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect_err("drift between plan and apply must fail");
        assert!(error.to_string().contains("pre-apply conformance check"));
        assert!(!temp.path().join("Imported/Home.md").exists());
        assert!(read_state(&paths, "wiki").unwrap().is_none());
    }

    #[test]
    fn pull_materializes_referenced_attachments_and_repairs_missing_files() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let api = api(vec![document(
            "home",
            "Home",
            "![diagram.png](/api/attachments.redirect?id=asset)",
            None,
        )]);

        let first = pull_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("attachment pull");
        assert_eq!(first.attachments_planned, 1);
        assert_eq!(first.attachments_downloaded, 1);
        assert_eq!(api.download_count.get(), 1);
        let attachment_path = &first.actions[0].attachment_paths[0];
        assert_eq!(
            fs::read(temp.path().join(attachment_path)).unwrap(),
            b"downloaded image"
        );
        let note = fs::read_to_string(temp.path().join("Imported/Home.md")).unwrap();
        assert!(!note.contains("/api/attachments.redirect"));
        assert!(note.contains("![diagram.png](_attachments/"));

        let second = pull_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("idempotent attachment pull");
        assert_eq!(second.unchanged, 1);
        assert_eq!(second.attachments_downloaded, 0);
        assert_eq!(api.download_count.get(), 1);

        fs::remove_file(temp.path().join(attachment_path)).expect("remove attachment");
        let repaired = pull_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("repair attachment");
        assert_eq!(repaired.updated, 1);
        assert_eq!(repaired.attachments_downloaded, 1);
        assert_eq!(api.download_count.get(), 2);
    }

    #[test]
    fn pull_materializes_reference_style_and_parenthesized_attachment_links() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let api = api(vec![document(
            "home",
            "Home",
            "[diagram][asset]\n\n[asset]: </api/attachments.redirect?id=(asset)> \"diagram\"\n\n`![ignored](/api/attachments.redirect?id=ignored)`",
            None,
        )]);

        let report = pull_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("reference attachment pull");
        assert_eq!(report.attachments_planned, 1);
        assert_eq!(report.attachments_downloaded, 1);
        let note = fs::read_to_string(temp.path().join("Imported/Home.md")).unwrap();
        assert!(note.contains("[diagram][asset]"));
        assert!(note.contains("[asset]: <_attachments/"));
        assert!(note.contains("id=ignored"));
    }

    #[test]
    fn stale_managed_attachments_are_retained_or_recoverably_archived() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let with_attachment = api(vec![document(
            "home",
            "Home",
            "![diagram.png](/api/attachments.redirect?id=asset)",
            None,
        )]);
        let initial = pull_outline(
            &paths,
            &with_attachment,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("initial attachment pull");
        let attachment_path = initial.actions[0].attachment_paths[0].clone();
        let without_attachment = api(vec![document("home", "Home", "attachment removed\n", None)]);

        let retained = pull_outline(
            &paths,
            &without_attachment,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("retain stale attachment");
        assert_eq!(retained.stale_attachments, 1);
        assert!(temp.path().join(&attachment_path).is_file());
        let retained_state = load_state(&paths, "wiki", "collection", "Imported", None).unwrap();
        assert_eq!(retained_state.documents["home"].attachments.len(), 1);

        let archived = pull_outline_with_options_and_write_authorizer(
            &paths,
            &without_attachment,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
            &OutlinePullOptions {
                stale_attachment_policy: OutlinePullStaleAttachmentPolicy::Archive {
                    directory: "Archive/Outline Assets".to_string(),
                },
                ..OutlinePullOptions::default()
            },
            &|_| Ok(()),
        )
        .expect("archive stale attachment");
        assert_eq!(archived.archived_stale_attachments, 1);
        let archive_action = archived
            .actions
            .iter()
            .find(|action| action.kind == OutlinePullActionKind::ArchiveStaleAttachment)
            .unwrap();
        assert!(!temp.path().join(&attachment_path).exists());
        assert_eq!(
            fs::read(temp.path().join(&archive_action.local_path)).unwrap(),
            b"downloaded image"
        );
        let archived_state = load_state(&paths, "wiki", "collection", "Imported", None).unwrap();
        assert!(archived_state.documents["home"].attachments.is_empty());
    }

    #[test]
    fn stale_attachment_deletion_requires_an_exact_live_count() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let with_attachment = api(vec![document(
            "home",
            "Home",
            "![diagram.png](/api/attachments.redirect?id=asset)",
            None,
        )]);
        let initial = pull_outline(
            &paths,
            &with_attachment,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("initial attachment pull");
        let attachment_path = initial.actions[0].attachment_paths[0].clone();
        let without_attachment = api(vec![document("home", "Home", "removed\n", None)]);
        let options = OutlinePullOptions {
            stale_attachment_policy: OutlinePullStaleAttachmentPolicy::Delete,
            ..OutlinePullOptions::default()
        };
        assert!(pull_outline_with_options_and_write_authorizer(
            &paths,
            &without_attachment,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
            &options,
            &|_| Ok(()),
        )
        .is_err());
        assert!(temp.path().join(&attachment_path).is_file());

        let deleted = pull_outline_with_options_and_write_authorizer(
            &paths,
            &without_attachment,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
            &OutlinePullOptions {
                confirmed_stale_attachment_delete_count: Some(1),
                ..options
            },
            &|_| Ok(()),
        )
        .expect("confirmed stale attachment deletion");
        assert_eq!(deleted.deleted_stale_attachments, 1);
        assert!(!temp.path().join(&attachment_path).exists());
    }

    #[test]
    fn pull_can_apply_remote_hierarchy_changes_as_link_aware_moves() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let initial = api(vec![
            document("parent", "Parent", "parent\n", None),
            document("child", "Child", "child\n", Some("parent")),
        ]);
        pull_outline(
            &paths,
            &initial,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("initial pull");
        fs::write(
            temp.path().join("References.md"),
            "[[Imported/Parent/Child]]\n",
        )
        .expect("reference note");
        fs::write(
            temp.path().join("Imported/Parent.md"),
            "local parent edit\n",
        )
        .expect("local parent edit");
        crate::scan::refresh_cache_incrementally(&paths).expect("index reference note");

        let renamed = api(vec![
            document("parent", "Renamed", "parent\n", None),
            document("child", "Child", "child\n", Some("parent")),
        ]);
        let options = OutlinePullOptions {
            apply_remote_moves: true,
            ..OutlinePullOptions::default()
        };
        let plan = pull_outline_with_options_and_write_authorizer(
            &paths,
            &renamed,
            "wiki",
            "collection",
            "Imported",
            true,
            &OutlinePullConflictPolicy::abort(),
            &options,
            &|_| Ok(()),
        )
        .expect("move plan");
        assert_eq!(plan.moved, 2);
        assert!(plan
            .actions
            .iter()
            .any(|action| action.rewritten_local_paths == ["References.md"]));

        let applied = pull_outline_with_options_and_write_authorizer(
            &paths,
            &renamed,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
            &options,
            &|_| Ok(()),
        )
        .expect("apply remote moves");
        assert_eq!(applied.moved, 2);
        assert!(!temp.path().join("Imported/Parent.md").exists());
        assert!(!temp.path().join("Imported/Parent/Child.md").exists());
        assert!(temp.path().join("Imported/Renamed.md").is_file());
        assert!(temp.path().join("Imported/Renamed/Child.md").is_file());
        assert_eq!(
            fs::read_to_string(temp.path().join("Imported/Renamed.md")).unwrap(),
            "local parent edit\n"
        );
        let reference = fs::read_to_string(temp.path().join("References.md")).unwrap();
        assert!(
            reference.contains("Child"),
            "rewritten reference: {reference}"
        );
        assert!(!reference.contains("Parent/Child"));
    }

    #[test]
    fn missing_documents_can_be_archived_recoverably() {
        let archive_temp = tempdir().expect("archive temp dir");
        let archive_paths = VaultPaths::new(archive_temp.path());
        initialize_vulcan_dir(&archive_paths).expect("initialize archive vault");
        let initial = api(vec![document("home", "Home", "base\n", None)]);
        pull_outline(
            &archive_paths,
            &initial,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("initial archive pull");
        fs::write(archive_temp.path().join("Imported/Home.md"), "local edit\n")
            .expect("local edit");
        let missing = api(Vec::new());
        let archive_options = OutlinePullOptions {
            missing_policy: OutlinePullMissingPolicy::archive_all("Archive".to_string()),
            ..OutlinePullOptions::default()
        };
        let archived = pull_outline_with_options_and_write_authorizer(
            &archive_paths,
            &missing,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
            &archive_options,
            &|_| Ok(()),
        )
        .expect("archive missing document");
        assert_eq!(archived.archived_missing, 1);
        assert!(!archive_temp.path().join("Imported/Home.md").exists());
        let archive_path = &archived.actions[0].local_path;
        assert_eq!(
            fs::read_to_string(archive_temp.path().join(archive_path)).unwrap(),
            "local edit\n"
        );
        let rerun = pull_outline(
            &archive_paths,
            &missing,
            "wiki",
            "collection",
            "Imported",
            true,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("archived mapping is cleared");
        assert_eq!(rerun.remote_missing, 0);
    }

    #[test]
    fn missing_documents_require_exact_count_confirmation_before_delete() {
        let delete_temp = tempdir().expect("delete temp dir");
        let delete_paths = VaultPaths::new(delete_temp.path());
        initialize_vulcan_dir(&delete_paths).expect("initialize delete vault");
        let with_attachment = api(vec![document(
            "home",
            "Home",
            "![diagram.png](/api/attachments.redirect?id=asset)",
            None,
        )]);
        let pulled = pull_outline(
            &delete_paths,
            &with_attachment,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("initial delete pull");
        let attachment_path = pulled.actions[0].attachment_paths[0].clone();
        let missing = api(Vec::new());
        let unconfirmed = OutlinePullOptions {
            missing_policy: OutlinePullMissingPolicy::delete_all(),
            ..OutlinePullOptions::default()
        };
        assert!(pull_outline_with_options_and_write_authorizer(
            &delete_paths,
            &missing,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
            &unconfirmed,
            &|_| Ok(()),
        )
        .is_err());
        assert!(delete_temp.path().join("Imported/Home.md").is_file());

        let confirmed = OutlinePullOptions {
            missing_policy: OutlinePullMissingPolicy::delete_all(),
            confirmed_delete_count: Some(1),
            ..OutlinePullOptions::default()
        };
        let deleted = pull_outline_with_options_and_write_authorizer(
            &delete_paths,
            &missing,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
            &confirmed,
            &|_| Ok(()),
        )
        .expect("delete missing document");
        assert_eq!(deleted.deleted_missing, 1);
        assert!(!delete_temp.path().join("Imported/Home.md").exists());
        assert!(!delete_temp.path().join(attachment_path).exists());
    }

    #[test]
    fn pull_conflicts_support_overwrite_and_diff3_markers() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let initial = api(vec![document("home", "Home", "base\n", None)]);
        pull_outline(
            &paths,
            &initial,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("initial pull");
        fs::write(temp.path().join("Imported/Home.md"), "local edit\n").expect("local edit");
        let changed = api(vec![document("home", "Home", "remote edit\n", None)]);

        let conflict = pull_outline(
            &paths,
            &changed,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("conflict plan");
        assert!(!conflict.applied);
        assert_eq!(conflict.conflicts, 1);
        assert_eq!(
            fs::read_to_string(temp.path().join("Imported/Home.md")).unwrap(),
            "local edit\n"
        );

        let markers = pull_outline(
            &paths,
            &changed,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::markers_all(),
        )
        .expect("marker pull");
        assert!(markers.applied);
        assert_eq!(markers.conflict_markers_written, 1);
        let merged = fs::read_to_string(temp.path().join("Imported/Home.md")).unwrap();
        assert!(merged.contains("<<<<<<< LOCAL\nlocal edit"));
        assert!(merged.contains("||||||| BASE\nbase"));
        assert!(merged.contains("=======\nremote edit"));

        pull_outline(
            &paths,
            &changed,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::markers_all(),
        )
        .expect("repeat marker pull");
        let repeated = fs::read_to_string(temp.path().join("Imported/Home.md")).unwrap();
        assert_eq!(repeated.matches("<<<<<<< LOCAL").count(), 1);
        assert!(repeated.contains("<<<<<<< LOCAL\nlocal edit"));

        fs::write(temp.path().join("Imported/Home.md"), "remote edit\n").expect("resolve markers");
        let overwritten = pull_outline(
            &paths,
            &changed,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("adopt resolved local content");
        assert!(overwritten.applied);
        assert_eq!(
            fs::read_to_string(temp.path().join("Imported/Home.md")).unwrap(),
            "remote edit\n"
        );
    }

    #[test]
    fn conflict_lifecycle_reports_and_aborts_marker_files_locally() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        pull_outline(
            &paths,
            &api(vec![document("home", "Home", "base\n", None)]),
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("initial pull");
        fs::write(temp.path().join("Imported/Home.md"), "local edit\n").expect("local edit");
        pull_outline(
            &paths,
            &api(vec![document("home", "Home", "remote edit\n", None)]),
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::markers_all(),
        )
        .expect("marker pull");

        let status = outline_pull_conflict_status(&paths, "wiki", "collection", "Imported")
            .expect("conflict status");
        assert_eq!(status.found_conflict_files, 1);
        assert_eq!(status.files[0].marker_blocks, 1);
        assert!(status.incomplete_operation_id.is_none());

        let dry_run =
            abort_outline_pull_conflicts(&paths, "wiki", "collection", "Imported", true, &|_| {
                Ok(())
            })
            .expect("abort preview");
        assert_eq!(dry_run.found_conflict_files, 1);
        assert_eq!(dry_run.restored_local_files, 0);
        assert!(fs::read_to_string(temp.path().join("Imported/Home.md"))
            .unwrap()
            .contains("<<<<<<< LOCAL"));

        let aborted = abort_outline_pull_conflicts(
            &paths,
            "wiki",
            "collection",
            "Imported",
            false,
            &|path| {
                assert_eq!(path, "Imported/Home.md");
                Ok(())
            },
        )
        .expect("abort conflicts");
        assert_eq!(aborted.restored_local_files, 1);
        assert_eq!(
            fs::read_to_string(temp.path().join("Imported/Home.md")).unwrap(),
            "local edit\n"
        );
        assert_eq!(
            outline_pull_conflict_status(&paths, "wiki", "collection", "Imported")
                .unwrap()
                .found_conflict_files,
            0
        );
    }

    #[test]
    fn missing_managed_local_note_conflicts_and_can_be_restored() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let remote = api(vec![document("home", "Home", "remote body\n", None)]);
        pull_outline(
            &paths,
            &remote,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("initial pull");
        fs::remove_file(temp.path().join("Imported/Home.md")).expect("remove managed note");

        let conflict = pull_outline(
            &paths,
            &remote,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("missing note conflict");
        assert_eq!(conflict.conflicts, 1);
        assert!(!conflict.actions[0].conflict_markers_available);
        assert!(conflict.actions[0].reason.contains("missing"));

        let restored = pull_outline(
            &paths,
            &remote,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::overwrite_all(),
        )
        .expect("restore missing note");
        assert!(restored.applied);
        assert_eq!(
            fs::read_to_string(temp.path().join("Imported/Home.md")).unwrap(),
            "remote body\n"
        );
    }

    #[test]
    fn conflict_marker_policy_auto_merges_non_overlapping_line_edits() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        pull_outline(
            &paths,
            &api(vec![document(
                "home",
                "Home",
                "local line\nshared line\nremote line\n",
                None,
            )]),
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("initial pull");
        fs::write(
            temp.path().join("Imported/Home.md"),
            "local edit\nshared line\nremote line\n",
        )
        .expect("local edit");
        let remote = api(vec![document(
            "home",
            "Home",
            "local line\nshared line\nremote edit\n",
            None,
        )]);

        let merged = pull_outline(
            &paths,
            &remote,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::markers_all(),
        )
        .expect("automatic three-way merge");
        assert!(merged.applied);
        assert_eq!(merged.auto_merged, 1);
        assert_eq!(merged.conflict_markers_written, 0);
        assert_eq!(
            fs::read_to_string(temp.path().join("Imported/Home.md")).unwrap(),
            "local edit\nshared line\nremote edit\n"
        );

        let rerun = pull_outline(
            &paths,
            &remote,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("merged local result remains stable");
        assert_eq!(rerun.unchanged, 1);
    }

    #[test]
    fn merged_local_edits_survive_the_next_remote_change() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let note = temp.path().join("Imported/Home.md");
        let pull = |last: &str, policy: &OutlinePullConflictPolicy| {
            pull_outline(
                &paths,
                &api(vec![document(
                    "home",
                    "Home",
                    &format!("one\ntwo\n{last}\n"),
                    None,
                )]),
                "wiki",
                "collection",
                "Imported",
                false,
                policy,
            )
            .expect("pull")
        };
        let (abort, merge) = (
            OutlinePullConflictPolicy::abort(),
            OutlinePullConflictPolicy::markers_all(),
        );
        pull("three", &abort);
        fs::write(&note, "ONE\ntwo\nthree\n").expect("local edit");
        for last in ["THREE", "3"] {
            // A route that does not merge stops, the second time too.
            let stopped = pull(last, &abort);
            assert_eq!((stopped.conflicts, stopped.applied), (1, false), "{last}");
            assert_eq!(pull(last, &merge).auto_merged, 1, "{last}");
            assert_eq!(
                fs::read_to_string(&note).unwrap(),
                format!("ONE\ntwo\n{last}\n")
            );
        }

        // Up to 0.7.2 the state recorded the merge as the text last written;
        // such a note is still an edited one.
        let mut state = read_state(&paths, "wiki").unwrap().expect("state");
        state
            .documents
            .get_mut("home")
            .unwrap()
            .last_materialized_local_hash = content_hash("ONE\ntwo\n3\n");
        StateLock::acquire(&paths, "wiki")
            .unwrap()
            .save(&mut state)
            .unwrap();
        let stopped = pull("third", &abort);
        assert_eq!((stopped.conflicts, stopped.applied), (1, false));
    }

    #[test]
    fn pulled_notes_keep_their_local_frontmatter_and_new_ones_get_defaults() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let defaults = render_pull_properties(&BTreeMap::from([
            ("tags".to_string(), serde_json::json!(["audience/players"])),
            ("kind".to_string(), serde_json::json!("log")),
        ]))
        .expect("render")
        .expect("block");
        let options = OutlinePullOptions {
            new_note_frontmatter: Some(defaults),
            ..OutlinePullOptions::default()
        };
        let pull = |remote: &dyn OutlineApi, policy: &OutlinePullConflictPolicy| {
            pull_outline_with_options_and_write_authorizer(
                &paths,
                remote,
                "wiki",
                "collection",
                "Logs",
                false,
                policy,
                &options,
                &|_| Ok(()),
            )
            .expect("pull")
        };
        pull(
            &api(vec![document("s1", "Session 1", "first draft\n", None)]),
            &OutlinePullConflictPolicy::abort(),
        );
        let note = temp.path().join("Logs/Session 1.md");
        assert_eq!(
            fs::read_to_string(&note).unwrap(),
            "---\nkind: log\ntags:\n  - audience/players\n---\nfirst draft\n"
        );

        // The GM retags the note locally; a player then edits the page.
        fs::write(
            &note,
            "---\ntags: [audience/players]\ncanon: table\n---\nfirst draft\n",
        )
        .expect("local frontmatter");
        let edited = api(vec![document("s1", "Session 1", "second draft\n", None)]);
        let report = pull(&edited, &OutlinePullConflictPolicy::overwrite_all());
        assert!(report.applied);
        assert_eq!(
            fs::read_to_string(&note).unwrap(),
            "---\ntags: [audience/players]\ncanon: table\n---\nsecond draft\n"
        );
        let rerun = pull(&edited, &OutlinePullConflictPolicy::abort());
        assert_eq!(rerun.unchanged, 1);
    }

    #[test]
    fn pull_disambiguates_case_collisions_and_rejects_internal_destinations() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let api = api(vec![
            document("one", "Home", "one", None),
            document("two", "home", "two", None),
        ]);
        let report = pull_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            "Imported",
            true,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("case collision should be disambiguated");
        assert_eq!(report.created, 2);
        let allocated_paths = report
            .actions
            .iter()
            .map(|action| action.local_path.as_str())
            .collect::<BTreeSet<_>>();
        assert_eq!(allocated_paths.len(), 2);
        assert!(allocated_paths.iter().all(|path| path.contains('-')));
        assert!(pull_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            ".vulcan/imported",
            true,
            &OutlinePullConflictPolicy::abort(),
        )
        .is_err());
        assert!(pull_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            ".vulcan\\imported",
            true,
            &OutlinePullConflictPolicy::abort(),
        )
        .is_err());
    }

    #[test]
    fn pull_disambiguates_unicode_collisions_and_rejects_orphaned_hierarchy() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let collision = api(vec![
            document("one", "Café", "one", None),
            document("two", "Cafe\u{301}", "two", None),
        ]);
        let report = pull_outline(
            &paths,
            &collision,
            "wiki",
            "collection",
            "Imported",
            true,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("canonical Unicode collision should be disambiguated");
        assert_eq!(report.created, 2);
        assert_ne!(report.actions[0].local_path, report.actions[1].local_path);

        let orphan = api(vec![document("child", "Child", "body", Some("missing"))]);
        let error = pull_outline(
            &paths,
            &orphan,
            "wiki",
            "collection",
            "Imported",
            true,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect_err("orphaned hierarchy must fail closed");
        assert!(error.to_string().contains("references missing parent"));
    }

    #[test]
    fn generated_names_are_windows_safe_and_byte_bounded() {
        assert_eq!(safe_title("CON", "remote"), "_CON");
        assert_eq!(safe_title("lpt9.txt", "remote"), "_lpt9.txt");
        assert_eq!(safe_title("name. ", "remote"), "name");
        let long = format!("{}🍵.png", "é".repeat(100));
        let truncated = truncate_filename_preserving_extension(&safe_title(&long, "remote"), 96);
        assert!(truncated.len() <= 96);
        assert_eq!(
            Path::new(&truncated)
                .extension()
                .and_then(|ext| ext.to_str()),
            Some("png")
        );
        assert!(std::str::from_utf8(truncated.as_bytes()).is_ok());
    }

    #[test]
    fn pull_reports_preserved_unsupported_remote_constructs() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let api = api(vec![document(
            "home",
            "Home",
            "<custom-widget>value</custom-widget>\n\n:::experimental\nbody\n:::\n",
            None,
        )]);
        let report = pull_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            "Imported",
            true,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("diagnostic pull plan");
        assert!(report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == OutlinePullDiagnosticKind::PreservedHtml));
        assert!(report.diagnostics.iter().any(|diagnostic| {
            diagnostic.kind == OutlinePullDiagnosticKind::PreservedUnsupportedDirective
        }));
    }

    #[test]
    fn live_pull_authorizes_the_fresh_plan_before_writing_notes() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let api = api(vec![document("home", "Home", "remote\n", None)]);

        let error = pull_outline_with_write_authorizer(
            &paths,
            &api,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
            &|path| Err(AppError::operation(format!("denied {path}"))),
        )
        .expect_err("write authorization should fail");

        assert_eq!(error.message(), "denied Imported/Home.md");
        assert!(!temp.path().join("Imported/Home.md").exists());
    }

    #[test]
    fn cancelled_pull_keeps_a_resumable_operation_journal_and_reports_progress() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let api = api(vec![
            document("alpha", "Alpha", "alpha\n", None),
            document("beta", "Beta", "beta\n", None),
        ]);
        let cancellation_checks = Cell::new(0usize);
        let progress = std::cell::RefCell::new(Vec::new());
        let cancelled = pull_outline_with_options_progress_and_write_authorizer(
            &paths,
            &api,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
            &OutlinePullOptions::default(),
            &|_| Ok(()),
            &mut |event| progress.borrow_mut().push(event.clone()),
            &|| {
                let check = cancellation_checks.get();
                cancellation_checks.set(check + 1);
                check >= 2
            },
        )
        .expect_err("second document should observe cancellation");
        assert!(cancelled.message().contains("durable journal"));
        let interrupted =
            load_state(&paths, "wiki", "collection", "Imported", None).expect("interrupted state");
        let operation_id = interrupted
            .incomplete_operation
            .as_ref()
            .expect("operation journal")
            .operation_id
            .clone();
        assert_eq!(interrupted.documents.len(), 1);
        assert!(progress
            .borrow()
            .iter()
            .any(|event| event.phase == OutlinePullPhase::Applying));

        let resumed = pull_outline_with_options_and_write_authorizer(
            &paths,
            &api,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
            &OutlinePullOptions::default(),
            &|_| Ok(()),
        )
        .expect("resume pull");
        assert!(resumed.applied);
        assert!(resumed.resumed_operation);
        assert_eq!(resumed.operation_id.as_deref(), Some(operation_id.as_str()));
        assert!(temp.path().join("Imported/Alpha.md").is_file());
        assert!(temp.path().join("Imported/Beta.md").is_file());
        let completed =
            load_state(&paths, "wiki", "collection", "Imported", None).expect("completed state");
        assert!(completed.incomplete_operation.is_none());
        assert_eq!(
            completed.last_completed_operation_id.as_deref(),
            Some(operation_id.as_str())
        );
    }

    #[test]
    fn a_route_adopts_an_earlier_pull_and_keeps_local_edits() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let remote = api(vec![document("s1", "Session 1", "pulled text\n", None)]);
        pull_outline(
            &paths,
            &remote,
            "import",
            "collection",
            "_inbox",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("import pull");
        // Moved into the campaign and its links fixed locally.
        fs::create_dir_all(temp.path().join("Logs")).expect("logs");
        fs::write(temp.path().join("Logs/Session 1.md"), "fixed text\n").expect("edit");
        fs::remove_file(temp.path().join("_inbox/Session 1.md")).expect("move");

        let map = BTreeMap::from([("s1".to_string(), "Logs/Session 1.md".to_string())]);
        let preview = adopt_outline_pull_state(
            &paths,
            "import",
            "logs",
            "collection",
            "Logs",
            None,
            &OutlinePullAdoptionScope::default(),
            &map,
            true,
        )
        .expect("dry run");
        assert_eq!(
            preview.adopted.get("s1").map(String::as_str),
            Some("Logs/Session 1.md")
        );
        assert!(load_outline_pulled_paths(&paths, "logs", "collection")
            .expect("no state yet")
            .is_empty());
        adopt_outline_pull_state(
            &paths,
            "import",
            "logs",
            "collection",
            "Logs",
            None,
            &OutlinePullAdoptionScope::default(),
            &map,
            false,
        )
        .expect("adopt");

        // Even a remote-authority route keeps a local-only change.
        let report = pull_outline_with_options_and_write_authorizer(
            &paths,
            &remote,
            "logs",
            "collection",
            "Logs",
            false,
            &OutlinePullConflictPolicy::overwrite_all(),
            &OutlinePullOptions::default(),
            &|_| Ok(()),
        )
        .expect("route pull");
        assert_eq!(report.conflicts, 0, "{:?}", report.actions);
        assert_eq!(
            fs::read_to_string(temp.path().join("Logs/Session 1.md")).unwrap(),
            "fixed text\n"
        );

        // A later remote edit against the local one is a reviewed conflict.
        let edited = api(vec![document("s1", "Session 1", "player text\n", None)]);
        let conflicted = pull_outline(
            &paths,
            &edited,
            "logs",
            "collection",
            "Logs",
            true,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("dry run");
        assert_eq!(conflicted.conflicts, 1);
    }

    #[test]
    fn adopt_pull_takes_only_the_routes_remote_subtree_and_bindings() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let remote = api(vec![
            document("campaign", "Campaign", "campaign\n", None),
            document("logs", "Logs", "logs\n", Some("campaign")),
            document("s1", "Session 1", "one\n", Some("logs")),
            document("brief", "Briefing", "brief\n", Some("campaign")),
            document("people", "People", "people\n", Some("campaign")),
        ]);
        pull_outline(
            &paths,
            &remote,
            "import",
            "collection",
            "Campaign",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("import pull");
        // The route's local root holds the logs and the pushed briefing.
        let scope = OutlinePullAdoptionScope {
            root_document_ids: BTreeSet::from(["logs".to_string()]),
            document_bindings: BTreeMap::from([(
                "people".to_string(),
                "Campaign/Campaign/People.md".to_string(),
            )]),
        };
        let report = adopt_outline_pull_state(
            &paths,
            "import",
            "logs-route",
            "collection",
            "Campaign",
            None,
            &scope,
            &BTreeMap::new(),
            true,
        )
        .expect("dry run");
        assert_eq!(
            report
                .adopted
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["logs", "people", "s1"]
        );
        assert_eq!(report.outside_scope, 2);
    }

    #[test]
    fn route_paths_start_at_the_scope_root_beside_its_folder() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let api = api(vec![
            document("campaigns", "Kampagnen", "index\n", None),
            document(
                "campaign",
                "Chasin the Wind",
                "campaign\n",
                Some("campaigns"),
            ),
            document("logs", "Sitzungsprotokolle", "logs\n", Some("campaign")),
            document("s1", "Session 1", "one\n", Some("logs")),
        ]);
        let options = OutlinePullOptions {
            scope: OutlinePullScope {
                root_document_ids: BTreeSet::from(["logs".to_string()]),
                excluded_document_ids: BTreeSet::new(),
                max_depth: None,
            },
            paths_from_scope_roots: true,
            ..OutlinePullOptions::default()
        };
        pull_outline_with_options_and_write_authorizer(
            &paths,
            &api,
            "logs-route",
            "collection",
            "Worlds/Shadowrun/Chasin the Wind",
            false,
            &OutlinePullConflictPolicy::abort(),
            &options,
            &|_| Ok(()),
        )
        .expect("route pull");
        let root = temp.path().join("Worlds/Shadowrun/Chasin the Wind");
        assert!(root.join("Sitzungsprotokolle.md").is_file());
        assert!(root.join("Sitzungsprotokolle/Session 1.md").is_file());
        assert!(!root.join("Kampagnen").exists());
    }

    #[test]
    fn scoped_pull_selects_bounded_subtrees_without_treating_other_documents_as_missing() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let api = api(vec![
            document("root", "Root", "[Other](/doc/other)\n", None),
            document("child", "Child", "child\n", Some("root")),
            document("grandchild", "Grandchild", "grandchild\n", Some("child")),
            document("other", "Other", "other\n", None),
        ]);
        pull_outline(
            &paths,
            &api,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
        )
        .expect("initial complete pull");

        let bounded = OutlinePullOptions {
            missing_policy: OutlinePullMissingPolicy::delete_all(),
            confirmed_delete_count: Some(0),
            scope: OutlinePullScope {
                root_document_ids: BTreeSet::from(["root".to_string()]),
                excluded_document_ids: BTreeSet::new(),
                max_depth: Some(1),
            },
            ..OutlinePullOptions::default()
        };
        let report = pull_outline_with_options_and_write_authorizer(
            &paths,
            &api,
            "wiki",
            "collection",
            "Imported",
            true,
            &OutlinePullConflictPolicy::abort(),
            &bounded,
            &|_| Ok(()),
        )
        .expect("bounded pull");
        assert_eq!(report.unchanged, 2);
        assert_eq!(report.out_of_scope, 2);
        assert_eq!(report.deleted_missing, 0);
        assert!(report.actions.iter().any(|action| {
            action.remote_document_id == "root"
                && action
                    .desired_content
                    .as_deref()
                    .is_some_and(|content| content.contains("[[Imported/Other]]"))
        }));

        let excluded = OutlinePullOptions {
            scope: OutlinePullScope {
                root_document_ids: BTreeSet::from(["root".to_string()]),
                excluded_document_ids: BTreeSet::from(["child".to_string()]),
                max_depth: None,
            },
            ..OutlinePullOptions::default()
        };
        let report = pull_outline_with_options_and_write_authorizer(
            &paths,
            &api,
            "wiki",
            "collection",
            "Imported",
            true,
            &OutlinePullConflictPolicy::abort(),
            &excluded,
            &|_| Ok(()),
        )
        .expect("excluded subtree pull");
        assert_eq!(report.unchanged, 1);
        assert_eq!(report.out_of_scope, 3);

        let invalid = OutlinePullOptions {
            scope: OutlinePullScope {
                root_document_ids: BTreeSet::from(["missing".to_string()]),
                ..OutlinePullScope::default()
            },
            ..OutlinePullOptions::default()
        };
        assert!(pull_outline_with_options_and_write_authorizer(
            &paths,
            &api,
            "wiki",
            "collection",
            "Imported",
            true,
            &OutlinePullConflictPolicy::abort(),
            &invalid,
            &|_| Ok(()),
        )
        .is_err());
    }

    #[test]
    fn pull_state_rejects_unsafe_or_duplicate_managed_paths() {
        let mapping = |path: &str| OutlinePullMapping {
            local_path: path.to_string(),
            last_remote_content_hash: "remote".to_string(),
            last_remote_source_hash: Some("source".to_string()),
            last_remote_source: Some("source".to_string()),
            last_remote_revision: None,
            last_remote_updated_at: None,
            last_remote_title: "Home".to_string(),
            last_remote_parent_id: None,
            last_materialized_local_hash: "local".to_string(),
            base_content: "base".to_string(),
            attachments: BTreeMap::new(),
        };
        let mut unsafe_state = OutlinePullState::empty("wiki", "collection", "Imported", None);
        unsafe_state
            .documents
            .insert("one".to_string(), mapping(".vulcan/config.md"));
        assert!(unsafe_state
            .validate("wiki", "collection", "Imported", None)
            .is_err());

        let mut duplicate_state = OutlinePullState::empty("wiki", "collection", "Imported", None);
        duplicate_state
            .documents
            .insert("one".to_string(), mapping("Imported/Home.md"));
        duplicate_state
            .documents
            .insert("two".to_string(), mapping("Imported/home.md"));
        assert!(duplicate_state
            .validate("wiki", "collection", "Imported", None)
            .is_err());
    }

    #[test]
    fn pull_bounds_remote_work_and_persists_connector_revision_provenance() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let mut remote = document("home", "Home", "remote source\n", None);
        remote.revision = Some(7);
        remote.updated_at = Some("2026-08-24T12:00:00Z".to_string());
        let api = api(vec![remote]);
        let bounded = OutlinePullOptions {
            connector_identity: Some("https://outline.example/".to_string()),
            max_remote_documents: 1,
            ..OutlinePullOptions::default()
        };
        pull_outline_with_options_and_write_authorizer(
            &paths,
            &api,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
            &bounded,
            &|_| Ok(()),
        )
        .expect("bounded pull");

        let state = load_state(
            &paths,
            "wiki",
            "collection",
            "Imported",
            Some("https://outline.example/"),
        )
        .expect("state");
        assert_eq!(
            state.connector_identity.as_deref(),
            Some("https://outline.example/")
        );
        let mapping = &state.documents["home"];
        let source_snapshot = snapshot_path(
            &current_snapshot_directory(&paths, "wiki").unwrap(),
            mapping.last_remote_source_hash.as_deref().unwrap(),
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(source_snapshot).unwrap(),
            "remote source\n"
        );
        assert_eq!(mapping.last_remote_revision, Some(7));
        assert_eq!(
            mapping.last_remote_updated_at.as_deref(),
            Some("2026-08-24T12:00:00Z")
        );
        let store = state_path(&paths, "wiki").unwrap();
        for file in [store.clone(), store.with_extension("sqlite-wal")] {
            let persisted = fs::read(file).unwrap_or_default();
            assert!(
                !persisted
                    .windows(b"remote source".len())
                    .any(|window| window == b"remote source"),
                "content belongs in snapshots, not state rows"
            );
        }
        assert!(
            paths
                .operational_state_dir()
                .expect("state root")
                .join("integrations/outline-pull/sources")
                .read_dir()
                .unwrap()
                .count()
                >= 1
        );
        assert!(load_state(
            &paths,
            "wiki",
            "collection",
            "Imported",
            Some("https://other.example/"),
        )
        .is_err());

        let too_small = OutlinePullOptions {
            max_remote_documents: 0,
            ..bounded
        };
        assert!(pull_outline_with_options_and_write_authorizer(
            &paths,
            &api,
            "wiki",
            "collection",
            "Imported",
            true,
            &OutlinePullConflictPolicy::abort(),
            &too_small,
            &|_| Ok(()),
        )
        .is_err());
    }

    #[test]
    fn pull_enforces_content_attachment_count_and_total_byte_budgets() {
        let temp = tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        let api = api(vec![document(
            "home",
            "Home",
            "![asset](/api/attachments.redirect?id=asset)",
            None,
        )]);

        let content_limited = OutlinePullOptions {
            max_remote_content_bytes: 8,
            ..OutlinePullOptions::default()
        };
        let error = pull_outline_with_options_and_write_authorizer(
            &paths,
            &api,
            "wiki",
            "collection",
            "Imported",
            true,
            &OutlinePullConflictPolicy::abort(),
            &content_limited,
            &|_| Ok(()),
        )
        .expect_err("remote content budget");
        assert!(error.to_string().contains("content exceeds"));

        let count_limited = OutlinePullOptions {
            max_attachments: 0,
            ..OutlinePullOptions::default()
        };
        let error = pull_outline_with_options_and_write_authorizer(
            &paths,
            &api,
            "wiki",
            "collection",
            "Imported",
            true,
            &OutlinePullConflictPolicy::abort(),
            &count_limited,
            &|_| Ok(()),
        )
        .expect_err("attachment count budget");
        assert!(error.to_string().contains("attachment limits"));

        let total_limited = OutlinePullOptions {
            max_total_attachment_bytes: 1,
            ..OutlinePullOptions::default()
        };
        let error = pull_outline_with_options_and_write_authorizer(
            &paths,
            &api,
            "wiki",
            "collection",
            "Imported",
            false,
            &OutlinePullConflictPolicy::abort(),
            &total_limited,
            &|_| Ok(()),
        )
        .expect_err("total attachment byte budget");
        assert!(error.to_string().contains("total byte limit"));
        assert!(!temp.path().join("Imported/Home.md").exists());
    }
}
