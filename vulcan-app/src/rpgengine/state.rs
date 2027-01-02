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
    /// The API version the state was last synced over; absent for v1. A
    /// cursor or revision of one version means nothing to the other, so a
    /// route that changes version lists the wiki again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) api: Option<u32>,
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
    /// Pushed notes by vault path: the pages the vault leads.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) pushed: BTreeMap<String, PushMapping>,
    /// Notes whose pages were detached from a push route: never pushed
    /// again, so the app keeps the page and no duplicate is made.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) push_detached: BTreeSet<String>,
    /// Files pulled pages name, by hash (`blake3:<hex>`): the vault path
    /// each was written to.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) files: BTreeMap<String, String>,
}

impl RouteState {
    /// The API version the state was last synced over.
    pub(super) fn api_version(&self) -> u32 {
        self.api.unwrap_or(super::API_VERSION)
    }

    /// Records `version` as the one the state is synced over.
    pub(super) fn set_api_version(&mut self, version: u32) {
        self.api = (version != super::API_VERSION).then_some(version);
    }

    pub(super) fn new(base_url: &str, wiki: &str) -> Self {
        Self {
            version: STATE_VERSION,
            base_url: base_url.to_string(),
            wiki: wiki.to_string(),
            api: None,
            integration: None,
            cursor: None,
            remote: BTreeMap::new(),
            pages: BTreeMap::new(),
            detached: BTreeSet::new(),
            pushed: BTreeMap::new(),
            push_detached: BTreeSet::new(),
            files: BTreeMap::new(),
        }
    }
}

/// A pushed note's page: its id and what was last agreed with rpg-engine.
/// Fields the vault sent last are compared with the note's, never with
/// the page's, so a GM's move or rename in the app stands until the vault
/// changes that field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[allow(clippy::struct_excessive_bools)]
pub(super) struct PushMapping {
    /// The page's id: a `UUIDv7` the route chose.
    pub(super) id: String,
    /// Whether the server confirmed the page. The id is saved before the
    /// create is sent, so a run cut short retries with the same id and the
    /// server replays instead of making a second page.
    #[serde(default)]
    pub(super) created: bool,
    /// The page this one replaces, while that replace is unconfirmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) replaces: Option<String>,
    /// The revision and canonical hash last agreed.
    #[serde(default)]
    pub(super) rev: String,
    #[serde(default)]
    pub(super) hash: String,
    /// What the vault last sent: parent id, audience word, title, type.
    #[serde(default)]
    pub(super) parent: String,
    #[serde(default)]
    pub(super) audience: String,
    /// The page's computed readers then (`all` or `restricted`), which
    /// decides whether a change widens it.
    #[serde(default)]
    pub(super) readers: String,
    #[serde(default)]
    pub(super) title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) page_type: Option<String>,
    /// BLAKE3 of the Markdown last sent (the note's projection, links by
    /// id), and the file hashes it named.
    #[serde(default)]
    pub(super) sent: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) files: Vec<String>,
    /// Files named whose bytes are not up yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) files_pending: bool,
    /// Someone edited the page in the app since it was agreed: a push of
    /// a changed note is sent to record the conflict, never to overwrite.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) remote_edited: bool,
    /// The projection a 412 refused, so it is not sent again before the
    /// conflict is settled or the note changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) refused: Option<String>,
    /// The projection the app declined ("Keep mine"): not pushed again
    /// until the note changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) declined: Option<String>,
    /// A GM made the page App leads: the route stops pushing it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) app_leads: bool,
    /// The page went to the trash outside this route: not made again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) deleted: bool,
    /// v2 `properties`: the hash of the props last sent (with the entity id
    /// the server kept), so unchanged props are not sent again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) props_sent: Option<String>,
    /// The props hash the server last answered: the next props write's
    /// `base.props_hash`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) props_hash: Option<String>,
    /// The note name the server holds: the next rename's `base.note_name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) note_name: Option<String>,
    /// The page's entity id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) entity_id: Option<String>,
    /// References a pull left out of the note (the page was adopted from
    /// a pull route), by path: put back into every props write.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) withheld: BTreeMap<String, String>,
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
    /// The files themselves; empty in state written before pulls fetched
    /// files, which refetches such a page once.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) file_refs: Vec<super::PageFile>,
    /// v2 `properties`: the page's entity id, so references to it resolve
    /// to its note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) entity_id: Option<String>,
    /// v2 `properties`: the props hash, in the listing's short form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) props_hash: Option<String>,
    /// v2 `properties`: the vault note's name, on the GMs' route only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) note_name: Option<String>,
    /// Whether a vault leads the page (bound in `vault` mode); a pull
    /// reports note names back only for pages the app leads.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) vault_leads: bool,
}

/// A props hash in the listing's short form (`p` and 22 characters of
/// base64url), whichever form rpg-engine gave (RFC 0003 §6.1).
pub(super) fn short_props_hash(hash: &str) -> String {
    use base64::Engine as _;
    let Some(hex) = hash.strip_prefix("sha256:") else {
        return hash.to_string();
    };
    let bytes = (0..hex.len() / 2)
        .filter_map(|index| u8::from_str_radix(hex.get(index * 2..index * 2 + 2)?, 16).ok())
        .collect::<Vec<_>>();
    if bytes.len() != 32 {
        return hash.to_string();
    }
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    format!("p{}", &encoded[..22])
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
            file_refs: entry.files.clone(),
            entity_id: entry.entity_id.clone(),
            props_hash: entry.props_hash.as_deref().map(short_props_hash),
            note_name: entry.note_name.clone(),
            vault_leads: entry.mode.as_deref() == Some("vault"),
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
    /// local edits were merged). See [`Mapping::unedited`].
    pub(super) local_hash: String,
    /// v2 `properties`: the props last pulled, stored under their BLAKE3,
    /// and their short props hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) props: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) props_hash: Option<String>,
    /// References the note leaves out because the vault has no note for
    /// their page, by path, with the stored value as JSON (RFC 0001 §4.4).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) withheld: BTreeMap<String, String>,
}

impl Mapping {
    /// Whether the note holds nothing but what rpg-engine sent. A note last
    /// written by a merge still holds local edits, so it never counts.
    pub(super) fn unedited(&self, local: Option<&str>) -> bool {
        self.base == self.local_hash && local == Some(self.local_hash.as_str())
    }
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
        .flat_map(|mapping| {
            [mapping.body.clone(), mapping.base.clone()]
                .into_iter()
                .chain(mapping.props.clone())
        })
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
    Ok(load_state(paths, route)?.map_or(0, |state| state.pages.len() + state.pushed.len()))
}

/// The vault notes route `route` pulls, which no push route may publish:
/// a page the app leads is handed to the vault only by adopting it.
///
/// # Errors
///
/// When the route state is malformed.
pub fn pulled_note_paths(paths: &VaultPaths, route: &str) -> Result<BTreeSet<String>, AppError> {
    Ok(
        load_state(paths, route)?.map_or_else(BTreeSet::new, |state| {
            state
                .pages
                .into_values()
                .map(|mapping| mapping.local_path)
                .collect()
        }),
    )
}

/// The notes pull route `route` keeps, by page id.
///
/// # Errors
///
/// When the route state is malformed.
pub fn pulled_page_paths(
    paths: &VaultPaths,
    route: &str,
) -> Result<std::collections::BTreeMap<String, String>, AppError> {
    Ok(
        load_state(paths, route)?.map_or_else(Default::default, |state| {
            state
                .pages
                .into_iter()
                .map(|(id, mapping)| (id, mapping.local_path))
                .collect()
        }),
    )
}

/// The pages push route `route` made, by note path: the page id of each
/// note the route pushed.
///
/// # Errors
///
/// When the route state is malformed.
pub fn pushed_page_ids(
    paths: &VaultPaths,
    route: &str,
) -> Result<std::collections::BTreeMap<String, String>, AppError> {
    Ok(
        load_state(paths, route)?.map_or_else(Default::default, |state| {
            state
                .pushed
                .into_iter()
                .filter(|(_, mapping)| mapping.created)
                .map(|(path, mapping)| (path, mapping.id))
                .collect()
        }),
    )
}

/// The route's pages as binding projection entries
/// (`crate::binding_graph`): pulled pages as imports, pushed notes as
/// publications. A pushed page someone edited in the app, or whose push
/// the server refused, waits on a conflict; one trashed outside the route
/// is stale.
pub(crate) fn route_bindings(
    paths: &VaultPaths,
    route: &str,
) -> Result<Vec<crate::binding_graph::RouteBinding>, AppError> {
    use vulcan_core::bindings::{BindingIssue, BindingRelation};
    let Some(state) = load_state(paths, route)? else {
        return Ok(Vec::new());
    };
    let page_type = |id: &str| {
        state
            .remote
            .get(id)
            .map(|page| page.page_type.clone())
            .filter(|page_type| !page_type.is_empty())
    };
    let title = |id: &str| state.remote.get(id).map(|page| page.title.clone());
    let mut bindings: Vec<crate::binding_graph::RouteBinding> = state
        .pages
        .iter()
        .map(|(id, mapping)| crate::binding_graph::RouteBinding {
            local_path: mapping.local_path.clone(),
            remote_id: id.clone(),
            remote_type: "page",
            relation: BindingRelation::Import,
            resolved: serde_json::json!({
                "rev": mapping.rev,
                "title": title(id),
                "page_type": page_type(id),
            }),
            issues: Vec::new(),
        })
        .collect();
    for (path, pushed) in &state.pushed {
        let mut issues = Vec::new();
        if pushed.remote_edited || pushed.refused.is_some() {
            issues.push(BindingIssue::PendingConflict);
        }
        if pushed.deleted {
            issues.push(BindingIssue::StaleBinding);
        }
        bindings.push(crate::binding_graph::RouteBinding {
            local_path: path.clone(),
            remote_id: pushed.id.clone(),
            remote_type: "page",
            relation: BindingRelation::Publication,
            resolved: serde_json::json!({
                "rev": pushed.rev,
                "title": pushed.title,
                "created": pushed.created,
                "app_leads": pushed.app_leads,
            }),
            issues,
        });
    }
    Ok(bindings)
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
                props: None,
                props_hash: None,
                withheld: BTreeMap::new(),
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
