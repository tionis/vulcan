//! Durable route state shared by SilverBullet pull and push: per remote
//! path, the vault path, the remote revision last agreed, the local content
//! hash, and a content-addressed diff3 base. Pull and push read and update
//! the same mappings, so a mirror route has one base for both phases.
//!
//! State lives in the vault's operational state directory
//! (`integrations/silverbullet/<route>.json`, bases in `<route>.bases/`),
//! outside the rebuildable cache, bound to the normalized space URL.

use super::SpaceKind;
use crate::AppError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use vulcan_core::paths::secure_read;
use vulcan_core::VaultPaths;

pub(super) const STATE_VERSION: u32 = 1;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct RouteState {
    pub(super) version: u32,
    pub(super) space_url: String,
    #[serde(default)]
    pub(super) server_version: String,
    #[serde(default)]
    pub(super) files: BTreeMap<String, Mapping>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Mapping {
    pub(super) local_path: String,
    /// The remote revision last agreed.
    pub(super) revision: String,
    pub(super) last_modified: i64,
    pub(super) size: u64,
    #[serde(default)]
    pub(super) content_type: String,
    /// BLAKE3 of the bytes the route last wrote or adopted locally. See
    /// [`Mapping::unedited`].
    pub(super) local_hash: String,
    /// BLAKE3 of the transformed remote page last agreed, whose text is the
    /// diff3 base; pages only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) base: Option<String>,
    /// The remote version a pull merged with conflict markers into the local
    /// file, waiting for `continue` or `abort`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pending: Option<PendingConflict>,
}

impl Mapping {
    /// Whether the local file holds nothing but the agreed version. A page
    /// last written by a merge still holds local edits, so it never counts.
    pub(super) fn unedited(&self, local: Option<&str>) -> bool {
        local == Some(self.local_hash.as_str())
            && self
                .base
                .as_ref()
                .is_none_or(|base| *base == self.local_hash)
    }
}

/// The remote side of an unresolved conflict: `continue` makes it the
/// agreed version, `abort` drops it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct PendingConflict {
    pub(super) revision: String,
    pub(super) last_modified: i64,
    pub(super) size: u64,
    #[serde(default)]
    pub(super) content_type: String,
    /// BLAKE3 of the transformed remote page, stored as a base.
    pub(super) base: String,
}

impl RouteState {
    /// Remote paths with unresolved conflicts.
    pub(super) fn pending_conflicts(&self) -> Vec<&str> {
        self.files
            .iter()
            .filter(|(_, mapping)| mapping.pending.is_some())
            .map(|(remote, _)| remote.as_str())
            .collect()
    }
}

/// Refuses a run while conflicts from an earlier one wait for review.
pub(super) fn refuse_pending_conflicts(state: &RouteState, route: &str) -> Result<(), AppError> {
    let pending = state.pending_conflicts();
    if pending.is_empty() {
        return Ok(());
    }
    Err(AppError::operation_with_code(
        "conflicts_unresolved",
        format!(
            "route `{route}` has {} unresolved conflict(s) from an earlier run ({}); resolve the markers and run `vulcan integration conflicts {route} continue`, or `abort` to restore the local versions",
            pending.len(),
            pending.join(", ")
        ),
    ))
}

pub(super) fn state_relative(kind: SpaceKind, route: &str) -> PathBuf {
    Path::new("integrations")
        .join(kind.state_dir())
        .join(format!("{route}.json"))
}

fn bases_relative(kind: SpaceKind, route: &str) -> PathBuf {
    Path::new("integrations")
        .join(kind.state_dir())
        .join(format!("{route}.bases"))
}

pub(super) fn load_state(
    paths: &VaultPaths,
    kind: SpaceKind,
    route: &str,
) -> Result<Option<RouteState>, AppError> {
    let path = crate::device_state::readable_path(paths, &state_relative(kind, route))?;
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(AppError::operation(error)),
    };
    let state: RouteState = serde_json::from_slice(&bytes).map_err(|error| {
        AppError::operation_with_code(
            "route_state_invalid",
            format!(
                "{} route state at {} is malformed ({error}); nothing was changed",
                kind.label(),
                path.display()
            ),
        )
    })?;
    if state.version != STATE_VERSION {
        return Err(AppError::operation_with_code(
            "route_state_invalid",
            format!(
                "{} route state at {} has unsupported version {}; nothing was changed",
                kind.label(),
                path.display(),
                state.version
            ),
        ));
    }
    Ok(Some(state))
}

pub(super) fn save_state(
    paths: &VaultPaths,
    kind: SpaceKind,
    route: &str,
    state: &RouteState,
) -> Result<(), AppError> {
    let path = crate::device_state::path(paths, &state_relative(kind, route))?;
    let bytes = serde_json::to_vec_pretty(state).map_err(AppError::operation)?;
    crate::durable_file::replace(&path, &bytes)?;
    // Drop bases nothing refers to any more.
    let bases = crate::device_state::path(paths, &bases_relative(kind, route))?;
    let referenced = state
        .files
        .values()
        .flat_map(|mapping| {
            mapping
                .base
                .iter()
                .chain(mapping.pending.as_ref().map(|pending| &pending.base))
                .cloned()
        })
        .collect::<BTreeSet<_>>();
    if let Ok(entries) = std::fs::read_dir(&bases) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !referenced.contains(&name) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    Ok(())
}

pub(super) fn store_base(
    paths: &VaultPaths,
    kind: SpaceKind,
    route: &str,
    text: &str,
) -> Result<String, AppError> {
    let hash = local_hash(text.as_bytes());
    let path = crate::device_state::path(paths, &bases_relative(kind, route))?.join(&hash);
    if !path.exists() {
        crate::durable_file::replace(&path, text.as_bytes())?;
    }
    Ok(hash)
}

pub(super) fn load_base(
    paths: &VaultPaths,
    kind: SpaceKind,
    route: &str,
    hash: &str,
) -> Result<Option<String>, AppError> {
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let path = crate::device_state::path(paths, &bases_relative(kind, route))?.join(hash);
    match std::fs::read(&path) {
        Ok(bytes) if local_hash(&bytes) == hash => Ok(String::from_utf8(bytes).ok()),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(AppError::operation(error)),
    }
}

/// The number of files a route's state maps, for `integration status`.
///
/// # Errors
///
/// When the state cannot be read.
pub fn pulled_file_count(
    paths: &VaultPaths,
    kind: SpaceKind,
    route: &str,
) -> Result<usize, AppError> {
    Ok(load_state(paths, kind, route)?.map_or(0, |state| state.files.len()))
}

pub(super) fn local_hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

pub(super) fn is_page(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

pub(super) fn read_local(paths: &VaultPaths, path: &str) -> Result<Option<Vec<u8>>, AppError> {
    match secure_read(paths.vault_root(), Path::new(path)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(AppError::operation(format!(
            "failed to read `{path}`: {error}"
        ))),
    }
}

/// The route's mappings as binding projection entries
/// (`crate::binding_graph`): each remote path with the vault path it is
/// synced with, `relation` taken from the route's direction.
pub(crate) fn route_bindings(
    paths: &VaultPaths,
    kind: SpaceKind,
    route: &str,
    relation: vulcan_core::bindings::BindingRelation,
) -> Result<Vec<crate::binding_graph::RouteBinding>, AppError> {
    let Some(state) = load_state(paths, kind, route)? else {
        return Ok(Vec::new());
    };
    Ok(state
        .files
        .into_iter()
        .map(|(remote, mapping)| crate::binding_graph::RouteBinding {
            // Only pages keep a diff3 base.
            remote_type: if mapping.base.is_some() {
                "page"
            } else {
                "file"
            },
            local_path: mapping.local_path,
            relation,
            resolved: serde_json::json!({
                "revision": mapping.revision,
                "last_modified": mapping.last_modified,
            }),
            issues: mapping
                .pending
                .map(|_| vulcan_core::bindings::BindingIssue::PendingConflict)
                .into_iter()
                .collect(),
            remote_id: remote,
        })
        .collect())
}
