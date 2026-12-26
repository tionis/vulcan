//! Durable HedgeDoc route state: per bound HedgeDoc note (by URL), the vault
//! note it was last synced with, the note's identity, and the text both
//! sides last agreed on, stored content-addressed.
//!
//! State lives in the vault's operational state directory
//! (`integrations/hedgedoc/<route>.json`, bases in `<route>.bases/`), outside
//! the rebuildable cache, bound to the normalized server URL.

use crate::AppError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use vulcan_core::VaultPaths;

const STATE_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct RouteState {
    pub(super) version: u32,
    pub(super) server_url: String,
    #[serde(default)]
    pub(super) notes: BTreeMap<String, Mapping>,
    /// With `attachments`: each upload URL the route downloaded or
    /// uploaded, and the vault file it is.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) attachments: BTreeMap<String, super::attachments::AttachmentRecord>,
}

impl RouteState {
    pub(super) fn new(server_url: &str) -> Self {
        Self {
            version: STATE_VERSION,
            server_url: server_url.to_string(),
            notes: BTreeMap::new(),
            attachments: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Mapping {
    pub(super) local_path: String,
    /// The note's published name (alias or short ID) and creation time.
    pub(super) public_id: String,
    pub(super) created: String,
    /// BLAKE3 of the agreed text, which is stored under that name.
    pub(super) base: String,
    /// With `links = "translate"`: BLAKE3 of the text HedgeDoc held when
    /// `base` was agreed (stored like it), when it differs from `base`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) remote_base: Option<String>,
    /// Where the two agreed texts differ (rendered links).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) spans: Vec<hedgesync_core::translate::Span>,
    /// With `remote_metadata = "managed"`: HedgeDoc's block, kept out of
    /// both bases.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) metadata: Option<super::metadata::ManagedMetadata>,
}

fn state_relative(route: &str) -> PathBuf {
    Path::new("integrations")
        .join("hedgedoc")
        .join(format!("{route}.json"))
}

fn bases_relative(route: &str) -> PathBuf {
    Path::new("integrations")
        .join("hedgedoc")
        .join(format!("{route}.bases"))
}

pub(super) fn load_state(paths: &VaultPaths, route: &str) -> Result<Option<RouteState>, AppError> {
    let path = crate::device_state::readable_path(paths, &state_relative(route))?;
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(AppError::operation(error)),
    };
    let invalid = |problem: String| {
        AppError::operation_with_code(
            "route_state_invalid",
            format!(
                "HedgeDoc route state at {} {problem}; nothing was changed",
                path.display()
            ),
        )
    };
    let state: RouteState = serde_json::from_slice(&bytes)
        .map_err(|error| invalid(format!("is malformed ({error})")))?;
    if state.version != STATE_VERSION {
        return Err(invalid(format!(
            "has unsupported version {}",
            state.version
        )));
    }
    Ok(Some(state))
}

pub(super) fn save_state(
    paths: &VaultPaths,
    route: &str,
    state: &RouteState,
) -> Result<(), AppError> {
    let path = crate::device_state::path(paths, &state_relative(route))?;
    let bytes = serde_json::to_vec_pretty(state).map_err(AppError::operation)?;
    crate::durable_file::replace(&path, &bytes)?;
    let bases = crate::device_state::path(paths, &bases_relative(route))?;
    let referenced = state
        .notes
        .values()
        .flat_map(|mapping| [Some(mapping.base.clone()), mapping.remote_base.clone()])
        .flatten()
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

pub(super) fn store_base(paths: &VaultPaths, route: &str, text: &str) -> Result<String, AppError> {
    let hash = local_hash(text.as_bytes());
    let path = crate::device_state::path(paths, &bases_relative(route))?.join(&hash);
    if !path.exists() {
        crate::durable_file::replace(&path, text.as_bytes())?;
    }
    Ok(hash)
}

/// The stored base, or `None` when it is missing or damaged, in which case
/// the route treats the note as never synced.
pub(super) fn load_base(
    paths: &VaultPaths,
    route: &str,
    hash: &str,
) -> Result<Option<String>, AppError> {
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let path = crate::device_state::path(paths, &bases_relative(route))?.join(hash);
    match std::fs::read(&path) {
        Ok(bytes) if local_hash(&bytes) == hash => Ok(String::from_utf8(bytes).ok()),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(AppError::operation(error)),
    }
}

/// The number of notes a route's state records, for `integration status`.
///
/// # Errors
///
/// When the state cannot be read.
pub fn bound_note_count(paths: &VaultPaths, route: &str) -> Result<usize, AppError> {
    Ok(load_state(paths, route)?.map_or(0, |state| state.notes.len()))
}

pub(super) fn local_hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// The route's mappings as binding projection entries
/// (`crate::binding_graph`): each HedgeDoc note URL with the vault note it
/// is synced with, `relation` taken from the route's direction.
pub(crate) fn route_bindings(
    paths: &VaultPaths,
    route: &str,
    relation: vulcan_core::bindings::BindingRelation,
) -> Result<Vec<crate::binding_graph::RouteBinding>, AppError> {
    let Some(state) = load_state(paths, route)? else {
        return Ok(Vec::new());
    };
    Ok(state
        .notes
        .into_iter()
        .map(|(url, mapping)| crate::binding_graph::RouteBinding {
            local_path: mapping.local_path,
            remote_id: url,
            remote_type: "note",
            relation,
            resolved: serde_json::json!({
                "public_id": mapping.public_id,
                "created": mapping.created,
            }),
            issues: Vec::new(),
        })
        .collect())
}
