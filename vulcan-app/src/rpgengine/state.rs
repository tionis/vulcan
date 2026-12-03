//! Durable rpg-engine route state: the feed cursor, the wiki's pages as the
//! route last saw them, and per pulled page the vault note it maps to, the
//! revision and canonical hash last agreed, and two content-addressed texts:
//! the page's canonical Markdown (so a title, type, or audience change
//! re-renders without a fetch) and the note text last written (the diff3
//! base for local edits).
//!
//! State lives in the vault's operational state directory
//! (`integrations/rpgengine/<route>.json`, texts in `<route>.bases/`), outside
//! the rebuildable cache, bound to the base URL and the wiki. No rpg-engine
//! id is ever written into a note.

use crate::AppError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use vulcan_core::paths::secure_read;
use vulcan_core::VaultPaths;

pub(super) const STATE_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct RouteState {
    pub(super) version: u32,
    pub(super) base_url: String,
    pub(super) wiki: String,
    /// The integration the route's token belongs to, for dropping echoes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) integration: Option<String>,
    /// The feed cursor to follow from; `None` lists the wiki again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) cursor: Option<String>,
    /// Every page the token reads, as of `cursor`.
    #[serde(default)]
    pub(super) remote: BTreeMap<String, RemotePage>,
    /// Pulled pages by id.
    #[serde(default)]
    pub(super) pages: BTreeMap<String, Mapping>,
    /// Pages detached from this route's integration: never pulled again.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) detached: BTreeSet<String>,
}

impl RouteState {
    pub(super) fn new(base_url: &str, wiki: &str) -> Self {
        Self {
            version: STATE_VERSION,
            base_url: base_url.to_string(),
            wiki: wiki.to_string(),
            integration: None,
            cursor: None,
            remote: BTreeMap::new(),
            pages: BTreeMap::new(),
            detached: BTreeSet::new(),
        }
    }
}

/// A page as the listing or the feed last described it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct RemotePage {
    pub(super) parent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) shelf: Option<String>,
    pub(super) title: String,
    #[serde(default, rename = "type")]
    pub(super) page_type: String,
    #[serde(default)]
    pub(super) audience: String,
    #[serde(default)]
    pub(super) readers: String,
    pub(super) rev: String,
    pub(super) hash: String,
    /// How many files the page names.
    #[serde(default)]
    pub(super) files: usize,
}

impl From<&super::PageEntry> for RemotePage {
    fn from(entry: &super::PageEntry) -> Self {
        Self {
            parent: entry.parent.clone(),
            shelf: entry.shelf.clone(),
            title: entry.title.clone(),
            page_type: entry.page_type.clone(),
            audience: entry.audience.clone(),
            readers: entry.readers.clone(),
            rev: entry.rev.clone(),
            hash: entry.hash.clone(),
            files: entry.files.len(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Mapping {
    pub(super) local_path: String,
    /// The revision and canonical hash last pulled.
    pub(super) rev: String,
    pub(super) hash: String,
    /// BLAKE3 of the canonical Markdown last pulled, stored under that name.
    pub(super) body: String,
    /// BLAKE3 of the note the page rendered to when last pulled, stored
    /// under that name: the diff3 base for local edits.
    pub(super) base: String,
    /// BLAKE3 of the note bytes last written or adopted (the merge, when
    /// local edits were merged): a note still at it is unedited.
    pub(super) local_hash: String,
}

pub(super) fn state_relative(route: &str) -> PathBuf {
    Path::new("integrations")
        .join("rpgengine")
        .join(format!("{route}.json"))
}

fn texts_relative(route: &str) -> PathBuf {
    Path::new("integrations")
        .join("rpgengine")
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
                "rpg-engine route state at {} {problem}; nothing was changed",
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
    // Drop texts nothing refers to any more.
    let texts = crate::device_state::path(paths, &texts_relative(route))?;
    let referenced = state
        .pages
        .values()
        .flat_map(|mapping| [mapping.body.clone(), mapping.base.clone()])
        .collect::<BTreeSet<_>>();
    if let Ok(entries) = std::fs::read_dir(&texts) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !referenced.contains(&name) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    Ok(())
}

/// Stores `text` under its BLAKE3 and returns the name.
pub(super) fn store_text(paths: &VaultPaths, route: &str, text: &str) -> Result<String, AppError> {
    let hash = local_hash(text.as_bytes());
    let path = crate::device_state::path(paths, &texts_relative(route))?.join(&hash);
    if !path.exists() {
        crate::durable_file::replace(&path, text.as_bytes())?;
    }
    Ok(hash)
}

/// The text stored under `hash`, if it is there and intact.
pub(super) fn load_text(
    paths: &VaultPaths,
    route: &str,
    hash: &str,
) -> Result<Option<String>, AppError> {
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let path = crate::device_state::path(paths, &texts_relative(route))?.join(hash);
    match std::fs::read(&path) {
        Ok(bytes) if local_hash(&bytes) == hash => Ok(String::from_utf8(bytes).ok()),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(AppError::operation(error)),
    }
}

pub(super) fn local_hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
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

/// How many pages route `route` maps to notes, for `integration status`.
///
/// # Errors
///
/// When the route state is malformed.
pub fn mapped_page_count(paths: &VaultPaths, route: &str) -> Result<usize, AppError> {
    Ok(load_state(paths, route)?.map_or(0, |state| state.pages.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_round_trips_and_unreferenced_texts_are_dropped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(paths.vulcan_dir()).expect("vulcan dir");
        let kept = store_text(&paths, "wiki", "kept\n").expect("store");
        let dropped = store_text(&paths, "wiki", "dropped\n").expect("store");
        let mut state = RouteState::new("https://rpg.example", "w1");
        state.cursor = Some("c1".to_string());
        state.pages.insert(
            "p1".to_string(),
            Mapping {
                local_path: "Review/Page.md".to_string(),
                rev: "r1".to_string(),
                hash: "sha256:aa".to_string(),
                body: kept.clone(),
                base: kept.clone(),
                local_hash: local_hash(b"kept\n"),
            },
        );
        save_state(&paths, "wiki", &state).expect("save");
        assert_eq!(load_state(&paths, "wiki").expect("load"), Some(state));
        assert_eq!(
            load_text(&paths, "wiki", &kept).expect("load"),
            Some("kept\n".to_string())
        );
        assert_eq!(load_text(&paths, "wiki", &dropped).expect("load"), None);
        assert_eq!(mapped_page_count(&paths, "wiki").expect("count"), 1);
    }

    #[test]
    fn a_state_of_another_version_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(paths.vulcan_dir()).expect("vulcan dir");
        let mut state = RouteState::new("https://rpg.example", "w1");
        state.version = 99;
        save_state(&paths, "wiki", &state).expect("save");
        let error = load_state(&paths, "wiki").unwrap_err();
        assert!(error.message().contains("unsupported version"), "{error:?}");
    }
}
