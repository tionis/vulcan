//! Shared pull-route bindings: a committable copy of an integration route's
//! Outline pull mappings, so that another device or a fresh clone (CI) knows
//! which note each pulled document is, with the baselines that keep local and
//! remote edits detectable. Publications on such a device also link to the
//! route's notes.
//!
//! The file holds no secrets and no document bodies: note and attachment
//! paths, Outline document IDs and attachment URLs, titles, revisions, and
//! content hashes. The diff3 bases stay device-local, so a device seeded from
//! the file detects every conflict but writes conflict markers only once it
//! has pulled the document itself. Device-local state stays the working copy
//! (it also journals unfinished operations); the file is loaded before
//! planning and rewritten after each successful live pull, only when it
//! changed.

use super::{OutlinePullAttachmentMapping, OutlinePullMapping, OutlinePullState};
use crate::publish::outline::shared_bindings::{
    ignored_by_git, slash_path, write_if_changed, OutlineSharedBindingsReport,
};
use crate::AppError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use vulcan_core::VaultPaths;

const SHARED_PULL_BINDINGS_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SharedPullAttachment {
    remote_url: String,
    local_path: String,
    content_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SharedPullDocument {
    remote_document_id: String,
    local_path: String,
    last_remote_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_remote_parent_id: Option<String>,
    last_remote_content_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_remote_source_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_remote_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_remote_updated_at: Option<String>,
    last_materialized_local_hash: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<SharedPullAttachment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SharedPullBindings {
    version: u32,
    connector: String,
    route: String,
    collection_id: String,
    destination: String,
    /// Sorted by note path, for readable diffs.
    documents: Vec<SharedPullDocument>,
}

/// Vault-relative path of a pull route's shared bindings file.
#[must_use]
pub fn outline_pull_shared_bindings_relative_path(route: &str) -> PathBuf {
    PathBuf::from(".vulcan/bindings/outline-pull").join(format!("{route}.json"))
}

fn read(paths: &VaultPaths, route: &str) -> Result<Option<SharedPullBindings>, AppError> {
    let path = paths
        .vault_root()
        .join(outline_pull_shared_bindings_relative_path(route));
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(AppError::operation(error)),
    };
    let bindings = serde_json::from_slice::<SharedPullBindings>(&bytes).map_err(|error| {
        AppError::operation(format!(
            "malformed shared Outline pull bindings {}: {error}",
            path.display()
        ))
    })?;
    if bindings.version != SHARED_PULL_BINDINGS_VERSION || bindings.connector != "outline" {
        return Err(AppError::operation(format!(
            "unsupported shared Outline pull bindings {} (version {}, connector `{}`)",
            path.display(),
            bindings.version,
            bindings.connector
        )));
    }
    Ok(Some(bindings))
}

fn shared_document(remote_document_id: &str, mapping: &OutlinePullMapping) -> SharedPullDocument {
    SharedPullDocument {
        remote_document_id: remote_document_id.to_string(),
        local_path: mapping.local_path.clone(),
        last_remote_title: mapping.last_remote_title.clone(),
        last_remote_parent_id: mapping.last_remote_parent_id.clone(),
        last_remote_content_hash: mapping.last_remote_content_hash.clone(),
        last_remote_source_hash: mapping.last_remote_source_hash.clone(),
        last_remote_revision: mapping.last_remote_revision,
        last_remote_updated_at: mapping.last_remote_updated_at.clone(),
        last_materialized_local_hash: mapping.last_materialized_local_hash.clone(),
        attachments: mapping
            .attachments
            .iter()
            .map(|(remote_url, attachment)| SharedPullAttachment {
                remote_url: remote_url.clone(),
                local_path: attachment.local_path.clone(),
                content_hash: attachment.content_hash.clone(),
                content_type: attachment.content_type.clone(),
            })
            .collect(),
    }
}

fn mapping_from(document: SharedPullDocument) -> OutlinePullMapping {
    OutlinePullMapping {
        local_path: document.local_path,
        last_remote_content_hash: document.last_remote_content_hash,
        last_remote_source_hash: document.last_remote_source_hash,
        last_remote_source: None,
        last_remote_revision: document.last_remote_revision,
        last_remote_updated_at: document.last_remote_updated_at,
        last_remote_title: document.last_remote_title,
        last_remote_parent_id: document.last_remote_parent_id,
        last_materialized_local_hash: document.last_materialized_local_hash,
        base_content: String::new(),
        attachments: document
            .attachments
            .into_iter()
            .map(|attachment| {
                (
                    attachment.remote_url,
                    OutlinePullAttachmentMapping {
                        local_path: attachment.local_path,
                        content_hash: attachment.content_hash,
                        content_type: attachment.content_type,
                    },
                )
            })
            .collect(),
    }
}

fn render(state: &OutlinePullState) -> Result<String, AppError> {
    let mut documents = state
        .documents
        .iter()
        .map(|(remote_id, mapping)| shared_document(remote_id, mapping))
        .collect::<Vec<_>>();
    documents.sort_by(|left, right| {
        (left.local_path.as_str(), left.remote_document_id.as_str())
            .cmp(&(right.local_path.as_str(), right.remote_document_id.as_str()))
    });
    let bindings = SharedPullBindings {
        version: SHARED_PULL_BINDINGS_VERSION,
        connector: "outline".to_string(),
        route: state.profile.clone(),
        collection_id: state.collection_id.clone(),
        destination: state.destination.clone(),
        documents,
    };
    let mut text = serde_json::to_string_pretty(&bindings).map_err(AppError::operation)?;
    text.push('\n');
    Ok(text)
}

/// Loads a route's shared bindings into `state` before planning.
///
/// While an interrupted operation is journaled, the run resumes from local
/// state and the file is not loaded. Otherwise the file replaces every
/// mapping, so this device continues where the route's last runner left off.
/// A mapping that matches the file keeps its local diff3 base.
pub(crate) fn load_shared_pull_bindings(
    paths: &VaultPaths,
    state: &mut OutlinePullState,
) -> Result<OutlineSharedBindingsReport, AppError> {
    let relative = outline_pull_shared_bindings_relative_path(&state.profile);
    let mut report = OutlineSharedBindingsReport {
        path: slash_path(&relative),
        loaded: false,
        written: false,
        not_loaded_reason: None,
        ignored_by_git: None,
    };
    let Some(shared) = read(paths, &state.profile)? else {
        return Ok(report);
    };
    if shared.route != state.profile
        || shared.collection_id != state.collection_id
        || shared.destination != state.destination
    {
        return Err(AppError::operation(format!(
            "shared Outline pull bindings {} belong to route `{}`, collection `{}` and destination `{}`, not `{}`, `{}` and `{}`",
            report.path,
            shared.route,
            shared.collection_id,
            shared.destination,
            state.profile,
            state.collection_id,
            state.destination
        )));
    }
    if state.incomplete_operation.is_some() {
        report.not_loaded_reason =
            Some("this device has an interrupted pull; it resumes that first".to_string());
        return Ok(report);
    }
    let incoming = shared
        .documents
        .into_iter()
        .map(|document| (document.remote_document_id.clone(), document))
        .collect::<BTreeMap<_, _>>();
    let dropped = state
        .documents
        .keys()
        .filter(|remote_id| !incoming.contains_key(*remote_id))
        .cloned()
        .collect::<Vec<_>>();
    for remote_id in dropped {
        state.documents.remove(&remote_id);
    }
    for (remote_id, document) in incoming {
        let unchanged = state
            .documents
            .get(&remote_id)
            .is_some_and(|mapping| shared_document(&remote_id, mapping) == document);
        if !unchanged {
            state.documents.insert(remote_id, mapping_from(document));
        }
    }
    report.loaded = true;
    Ok(report)
}

/// Rewrites a route's shared bindings after a successful live pull, when
/// they changed, and notes whether Git would ignore them.
pub(crate) fn write_shared_pull_bindings(
    paths: &VaultPaths,
    state: &OutlinePullState,
    report: &mut OutlineSharedBindingsReport,
) -> Result<(), AppError> {
    let relative = outline_pull_shared_bindings_relative_path(&state.profile);
    report.written = write_if_changed(&paths.vault_root().join(&relative), &render(state)?)?;
    report.ignored_by_git = ignored_by_git(paths, &relative);
    Ok(())
}

/// The note paths and remote document IDs a route's shared bindings record,
/// for a device without the route's own state.
pub(crate) fn shared_pulled_paths(
    paths: &VaultPaths,
    route: &str,
    collection_id: &str,
) -> Result<BTreeMap<String, String>, AppError> {
    let Some(shared) = read(paths, route)? else {
        return Ok(BTreeMap::new());
    };
    if shared.collection_id != collection_id {
        return Ok(BTreeMap::new());
    }
    Ok(shared
        .documents
        .into_iter()
        .map(|document| (document.local_path, document.remote_document_id))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::super::OutlinePullOperationJournal;
    use super::*;

    fn mapping(path: &str, hash: &str, base: &str) -> OutlinePullMapping {
        OutlinePullMapping {
            local_path: path.to_string(),
            last_remote_content_hash: hash.to_string(),
            last_remote_source_hash: Some(format!("source-{hash}")),
            last_remote_source: Some("remote body".to_string()),
            last_remote_revision: Some(3),
            last_remote_updated_at: None,
            last_remote_title: path.to_string(),
            last_remote_parent_id: None,
            last_materialized_local_hash: hash.to_string(),
            base_content: base.to_string(),
            attachments: BTreeMap::from([(
                "/api/attachments.redirect?id=a".to_string(),
                OutlinePullAttachmentMapping {
                    local_path: "Logs/_attachments/a.png".to_string(),
                    content_hash: "attachment-hash".to_string(),
                    content_type: Some("image/png".to_string()),
                },
            )]),
        }
    }

    fn state() -> OutlinePullState {
        OutlinePullState::empty("logs", "collection", "Logs", None)
    }

    #[test]
    fn loading_replaces_mappings_and_keeps_bases_only_where_they_still_match() {
        let temp = tempfile::tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let mut owner = state();
        owner
            .documents
            .insert("same".to_string(), mapping("Logs/Same.md", "h1", "base"));
        owner
            .documents
            .insert("moved".to_string(), mapping("Logs/New.md", "h2", "base"));
        let mut report = load_shared_pull_bindings(&paths, &mut state()).expect("no file");
        assert!(!report.loaded);
        write_shared_pull_bindings(&paths, &owner, &mut report).expect("write");
        assert!(report.written);
        let text = fs::read_to_string(temp.path().join(&report.path)).expect("file");
        assert!(
            text.find("Logs/New.md") < text.find("Logs/Same.md"),
            "{text}"
        );
        assert!(
            !text.contains("remote body") && !text.contains("base"),
            "{text}"
        );

        let mut local = state();
        local.documents.insert(
            "same".to_string(),
            mapping("Logs/Same.md", "h1", "local base"),
        );
        local.documents.insert(
            "moved".to_string(),
            mapping("Logs/Old.md", "h2", "local base"),
        );
        local.documents.insert(
            "gone".to_string(),
            mapping("Logs/Gone.md", "h3", "local base"),
        );
        let loaded = load_shared_pull_bindings(&paths, &mut local).expect("load");
        assert!(loaded.loaded);
        assert_eq!(local.documents.len(), 2);
        assert_eq!(local.documents["same"].base_content, "local base");
        assert_eq!(local.documents["moved"].local_path, "Logs/New.md");
        assert!(local.documents["moved"].base_content.is_empty());
        assert_eq!(
            local.documents["moved"].attachments,
            owner.documents["moved"].attachments
        );

        let mut interrupted = state();
        interrupted.incomplete_operation = Some(OutlinePullOperationJournal {
            operation_id: "op".to_string(),
            pending_actions: std::iter::empty::<String>().collect(),
            completed_actions: 0,
        });
        let skipped = load_shared_pull_bindings(&paths, &mut interrupted).expect("load");
        assert!(!skipped.loaded);
        assert!(skipped.not_loaded_reason.is_some());
        assert!(interrupted.documents.is_empty());

        let mut other = OutlinePullState::empty("logs", "collection", "Elsewhere", None);
        assert!(load_shared_pull_bindings(&paths, &mut other).is_err());
    }
}
