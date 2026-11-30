//! Pulling a SilverBullet folder into a vault folder (roadmap SB.5.2).
//!
//! One `/.fs` listing plans the run. Bodies are fetched only for files that
//! are new or whose `lastModified` or `size` changed, and each body is
//! checked against its revision. Pages pass through the inbound transforms
//! (SilverBullet admonitions become callouts) and are merged with local
//! edits by diff3 against the base the route last wrote. A live run takes a
//! second listing under the vault write lock and refuses to write if the
//! space changed meanwhile, then rechecks every local file it will replace.
//!
//! Route state lives outside the cache in the vault's operational state
//! (`integrations/silverbullet/<route>.json`, with content-addressed bases
//! beside it): remote identity is the space URL plus the page path.

use super::{is_space_control_path, SpaceApi, SpaceError, SpaceFileMeta};
use crate::AppError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use unicode_normalization::UnicodeNormalization;
use vulcan_core::paths::{secure_read, secure_write};
use vulcan_core::VaultPaths;

const STATE_VERSION: u32 = 1;

/// Who wins when the space and the vault both changed a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpacePullAuthority {
    /// The space's version replaces local edits that do not merge.
    Remote,
    /// Overlapping edits stop the run before anything is written.
    Review,
}

/// What happens to a pulled file whose remote file is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpaceMissingPolicy {
    /// Keep the local file and forget the mapping.
    Retain,
    /// Move an unedited local file under this vault folder.
    Archive(String),
}

/// One pull of one route.
#[derive(Debug, Clone)]
pub struct SpacePullRequest<'a> {
    /// The route, which names the state.
    pub route: &'a str,
    /// The normalized space URL the state is bound to.
    pub space_url: &'a str,
    /// The space folder pulled; the whole space when `None`.
    pub remote_root: Option<&'a str>,
    /// The vault folder files land in.
    pub local_root: &'a str,
    /// Space paths (or folders) left out.
    pub excluded: &'a [String],
    pub authority: SpacePullAuthority,
    pub missing: SpaceMissingPolicy,
    /// Follow a remote rename with a link-rewriting local move.
    pub apply_remote_moves: bool,
    pub max_files: usize,
    /// The most body bytes one run fetches.
    pub max_content_bytes: u64,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpacePullActionKind {
    /// A new remote file is written locally.
    Create,
    /// A remote change replaces an unedited local file.
    Update,
    /// A remote change merged cleanly with local edits.
    Merge,
    /// The local file already matches; only the mapping is recorded.
    Adopt,
    /// A remote rename is followed locally.
    Move,
    /// Both sides changed and the edits overlap, or a local file is in the
    /// way; nothing is written for it.
    Conflict,
    /// Under remote authority, a conflicting local file is replaced.
    Overwrite,
    /// The remote file is gone; the local file stays.
    Retain,
    /// The remote file is gone; the local file moves to the archive.
    Archive,
}

/// One planned or applied change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpacePullAction {
    pub kind: SpacePullActionKind,
    /// The space path (the old one, for a move or a missing file).
    pub remote_path: String,
    pub local_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_local_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Something in a pulled page the route kept as it was or converted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpacePullDiagnostic {
    pub remote_path: String,
    /// `admonition`, `space-lua`, `space-style`, `expression`,
    /// `baked-section`, `non-utf8-page`, or `path-collision`.
    pub kind: String,
    pub message: String,
}

/// What a pull planned or did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpacePullReport {
    pub route: String,
    pub space_url: String,
    pub server_version: String,
    pub dry_run: bool,
    /// Whether the vault was changed.
    pub applied: bool,
    pub remote_files: usize,
    pub unchanged: usize,
    pub created: usize,
    pub updated: usize,
    pub merged: usize,
    pub adopted: usize,
    pub moved: usize,
    pub conflicts: usize,
    pub overwritten: usize,
    pub retained: usize,
    pub archived: usize,
    pub actions: Vec<SpacePullAction>,
    pub diagnostics: Vec<SpacePullDiagnostic>,
}

impl SpacePullReport {
    /// The vault paths a live run wrote, moved, or archived.
    #[must_use]
    pub fn changed_paths(&self) -> Vec<String> {
        let mut changed = BTreeSet::new();
        for action in &self.actions {
            match action.kind {
                SpacePullActionKind::Create
                | SpacePullActionKind::Update
                | SpacePullActionKind::Merge
                | SpacePullActionKind::Overwrite => {
                    changed.insert(action.local_path.clone());
                }
                SpacePullActionKind::Move | SpacePullActionKind::Archive => {
                    changed.insert(action.local_path.clone());
                    changed.extend(action.from_local_path.clone());
                }
                SpacePullActionKind::Adopt
                | SpacePullActionKind::Conflict
                | SpacePullActionKind::Retain => {}
            }
        }
        changed.into_iter().collect()
    }

    /// How many vault files the run writes, moves, or archives.
    #[must_use]
    pub fn changes(&self) -> usize {
        self.created + self.updated + self.merged + self.moved + self.overwritten + self.archived
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PullState {
    version: u32,
    space_url: String,
    #[serde(default)]
    server_version: String,
    #[serde(default)]
    files: BTreeMap<String, Mapping>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Mapping {
    local_path: String,
    /// The remote revision last agreed.
    revision: String,
    last_modified: i64,
    size: u64,
    #[serde(default)]
    content_type: String,
    /// BLAKE3 of the bytes the route last wrote or adopted locally.
    local_hash: String,
    /// BLAKE3 of the transformed remote page last agreed, whose text is the
    /// diff3 base; pages only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base: Option<String>,
}

fn state_relative(route: &str) -> PathBuf {
    Path::new("integrations")
        .join("silverbullet")
        .join(format!("{route}.json"))
}

fn bases_relative(route: &str) -> PathBuf {
    Path::new("integrations")
        .join("silverbullet")
        .join(format!("{route}.bases"))
}

fn load_state(paths: &VaultPaths, route: &str) -> Result<Option<PullState>, AppError> {
    let path = crate::device_state::readable_path(paths, &state_relative(route))?;
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(AppError::operation(error)),
    };
    let state: PullState = serde_json::from_slice(&bytes).map_err(|error| {
        AppError::operation_with_code(
            "silverbullet_state_invalid",
            format!(
                "SilverBullet route state at {} is malformed ({error}); nothing was changed",
                path.display()
            ),
        )
    })?;
    if state.version != STATE_VERSION {
        return Err(AppError::operation_with_code(
            "silverbullet_state_invalid",
            format!(
                "SilverBullet route state at {} has unsupported version {}; nothing was changed",
                path.display(),
                state.version
            ),
        ));
    }
    Ok(Some(state))
}

fn save_state(paths: &VaultPaths, route: &str, state: &PullState) -> Result<(), AppError> {
    let path = crate::device_state::path(paths, &state_relative(route))?;
    let bytes = serde_json::to_vec_pretty(state).map_err(AppError::operation)?;
    crate::durable_file::replace(&path, &bytes)?;
    // Drop bases nothing refers to any more.
    let bases = crate::device_state::path(paths, &bases_relative(route))?;
    let referenced = state
        .files
        .values()
        .filter_map(|mapping| mapping.base.clone())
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

fn store_base(paths: &VaultPaths, route: &str, text: &str) -> Result<String, AppError> {
    let hash = local_hash(text.as_bytes());
    let path = crate::device_state::path(paths, &bases_relative(route))?.join(&hash);
    if !path.exists() {
        crate::durable_file::replace(&path, text.as_bytes())?;
    }
    Ok(hash)
}

fn load_base(paths: &VaultPaths, route: &str, hash: &str) -> Result<Option<String>, AppError> {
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

/// The number of files a route's state maps, for `integration status`.
///
/// # Errors
///
/// When the state cannot be read.
pub fn pulled_file_count(paths: &VaultPaths, route: &str) -> Result<usize, AppError> {
    Ok(load_state(paths, route)?.map_or(0, |state| state.files.len()))
}

fn local_hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn is_page(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

fn read_local(paths: &VaultPaths, path: &str) -> Result<Option<Vec<u8>>, AppError> {
    match secure_read(paths.vault_root(), Path::new(path)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(AppError::operation(format!(
            "failed to read `{path}`: {error}"
        ))),
    }
}

/// The space path below `root`, if `name` lies there.
fn relative_to_root<'a>(name: &'a str, root: Option<&str>) -> Option<&'a str> {
    match root
        .map(|root| root.trim_matches('/'))
        .filter(|root| !root.is_empty())
    {
        None => Some(name),
        Some(root) => name
            .strip_prefix(root)
            .and_then(|rest| rest.strip_prefix('/'))
            .filter(|rest| !rest.is_empty()),
    }
}

fn is_excluded(name: &str, excluded: &[String]) -> bool {
    excluded.iter().any(|pattern| {
        let pattern = pattern.trim_matches('/');
        !pattern.is_empty()
            && (name == pattern
                || name
                    .strip_prefix(pattern)
                    .is_some_and(|rest| rest.starts_with('/')))
    })
}

/// A vault path for a space path: NFC, and characters other filesystems
/// refuse replaced by `_`.
fn portable_path(local_root: &str, relative: &str) -> String {
    let relative = relative
        .nfc()
        .map(|character| match character {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
            other => other,
        })
        .collect::<String>();
    let root = local_root.trim_matches('/');
    if root.is_empty() {
        relative
    } else {
        format!("{root}/{relative}")
    }
}

fn collision_key(path: &str) -> String {
    path.nfc().collect::<String>().to_lowercase()
}

/// `stem-<hash of the remote path>.ext`, stable for the remote path.
fn collision_path(path: &str, remote_path: &str) -> String {
    let suffix = &local_hash(remote_path.as_bytes())[..8];
    match path.rsplit_once('/') {
        Some((folder, name)) => format!("{folder}/{}", suffixed(name, suffix)),
        None => suffixed(path, suffix),
    }
}

fn suffixed(name: &str, suffix: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => format!("{stem}-{suffix}.{extension}"),
        _ => format!("{name}-{suffix}"),
    }
}

const ADMONITION_TYPES: &[&str] = &[
    "note",
    "warning",
    "danger",
    "success",
    "info",
    "tip",
    "question",
    "example",
    "quote",
    "abstract",
    "todo",
    "failure",
    "bug",
    "important",
    "caution",
];

/// The inbound transforms: SilverBullet admonitions (`> **note** Title`)
/// become callouts (`> [!note] Title`). Space Lua, Space Style, `${…}`
/// expressions, and baked sections are kept byte for byte and reported.
fn transform_inbound(
    remote_path: &str,
    text: &str,
    diagnostics: &mut Vec<SpacePullDiagnostic>,
) -> String {
    let mut output = String::with_capacity(text.len());
    let mut fence: Option<String> = None;
    let mut previous_quoted = false;
    let mut converted = 0;
    let mut kinds = BTreeSet::new();
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if let Some(open) = &fence {
            if trimmed.starts_with(open.as_str()) {
                fence = None;
            }
            output.push_str(line);
            previous_quoted = false;
            continue;
        }
        if let Some(marker) = ["```", "~~~"]
            .into_iter()
            .find(|marker| trimmed.starts_with(marker))
        {
            let info = trimmed[marker.len()..].trim();
            match info.split_whitespace().next() {
                Some("space-lua") => {
                    kinds.insert("space-lua");
                }
                Some("space-style") => {
                    kinds.insert("space-style");
                }
                _ => {}
            }
            fence = Some(
                trimmed
                    .chars()
                    .take_while(|c| *c == '`' || *c == '~')
                    .collect(),
            );
            output.push_str(line);
            previous_quoted = false;
            continue;
        }
        if line.contains("${") {
            kinds.insert("expression");
        }
        if trimmed.starts_with("<!--#") {
            kinds.insert("baked-section");
        }
        let quoted = trimmed.starts_with('>');
        if quoted && !previous_quoted {
            if let Some(callout) = admonition_to_callout(line) {
                output.push_str(&callout);
                converted += 1;
                previous_quoted = true;
                continue;
            }
        }
        previous_quoted = quoted;
        output.push_str(line);
    }
    if converted > 0 {
        diagnostics.push(SpacePullDiagnostic {
            remote_path: remote_path.to_string(),
            kind: "admonition".to_string(),
            message: format!("converted {converted} SilverBullet admonition(s) to callouts"),
        });
    }
    for kind in kinds {
        let what = match kind {
            "space-lua" => "Space Lua blocks",
            "space-style" => "Space Style blocks",
            "expression" => "`${…}` expressions",
            _ => "baked sections",
        };
        diagnostics.push(SpacePullDiagnostic {
            remote_path: remote_path.to_string(),
            kind: kind.to_string(),
            message: format!("kept {what} as text; Vulcan never runs them"),
        });
    }
    output
}

fn admonition_to_callout(line: &str) -> Option<String> {
    let indent = &line[..line.len() - line.trim_start().len()];
    let rest = line.trim_start().strip_prefix('>')?;
    let rest = rest.strip_prefix(' ').unwrap_or(rest);
    let body = rest.strip_prefix("**")?;
    let (kind, after) = body.split_once("**")?;
    let lowered = kind.to_ascii_lowercase();
    if !ADMONITION_TYPES.contains(&lowered.as_str()) {
        return None;
    }
    let after = after.strip_prefix(' ').unwrap_or(after);
    let separator = if after.trim().is_empty() { "" } else { " " };
    Some(format!("{indent}> [!{lowered}]{separator}{after}"))
}

/// A change the apply phase makes.
enum Planned {
    Write {
        remote: SpaceFileMeta,
        revision: String,
        local_path: String,
        bytes: Vec<u8>,
        /// The transformed remote page, the next diff3 base.
        base_text: Option<String>,
        /// What the local file must still be when the change applies.
        expected_local: Option<String>,
    },
    Move {
        remote: SpaceFileMeta,
        old_remote: String,
        from: String,
        to: String,
        expected_local: String,
    },
    Archive {
        old_remote: String,
        from: String,
        to: String,
        expected_local: String,
    },
    Forget {
        old_remote: String,
    },
    Refresh {
        remote: SpaceFileMeta,
    },
}

struct Plan {
    report: SpacePullReport,
    changes: Vec<Planned>,
    listing: Vec<SpaceFileMeta>,
    state: PullState,
}

fn selected_listing(
    listing: Vec<SpaceFileMeta>,
    request: &SpacePullRequest<'_>,
) -> Result<Vec<SpaceFileMeta>, AppError> {
    let mut selected = listing
        .into_iter()
        .filter(|file| {
            relative_to_root(&file.name, request.remote_root).is_some_and(|relative| {
                !is_space_control_path(relative)
                    && !is_space_control_path(&file.name)
                    && !is_excluded(&file.name, request.excluded)
            })
        })
        .collect::<Vec<_>>();
    selected.sort_by(|left, right| left.name.cmp(&right.name));
    if selected.len() > request.max_files {
        return Err(AppError::operation_with_code(
            "silverbullet_too_large",
            format!(
                "the SilverBullet folder holds {} files, more than the route's limit of {}",
                selected.len(),
                request.max_files
            ),
        ));
    }
    Ok(selected)
}

#[allow(clippy::too_many_lines)]
fn plan_pull(
    paths: &VaultPaths,
    space: &dyn SpaceApi,
    request: &SpacePullRequest<'_>,
    server_version: String,
) -> Result<Plan, AppError> {
    let state = load_state(paths, request.route)?.unwrap_or_else(|| PullState {
        version: STATE_VERSION,
        space_url: request.space_url.to_string(),
        server_version: server_version.clone(),
        files: BTreeMap::new(),
    });
    if state.space_url != request.space_url && !state.files.is_empty() {
        return Err(AppError::operation_with_code(
            "silverbullet_state_invalid",
            format!(
                "route `{}` was pulled from {}, not {}; remove its state to bind it to the new space",
                request.route, state.space_url, request.space_url
            ),
        ));
    }
    let listing = selected_listing(space.list()?, request)?;
    let mut report = SpacePullReport {
        route: request.route.to_string(),
        space_url: request.space_url.to_string(),
        server_version,
        dry_run: request.dry_run,
        applied: false,
        remote_files: listing.len(),
        unchanged: 0,
        created: 0,
        updated: 0,
        merged: 0,
        adopted: 0,
        moved: 0,
        conflicts: 0,
        overwritten: 0,
        retained: 0,
        archived: 0,
        actions: Vec::new(),
        diagnostics: Vec::new(),
    };

    // Local paths, keeping each mapped file's path and suffixing new ones
    // that would collide on a case-insensitive or normalizing filesystem.
    let mut claimed = state
        .files
        .iter()
        .filter(|(remote, _)| listing.iter().any(|file| &file.name == *remote))
        .map(|(_, mapping)| collision_key(&mapping.local_path))
        .collect::<BTreeSet<_>>();
    let mut local_paths = BTreeMap::new();
    for file in &listing {
        if let Some(mapping) = state.files.get(&file.name) {
            local_paths.insert(file.name.clone(), mapping.local_path.clone());
            continue;
        }
        let relative = relative_to_root(&file.name, request.remote_root).unwrap_or(&file.name);
        let mut path = portable_path(request.local_root, relative);
        if !claimed.insert(collision_key(&path)) {
            path = collision_path(&path, &file.name);
            claimed.insert(collision_key(&path));
            report.diagnostics.push(SpacePullDiagnostic {
                remote_path: file.name.clone(),
                kind: "path-collision".to_string(),
                message: format!(
                    "another remote file claims the same local name; pulled as `{path}`"
                ),
            });
        }
        local_paths.insert(file.name.clone(), path);
    }

    let present = listing
        .iter()
        .map(|file| file.name.as_str())
        .collect::<BTreeSet<_>>();
    let mut gone = state
        .files
        .iter()
        .filter(|(remote, _)| !present.contains(remote.as_str()))
        .map(|(remote, mapping)| (remote.clone(), mapping.clone()))
        .collect::<BTreeMap<_, _>>();

    let mut changes = Vec::new();
    let mut fetched_bytes = 0_u64;
    for file in &listing {
        let local_path = local_paths[&file.name].clone();
        let mapping = state.files.get(&file.name);
        if mapping.is_some_and(|mapping| {
            mapping.last_modified == file.last_modified && mapping.size == file.size
        }) {
            report.unchanged += 1;
            continue;
        }
        fetched_bytes = fetched_bytes.saturating_add(file.size);
        if fetched_bytes > request.max_content_bytes {
            return Err(SpaceError::TooLarge {
                limit: request.max_content_bytes,
            }
            .into());
        }
        let remote = space.read(&file.name)?;
        if mapping.is_some_and(|mapping| mapping.revision == remote.revision) {
            report.unchanged += 1;
            changes.push(Planned::Refresh {
                remote: file.clone(),
            });
            continue;
        }
        let page_text = if is_page(&file.name) {
            if let Ok(text) = std::str::from_utf8(&remote.bytes) {
                Some(transform_inbound(&file.name, text, &mut report.diagnostics))
            } else {
                report.diagnostics.push(SpacePullDiagnostic {
                    remote_path: file.name.clone(),
                    kind: "non-utf8-page".to_string(),
                    message: "the page is not UTF-8; pulled byte for byte".to_string(),
                });
                None
            }
        } else {
            None
        };
        let desired = page_text
            .as_ref()
            .map_or_else(|| remote.bytes.clone(), |text| text.as_bytes().to_vec());

        // A new remote file with the same content as one that disappeared
        // is that file renamed.
        if mapping.is_none() && request.apply_remote_moves {
            let candidates = gone
                .iter()
                .filter(|(_, old)| old.revision == remote.revision)
                .map(|(old_remote, _)| old_remote.clone())
                .collect::<Vec<_>>();
            if let [old_remote] = candidates.as_slice() {
                let old = gone[old_remote].clone();
                let local = read_local(paths, &old.local_path)?;
                let target_free = read_local(paths, &local_path)?.is_none();
                if local.as_deref().map(local_hash).as_deref() == Some(old.local_hash.as_str())
                    && target_free
                {
                    gone.remove(old_remote);
                    report.moved += 1;
                    report.actions.push(SpacePullAction {
                        kind: SpacePullActionKind::Move,
                        remote_path: old_remote.clone(),
                        local_path: local_path.clone(),
                        from_local_path: Some(old.local_path.clone()),
                        reason: Some(format!("renamed to `{}` in the space", file.name)),
                    });
                    changes.push(Planned::Move {
                        remote: file.clone(),
                        old_remote: old_remote.clone(),
                        from: old.local_path.clone(),
                        to: local_path,
                        expected_local: old.local_hash.clone(),
                    });
                    continue;
                }
            }
        }

        let local = read_local(paths, &local_path)?;
        let local_digest = local.as_deref().map(local_hash);
        let write = |bytes: Vec<u8>| Planned::Write {
            remote: file.clone(),
            revision: remote.revision.clone(),
            local_path: local_path.clone(),
            bytes,
            base_text: page_text.clone(),
            expected_local: local_digest.clone(),
        };
        let action = |kind, reason: Option<String>| SpacePullAction {
            kind,
            remote_path: file.name.clone(),
            local_path: local_path.clone(),
            from_local_path: None,
            reason,
        };
        if local.as_deref() == Some(desired.as_slice()) {
            report.adopted += 1;
            report
                .actions
                .push(action(SpacePullActionKind::Adopt, None));
            changes.push(write(desired));
            continue;
        }
        let (kind, reason, bytes) = match (mapping, &local) {
            (None, None) => (SpacePullActionKind::Create, None, Some(desired)),
            (Some(_), None) => (
                SpacePullActionKind::Conflict,
                Some("deleted locally but changed in the space".to_string()),
                None,
            ),
            (None, Some(_)) => (
                SpacePullActionKind::Conflict,
                Some("a local file the route does not manage is in the way".to_string()),
                None,
            ),
            (Some(mapping), Some(_)) if local_digest.as_deref() == Some(&mapping.local_hash) => {
                (SpacePullActionKind::Update, None, Some(desired))
            }
            (Some(mapping), Some(local_bytes)) => {
                let base = match (&mapping.base, &page_text) {
                    (Some(hash), Some(_)) => load_base(paths, request.route, hash)?,
                    _ => None,
                };
                match (base, page_text.as_deref(), std::str::from_utf8(local_bytes)) {
                    (Some(base), Some(remote_text), Ok(local_text)) => {
                        let merge = crate::text_merge::three_way_merge(
                            local_text,
                            &base,
                            remote_text,
                            &format!("SILVERBULLET {}", file.name),
                        )?;
                        if merge.has_conflicts {
                            (
                                SpacePullActionKind::Conflict,
                                Some("local and remote edits overlap".to_string()),
                                None,
                            )
                        } else {
                            (
                                SpacePullActionKind::Merge,
                                None,
                                Some(merge.content.into_bytes()),
                            )
                        }
                    }
                    _ => (
                        SpacePullActionKind::Conflict,
                        Some("changed on both sides and cannot be merged".to_string()),
                        None,
                    ),
                }
            }
        };
        match (kind, bytes) {
            (SpacePullActionKind::Conflict, _)
                if request.authority == SpacePullAuthority::Remote =>
            {
                report.overwritten += 1;
                report
                    .actions
                    .push(action(SpacePullActionKind::Overwrite, reason));
                changes.push(write(desired_bytes(page_text.as_deref(), &remote.bytes)));
            }
            (SpacePullActionKind::Conflict, _) => {
                report.conflicts += 1;
                report
                    .actions
                    .push(action(SpacePullActionKind::Conflict, reason));
            }
            (kind, Some(bytes)) => {
                match kind {
                    SpacePullActionKind::Create => report.created += 1,
                    SpacePullActionKind::Merge => report.merged += 1,
                    _ => report.updated += 1,
                }
                report.actions.push(action(kind, reason));
                changes.push(write(bytes));
            }
            (_, None) => unreachable!("only conflicts carry no bytes"),
        }
    }

    for (old_remote, mapping) in gone {
        let local = read_local(paths, &mapping.local_path)?;
        let unedited = local.as_deref().map(local_hash).as_deref() == Some(&mapping.local_hash);
        let action =
            |kind, local_path: String, from: Option<String>, reason: &str| SpacePullAction {
                kind,
                remote_path: old_remote.clone(),
                local_path,
                from_local_path: from,
                reason: Some(reason.to_string()),
            };
        match (&request.missing, unedited) {
            (SpaceMissingPolicy::Archive(directory), true) => {
                let relative = mapping
                    .local_path
                    .strip_prefix(request.local_root.trim_matches('/'))
                    .map_or(mapping.local_path.as_str(), |rest| {
                        rest.trim_start_matches('/')
                    });
                let to = format!("{}/{relative}", directory.trim_matches('/'));
                report.archived += 1;
                report.actions.push(action(
                    SpacePullActionKind::Archive,
                    to.clone(),
                    Some(mapping.local_path.clone()),
                    "removed from the space",
                ));
                changes.push(Planned::Archive {
                    old_remote,
                    from: mapping.local_path,
                    to,
                    expected_local: mapping.local_hash,
                });
            }
            (_, unedited) => {
                report.retained += 1;
                report.actions.push(action(
                    SpacePullActionKind::Retain,
                    mapping.local_path.clone(),
                    None,
                    if unedited || local.is_none() {
                        "removed from the space; the local file stays"
                    } else {
                        "removed from the space but edited locally; the local file stays"
                    },
                ));
                changes.push(Planned::Forget { old_remote });
            }
        }
    }

    Ok(Plan {
        report,
        changes,
        listing,
        state,
    })
}

fn desired_bytes(page_text: Option<&str>, remote: &[u8]) -> Vec<u8> {
    page_text.map_or_else(|| remote.to_vec(), |text| text.as_bytes().to_vec())
}

fn same_listing(left: &[SpaceFileMeta], right: &[SpaceFileMeta]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(left, right)| {
            left.name == right.name
                && left.last_modified == right.last_modified
                && left.size == right.size
        })
}

fn ensure_local(paths: &VaultPaths, path: &str, expected: Option<&str>) -> Result<(), AppError> {
    let current = read_local(paths, path)?.map(|bytes| local_hash(&bytes));
    if current.as_deref() == expected {
        Ok(())
    } else {
        Err(AppError::operation_with_code(
            "local_changed",
            format!("`{path}` changed while the pull was planned; nothing more was written, rerun the route"),
        ))
    }
}

fn move_file(paths: &VaultPaths, from: &str, to: &str) -> Result<(), AppError> {
    if read_local(paths, to)?.is_some() {
        return Err(AppError::operation(format!(
            "cannot move `{from}` to `{to}`: the destination exists"
        )));
    }
    if is_page(from) && is_page(to) {
        vulcan_core::move_rewrite::move_note_unlocked(paths, from, to, false)
            .map(|_| ())
            .map_err(AppError::operation)
    } else {
        let bytes = read_local(paths, from)?
            .ok_or_else(|| AppError::operation(format!("`{from}` disappeared")))?;
        secure_write(paths.vault_root(), Path::new(to), &bytes)
            .map_err(|error| AppError::operation(format!("failed to write `{to}`: {error}")))?;
        std::fs::remove_file(paths.vault_root().join(from)).map_err(AppError::operation)
    }
}

/// Pulls a route's SilverBullet folder into its vault folder: plans from
/// one listing, and unless the request is a dry run or stops at conflicts,
/// applies the plan under the vault write lock and rescans.
/// `authorize_write` sees every vault path before it is written.
///
/// # Errors
///
/// On space failures, malformed state, a listing that changed during the
/// run, a local file that changed while the pull was planned, or a write
/// the permission profile refuses.
#[allow(clippy::too_many_lines)]
pub fn pull_space(
    paths: &VaultPaths,
    space: &dyn SpaceApi,
    request: &SpacePullRequest<'_>,
    authorize_write: &dyn Fn(&str) -> Result<(), AppError>,
) -> Result<SpacePullReport, AppError> {
    let server_version = space.server_version()?;
    let Plan {
        mut report,
        changes,
        listing,
        mut state,
    } = plan_pull(paths, space, request, server_version.clone())?;
    if request.dry_run || (report.conflicts > 0 && request.authority == SpacePullAuthority::Review)
    {
        return Ok(report);
    }
    for action in &report.actions {
        if action.kind != SpacePullActionKind::Retain && action.kind != SpacePullActionKind::Adopt {
            authorize_write(&action.local_path)?;
            if let Some(from) = &action.from_local_path {
                authorize_write(from)?;
            }
        }
    }
    let _write_lock =
        vulcan_core::write_lock::acquire_write_lock(paths).map_err(AppError::operation)?;
    let recheck = selected_listing(space.list()?, request)?;
    if !same_listing(&listing, &recheck) {
        return Err(AppError::operation_with_code(
            "listing_changed",
            "the SilverBullet folder changed while the pull was planned; nothing was written, rerun the route",
        ));
    }
    for change in &changes {
        match change {
            Planned::Write {
                local_path,
                expected_local,
                ..
            } => ensure_local(paths, local_path, expected_local.as_deref())?,
            Planned::Move {
                from,
                expected_local,
                ..
            }
            | Planned::Archive {
                from,
                expected_local,
                ..
            } => ensure_local(paths, from, Some(expected_local))?,
            Planned::Forget { .. } | Planned::Refresh { .. } => {}
        }
    }
    if changes
        .iter()
        .any(|change| matches!(change, Planned::Move { .. } | Planned::Archive { .. }))
    {
        // Link-rewriting moves resolve notes through the index.
        vulcan_core::scan::scan_vault_unlocked(paths, vulcan_core::ScanMode::Incremental)
            .map_err(AppError::operation)?;
    }
    state.space_url = request.space_url.to_string();
    state.server_version = server_version;
    let mut written = false;
    for change in changes {
        match change {
            Planned::Write {
                remote,
                revision,
                local_path,
                bytes,
                base_text,
                expected_local,
            } => {
                if expected_local.as_deref() != Some(local_hash(&bytes).as_str()) {
                    secure_write(paths.vault_root(), Path::new(&local_path), &bytes).map_err(
                        |error| {
                            AppError::operation(format!("failed to write `{local_path}`: {error}"))
                        },
                    )?;
                    written = true;
                }
                let base = base_text
                    .map(|text| store_base(paths, request.route, &text))
                    .transpose()?;
                state.files.insert(
                    remote.name.clone(),
                    Mapping {
                        local_path,
                        revision,
                        last_modified: remote.last_modified,
                        size: remote.size,
                        content_type: remote.content_type,
                        local_hash: local_hash(&bytes),
                        base,
                    },
                );
            }
            Planned::Move {
                remote,
                old_remote,
                from,
                to,
                expected_local,
            } => {
                move_file(paths, &from, &to)?;
                written = true;
                let old = state.files.remove(&old_remote);
                let local_now =
                    read_local(paths, &to)?.map_or(expected_local, |bytes| local_hash(&bytes));
                state.files.insert(
                    remote.name.clone(),
                    Mapping {
                        local_path: to,
                        revision: old
                            .as_ref()
                            .map_or_else(String::new, |old| old.revision.clone()),
                        last_modified: remote.last_modified,
                        size: remote.size,
                        content_type: remote.content_type,
                        local_hash: local_now,
                        base: old.and_then(|old| old.base),
                    },
                );
            }
            Planned::Archive {
                old_remote,
                from,
                to,
                ..
            } => {
                move_file(paths, &from, &to)?;
                written = true;
                state.files.remove(&old_remote);
            }
            Planned::Forget { old_remote } => {
                state.files.remove(&old_remote);
            }
            Planned::Refresh { remote } => {
                if let Some(mapping) = state.files.get_mut(&remote.name) {
                    mapping.last_modified = remote.last_modified;
                    mapping.size = remote.size;
                }
            }
        }
    }
    save_state(paths, request.route, &state)?;
    if written {
        vulcan_core::scan::scan_vault_unlocked(paths, vulcan_core::ScanMode::Incremental)
            .map_err(AppError::operation)?;
    }
    report.applied = true;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::silverbullet::MemorySpace;

    fn vault() -> (tempfile::TempDir, VaultPaths) {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(paths.vulcan_dir()).expect("vulcan dir");
        (dir, paths)
    }

    fn request(excluded: &[String]) -> SpacePullRequest<'_> {
        SpacePullRequest {
            route: "garden",
            space_url: "https://sb.example/notes/",
            remote_root: Some("Garden"),
            local_root: "Imported/Garden",
            excluded,
            authority: SpacePullAuthority::Review,
            missing: SpaceMissingPolicy::Retain,
            apply_remote_moves: true,
            max_files: 100,
            max_content_bytes: 1_000_000,
            dry_run: false,
        }
    }

    fn pull(
        paths: &VaultPaths,
        space: &MemorySpace,
        request: &SpacePullRequest<'_>,
    ) -> SpacePullReport {
        pull_space(paths, space, request, &|_| Ok(())).expect("pull")
    }

    fn local(paths: &VaultPaths, path: &str) -> Option<String> {
        std::fs::read_to_string(paths.vault_root().join(path)).ok()
    }

    #[test]
    fn first_pull_materializes_pages_and_assets_and_repeats_are_unchanged() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        space.put(
            "Garden/Roses.md",
            "# Roses\n\n> **warning** Thorns\n> Careful.\n",
        );
        space.put("Garden/img/rose.png", vec![0_u8, 159, 146, 150]);
        space.put("Library/Std/Config.md", "config");
        space.put("Garden/Roses.conflicted-0a1b2c3d.md", "copy");
        space.put("Garden/.hidden.md", "hidden");
        space.put("Elsewhere.md", "not selected");
        let excluded = Vec::new();

        let plan = pull_space(
            &paths,
            &space,
            &SpacePullRequest {
                dry_run: true,
                ..request(&excluded)
            },
            &|_| Ok(()),
        )
        .unwrap();
        assert_eq!(plan.created, 2);
        assert!(!plan.applied);
        assert!(
            local(&paths, "Imported/Garden/Roses.md").is_none(),
            "dry run writes nothing"
        );

        let report = pull(&paths, &space, &request(&excluded));
        assert!(report.applied);
        assert_eq!((report.remote_files, report.created), (2, 2));
        assert_eq!(
            local(&paths, "Imported/Garden/Roses.md").unwrap(),
            "# Roses\n\n> [!warning] Thorns\n> Careful.\n"
        );
        assert_eq!(
            std::fs::read(paths.vault_root().join("Imported/Garden/img/rose.png")).unwrap(),
            vec![0_u8, 159, 146, 150]
        );
        assert!(report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == "admonition"));
        assert_eq!(pulled_file_count(&paths, "garden").unwrap(), 2);

        let again = pull(&paths, &space, &request(&excluded));
        assert_eq!(again.unchanged, 2);
        assert_eq!(again.changes(), 0);
        assert!(again.actions.is_empty());
    }

    #[test]
    fn remote_edits_update_and_both_sided_edits_merge_or_conflict() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        space.put("Garden/A.md", "one\ntwo\nthree\n");
        space.put("Garden/B.md", "alpha\n");
        let excluded = Vec::new();
        pull(&paths, &space, &request(&excluded));

        // A remote edit to an unedited page updates it.
        space.put("Garden/B.md", "alpha\nbeta\n");
        // Separate edits on both sides merge.
        space.put("Garden/A.md", "one\ntwo\nTHREE\n");
        std::fs::write(
            paths.vault_root().join("Imported/Garden/A.md"),
            "ONE\ntwo\nthree\n",
        )
        .unwrap();
        let report = pull(&paths, &space, &request(&excluded));
        assert_eq!((report.updated, report.merged, report.conflicts), (1, 1, 0));
        assert_eq!(
            local(&paths, "Imported/Garden/A.md").unwrap(),
            "ONE\ntwo\nTHREE\n"
        );
        assert_eq!(
            local(&paths, "Imported/Garden/B.md").unwrap(),
            "alpha\nbeta\n"
        );

        // Overlapping edits stop a review route before anything is written.
        space.put("Garden/A.md", "one\ntwo\nremote\n");
        space.put("Garden/B.md", "alpha\nbeta\ngamma\n");
        std::fs::write(
            paths.vault_root().join("Imported/Garden/A.md"),
            "ONE\ntwo\nlocal\n",
        )
        .unwrap();
        let stopped = pull(&paths, &space, &request(&excluded));
        assert_eq!(stopped.conflicts, 1);
        assert!(!stopped.applied);
        assert_eq!(
            local(&paths, "Imported/Garden/B.md").unwrap(),
            "alpha\nbeta\n"
        );

        // Under remote authority the space's page replaces the local one.
        let overwrite = pull(
            &paths,
            &space,
            &SpacePullRequest {
                authority: SpacePullAuthority::Remote,
                ..request(&excluded)
            },
        );
        assert_eq!((overwrite.overwritten, overwrite.updated), (1, 1));
        assert_eq!(
            local(&paths, "Imported/Garden/A.md").unwrap(),
            "one\ntwo\nremote\n"
        );
    }

    #[test]
    fn unmanaged_local_files_in_the_way_are_conflicts_unless_identical() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        space.put("Garden/Same.md", "same\n");
        space.put("Garden/Other.md", "theirs\n");
        std::fs::create_dir_all(paths.vault_root().join("Imported/Garden")).unwrap();
        std::fs::write(paths.vault_root().join("Imported/Garden/Same.md"), "same\n").unwrap();
        std::fs::write(
            paths.vault_root().join("Imported/Garden/Other.md"),
            "mine\n",
        )
        .unwrap();
        let excluded = Vec::new();
        let report = pull(&paths, &space, &request(&excluded));
        assert_eq!((report.adopted, report.conflicts), (1, 1));
        assert!(!report.applied);
    }

    #[test]
    fn renames_move_locally_and_removals_follow_the_missing_policy() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        space.put("Garden/Old.md", "content\n");
        space.put("Garden/Gone.md", "gone\n");
        space.put("Garden/Edited.md", "edited\n");
        let excluded = Vec::new();
        pull(&paths, &space, &request(&excluded));
        std::fs::write(
            paths.vault_root().join("Imported/Garden/Edited.md"),
            "mine\n",
        )
        .unwrap();

        space.remove("Garden/Old.md");
        space.put("Garden/New.md", "content\n");
        space.remove("Garden/Gone.md");
        space.remove("Garden/Edited.md");
        let archive = SpacePullRequest {
            missing: SpaceMissingPolicy::Archive("Archive/Garden".to_string()),
            ..request(&excluded)
        };
        let report = pull(&paths, &space, &archive);
        assert_eq!((report.moved, report.archived, report.retained), (1, 1, 1));
        assert!(local(&paths, "Imported/Garden/Old.md").is_none());
        assert_eq!(
            local(&paths, "Imported/Garden/New.md").unwrap(),
            "content\n"
        );
        assert_eq!(local(&paths, "Archive/Garden/Gone.md").unwrap(), "gone\n");
        assert_eq!(
            local(&paths, "Imported/Garden/Edited.md").unwrap(),
            "mine\n"
        );
        assert_eq!(pulled_file_count(&paths, "garden").unwrap(), 1);
    }

    #[test]
    fn exclusions_collisions_and_bounds_are_enforced() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        space.put("Garden/Page.md", "upper\n");
        space.put("Garden/page.md", "lower\n");
        space.put("Garden/Private/secret.md", "secret\n");
        let excluded = vec!["Garden/Private".to_string()];
        let report = pull(&paths, &space, &request(&excluded));
        assert_eq!(report.created, 2);
        assert!(report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == "path-collision"));
        assert!(local(&paths, "Imported/Garden/Private/secret.md").is_none());
        let collided = report
            .actions
            .iter()
            .find(|action| action.remote_path == "Garden/page.md")
            .unwrap();
        assert!(collided.local_path.starts_with("Imported/Garden/page-"));

        let small = SpacePullRequest {
            max_files: 1,
            ..request(&excluded)
        };
        let (_dir2, other) = vault();
        assert_eq!(
            pull_space(&other, &space, &small, &|_| Ok(()))
                .unwrap_err()
                .code(),
            Some("silverbullet_too_large")
        );
        let few_bytes = SpacePullRequest {
            max_content_bytes: 3,
            ..request(&excluded)
        };
        assert_eq!(
            pull_space(&other, &space, &few_bytes, &|_| Ok(()))
                .unwrap_err()
                .code(),
            Some("silverbullet_too_large")
        );
    }

    #[test]
    fn unreviewed_servers_refused_writes_and_foreign_state_stop_the_run() {
        let (_dir, paths) = vault();
        let excluded = Vec::new();
        let future = MemorySpace::with_version("3.1.0");
        future.put("Garden/A.md", "a\n");
        assert_eq!(
            pull_space(&paths, &future, &request(&excluded), &|_| Ok(()))
                .unwrap_err()
                .code(),
            Some("silverbullet_incompatible")
        );

        let space = MemorySpace::default();
        space.put("Garden/A.md", "a\n");
        let refused = pull_space(&paths, &space, &request(&excluded), &|path| {
            Err(AppError::operation(format!("may not write {path}")))
        });
        assert!(refused.is_err());
        assert!(local(&paths, "Imported/Garden/A.md").is_none());

        pull(&paths, &space, &request(&excluded));
        let moved = SpacePullRequest {
            space_url: "https://other.example/",
            ..request(&excluded)
        };
        assert_eq!(
            pull_space(&paths, &space, &moved, &|_| Ok(()))
                .unwrap_err()
                .code(),
            Some("silverbullet_state_invalid")
        );
        std::fs::write(
            crate::device_state::path(&paths, &state_relative("garden")).unwrap(),
            "{not json",
        )
        .unwrap();
        assert_eq!(
            pull_space(&paths, &space, &request(&excluded), &|_| Ok(()))
                .unwrap_err()
                .code(),
            Some("silverbullet_state_invalid")
        );
    }

    #[test]
    fn inbound_transforms_convert_admonitions_and_keep_runtime_text() {
        let mut diagnostics = Vec::new();
        let text = "> **note** Heads up\n> body\n\n```space-lua\n> **note** not this\n```\n\
            Value: ${1 + 1}\n<!--#lua query-->\nbaked\n<!--/lua-->\n> **custom** stays\n";
        let output = transform_inbound("p.md", text, &mut diagnostics);
        assert!(output.starts_with("> [!note] Heads up\n> body\n"));
        assert!(output.contains("```space-lua\n> **note** not this\n```"));
        assert!(output.contains("${1 + 1}") && output.contains("<!--#lua query-->"));
        assert!(output.contains("> **custom** stays"));
        let kinds = diagnostics
            .iter()
            .map(|diagnostic| diagnostic.kind.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            kinds,
            ["admonition", "baked-section", "expression", "space-lua"]
        );
        assert_eq!(admonition_to_callout("> **tip**\n").unwrap(), "> [!tip]\n");
    }
}
