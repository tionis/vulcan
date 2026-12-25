//! Shared Outline bindings: a committable copy of a publish profile's mapping
//! state, so that another device or a fresh clone (CI) knows which Outline
//! document each note is, with the baselines that keep remote edits detectable.
//!
//! The file holds no secrets: note paths, Outline document and attachment IDs,
//! titles, and content hashes. Device-local state stays the working copy (it
//! also journals unfinished creates and archives); the file is loaded before
//! planning and rewritten after each successful live run, only when it changed.

use super::state::{OutlineDocumentMapping, OutlinePublishState};
use crate::AppError;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use vulcan_core::VaultPaths;

const SHARED_BINDINGS_VERSION: u32 = 1;

/// One document's binding, keyed by its identity in the profile's state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SharedDocument {
    identity: String,
    mapping: OutlineDocumentMapping,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SharedBindings {
    version: u32,
    connector: String,
    profile: String,
    collection_id: String,
    /// Sorted by note path, for readable diffs.
    documents: Vec<SharedDocument>,
}

/// What a run did with a profile's shared bindings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutlineSharedBindingsReport {
    /// Vault-relative path of the bindings file.
    pub path: String,
    /// Whether the run loaded the file into its state.
    pub loaded: bool,
    /// Whether the run rewrote the file (only live runs whose state changed).
    pub written: bool,
    /// Why the file was not loaded, when it exists but was not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_loaded_reason: Option<String>,
    /// `Some(true)` when Git ignores the file, so other clones never see it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignored_by_git: Option<bool>,
}

/// Vault-relative path of a profile's shared bindings file.
#[must_use]
pub fn outline_shared_bindings_relative_path(profile: &str) -> PathBuf {
    PathBuf::from(".vulcan/bindings/outline").join(format!("{profile}.json"))
}

fn absolute_path(paths: &VaultPaths, profile: &str) -> PathBuf {
    paths
        .vault_root()
        .join(outline_shared_bindings_relative_path(profile))
}

pub(crate) fn slash_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn read(paths: &VaultPaths, profile: &str) -> Result<Option<SharedBindings>, AppError> {
    let path = absolute_path(paths, profile);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(AppError::operation(error)),
    };
    let bindings = serde_json::from_slice::<SharedBindings>(&bytes).map_err(|error| {
        AppError::operation(format!(
            "malformed shared Outline bindings {}: {error}",
            path.display()
        ))
    })?;
    if bindings.version != SHARED_BINDINGS_VERSION || bindings.connector != "outline" {
        return Err(AppError::operation(format!(
            "unsupported shared Outline bindings {} (version {}, connector `{}`)",
            path.display(),
            bindings.version,
            bindings.connector
        )));
    }
    Ok(Some(bindings))
}

fn render(state: &OutlinePublishState) -> Result<String, AppError> {
    let mut documents = state
        .documents
        .iter()
        .filter(|(_, mapping)| !mapping.pending_create && !mapping.pending_archive)
        .map(|(identity, mapping)| SharedDocument {
            identity: identity.clone(),
            mapping: mapping.clone(),
        })
        .collect::<Vec<_>>();
    documents.sort_by(|left, right| {
        (left.mapping.source_path.as_str(), left.identity.as_str())
            .cmp(&(right.mapping.source_path.as_str(), right.identity.as_str()))
    });
    let bindings = SharedBindings {
        version: SHARED_BINDINGS_VERSION,
        connector: "outline".to_string(),
        profile: state.profile.clone(),
        collection_id: state.collection_id.clone(),
        documents,
    };
    let mut text = serde_json::to_string_pretty(&bindings).map_err(AppError::operation)?;
    text.push('\n');
    Ok(text)
}

/// Whether Git ignores `relative` in the vault's work tree; `None` outside Git.
pub(crate) fn ignored_by_git(paths: &VaultPaths, relative: &Path) -> Option<bool> {
    let output = Command::new("git")
        .arg("-C")
        .arg(paths.vault_root())
        .args(["check-ignore", "-q", "--no-index", "--"])
        .arg(relative)
        .output()
        .ok()?;
    match output.status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

/// Loads a profile's shared bindings into `state` before planning.
///
/// Mappings for unfinished creates or archives are device-local journal
/// entries: while any exist, the run resumes from local state and the file is
/// not loaded. Otherwise the file replaces every mapping, so a device picks up
/// what another device published. An older file (for example after a revert)
/// only makes remote changes look like drift or unmanaged duplicates, which
/// stop the run rather than overwrite anything.
pub(crate) fn load_shared_bindings(
    paths: &VaultPaths,
    state: &mut OutlinePublishState,
) -> Result<OutlineSharedBindingsReport, AppError> {
    let relative = outline_shared_bindings_relative_path(&state.profile);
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
    if shared.profile != state.profile || shared.collection_id != state.collection_id {
        return Err(AppError::operation(format!(
            "shared Outline bindings {} belong to profile `{}` and collection `{}`, not `{}` and `{}`",
            report.path, shared.profile, shared.collection_id, state.profile, state.collection_id
        )));
    }
    if state
        .documents
        .values()
        .any(|mapping| mapping.pending_create || mapping.pending_archive)
    {
        report.not_loaded_reason = Some(
            "this device has unfinished creates or archives from an interrupted run; it resumes them first"
                .to_string(),
        );
        return Ok(report);
    }
    let incoming = shared
        .documents
        .into_iter()
        .map(|document| (document.identity, document.mapping))
        .collect::<std::collections::BTreeMap<_, _>>();
    let dropped = state
        .documents
        .keys()
        .filter(|identity| !incoming.contains_key(*identity))
        .cloned()
        .collect::<Vec<_>>();
    for identity in dropped {
        state.documents.remove(&identity);
    }
    for (identity, mapping) in incoming {
        if state.documents.get(&identity) != Some(&mapping) {
            state.documents.insert(identity, mapping);
        }
    }
    state.validate(&state.profile.clone(), &state.collection_id.clone())?;
    report.loaded = true;
    Ok(report)
}

/// Atomically and durably replaces `path` with `text` unless it already
/// holds exactly that; whether it wrote. The file is committable vault
/// content, so it keeps ordinary permissions rather than the owner-only mode
/// of device state, but it is synced and so is its directory, like the route
/// state it mirrors.
pub(crate) fn write_if_changed(path: &Path, text: &str) -> Result<bool, AppError> {
    if fs::read_to_string(path).ok().as_deref() == Some(text) {
        return Ok(false);
    }
    let parent = path
        .parent()
        .ok_or_else(|| AppError::operation("shared bindings path has no parent"))?;
    fs::create_dir_all(parent).map_err(AppError::operation)?;
    let temporary = path.with_extension("json.tmp");
    let written = (|| {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)?;
        sync_directory(parent)
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(&temporary);
        return Err(AppError::operation(error));
    }
    Ok(true)
}

#[cfg(unix)]
fn sync_directory(directory: &Path) -> std::io::Result<()> {
    fs::File::open(directory)?.sync_all()
}

/// Windows cannot open a directory to sync it; the rename is durable once
/// `MoveFileEx` returns.
#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)] // One fallible contract across platforms.
fn sync_directory(_directory: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Rewrites the shared bindings after a successful live run, when they
/// changed, and notes whether Git would ignore them.
pub(crate) fn write_shared_bindings(
    paths: &VaultPaths,
    state: &OutlinePublishState,
    report: &mut OutlineSharedBindingsReport,
) -> Result<(), AppError> {
    report.written = write_if_changed(&absolute_path(paths, &state.profile), &render(state)?)?;
    report.ignored_by_git = ignored_by_git(
        paths,
        &outline_shared_bindings_relative_path(&state.profile),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::publish::outline::OutlineRemoteSnapshot;

    fn mapping(path: &str, remote: &str) -> OutlineDocumentMapping {
        OutlineDocumentMapping {
            source_path: path.to_string(),
            source_document_id: format!("cache-{path}"),
            remote_document_id: remote.to_string(),
            last_published_content_hash: "hash".to_string(),
            last_published_title: path.to_string(),
            remote_parent_id: None,
            last_observed_remote: Some(OutlineRemoteSnapshot {
                content_hash: "remote-hash".to_string(),
                title: path.to_string(),
                parent_document_id: None,
            }),
            pending_create: false,
            pending_archive: false,
            attachments: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    fn write_if_changed_replaces_durably_and_skips_identical_text() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = temp.path().join("nested/bindings.json");
        assert!(write_if_changed(&path, "{\"a\":1}\n").expect("first write"));
        assert!(!write_if_changed(&path, "{\"a\":1}\n").expect("unchanged"));
        assert!(write_if_changed(&path, "{\"a\":2}\n").expect("second write"));
        assert_eq!(fs::read_to_string(&path).expect("read"), "{\"a\":2}\n");
        assert!(!path.with_extension("json.tmp").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("metadata").permissions().mode();
            assert_ne!(mode & 0o044, 0, "committable file stays readable: {mode:o}");
        }
    }

    #[test]
    fn bindings_round_trip_sorted_by_path_without_pending_entries() {
        let temp = tempfile::tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let mut state = OutlinePublishState::empty("wiki", "collection");
        state
            .documents
            .insert("b".to_string(), mapping("B.md", "remote-b"));
        state
            .documents
            .insert("a".to_string(), mapping("Z.md", "remote-z"));
        let mut pending = mapping("New.md", "remote-new");
        pending.pending_create = true;
        state.documents.insert("p".to_string(), pending);

        let mut report = OutlineSharedBindingsReport {
            path: String::new(),
            loaded: false,
            written: false,
            not_loaded_reason: None,
            ignored_by_git: None,
        };
        write_shared_bindings(&paths, &state, &mut report).expect("write");
        assert!(report.written);
        let text = fs::read_to_string(absolute_path(&paths, "wiki")).expect("file");
        assert!(text.find("B.md").expect("B") < text.find("Z.md").expect("Z"));
        assert!(!text.contains("New.md"), "pending creates stay local");

        // Unchanged state leaves the file alone.
        let mut again = report.clone();
        again.written = false;
        write_shared_bindings(&paths, &state, &mut again).expect("rewrite");
        assert!(!again.written);

        // A fresh device loads exactly the finished mappings.
        let mut fresh = OutlinePublishState::empty("wiki", "collection");
        let loaded = load_shared_bindings(&paths, &mut fresh).expect("load");
        assert!(loaded.loaded);
        assert_eq!(fresh.documents.len(), 2);
        assert_eq!(fresh.documents["b"], mapping("B.md", "remote-b"));
    }

    #[test]
    fn loading_replaces_mappings_but_never_interrupts_unfinished_work() {
        let temp = tempfile::tempdir().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        let mut shared = OutlinePublishState::empty("wiki", "collection");
        shared
            .documents
            .insert("a".to_string(), mapping("A.md", "remote-a"));
        let mut report = OutlineSharedBindingsReport {
            path: String::new(),
            loaded: false,
            written: false,
            not_loaded_reason: None,
            ignored_by_git: None,
        };
        write_shared_bindings(&paths, &shared, &mut report).expect("write");

        let mut local = OutlinePublishState::empty("wiki", "collection");
        local
            .documents
            .insert("old".to_string(), mapping("Old.md", "remote-old"));
        assert!(
            load_shared_bindings(&paths, &mut local)
                .expect("load")
                .loaded
        );
        assert_eq!(local.documents.keys().collect::<Vec<_>>(), ["a"]);

        let mut interrupted = OutlinePublishState::empty("wiki", "collection");
        let mut pending = mapping("New.md", "remote-new");
        pending.pending_create = true;
        interrupted.documents.insert("p".to_string(), pending);
        let report = load_shared_bindings(&paths, &mut interrupted).expect("load");
        assert!(!report.loaded);
        assert!(report.not_loaded_reason.is_some());
        assert_eq!(interrupted.documents.keys().collect::<Vec<_>>(), ["p"]);

        let mut other = OutlinePublishState::empty("wiki", "another-collection");
        assert!(load_shared_bindings(&paths, &mut other).is_err());
    }
}
