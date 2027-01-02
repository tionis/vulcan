//! Pulling a SilverBullet folder into a vault folder (roadmap SB.5.2).
//!
//! One `/.fs` listing plans the run. Bodies are fetched only for files that
//! are new or whose `lastModified` or `size` changed, and each body is
//! checked against its revision. Pages pass through the inbound transforms
//! (SilverBullet admonitions become callouts and, for pull routes into
//! folders outside every `[silverbullet]` scope, `$anchor`s become block
//! ids and links Obsidian reads differently are rewritten; see
//! [`super::inbound`]) and are merged with local
//! edits by diff3 against the base the route last wrote. A live run takes a
//! second listing under the vault write lock and refuses to write if the
//! space changed meanwhile, then rechecks every local file it will replace.
//!
//! Route state lives outside the cache in the vault's operational state
//! (`integrations/silverbullet/<route>.json`, with content-addressed bases
//! beside it): remote identity is the space URL plus the page path.

use super::inbound::{InboundLinks, PulledFile};
use super::state::{
    is_page, load_base, load_state, local_hash, read_local, refuse_pending_conflicts, save_state,
    store_base, Mapping, PendingConflict, RouteState, STATE_VERSION,
};
use super::transform::transform_inbound;
use super::{is_safe_space_path, SpaceApi, SpaceDiagnostic, SpaceError, SpaceFileMeta, SpaceKind};
use crate::collab::moves::ConnectorMoves;
use crate::integrations::contract::{PlanAction, PlanVerb};
use crate::AppError;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use unicode_normalization::UnicodeNormalization;
use vulcan_core::paths::secure_write_atomic;
use vulcan_core::VaultPaths;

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
#[allow(clippy::struct_excessive_bools)] // one flag per independent route option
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
    /// Under review authority, write diff3 markers for overlapping edits
    /// instead of stopping, leaving them for `integration conflicts`.
    pub conflict_markers: bool,
    /// Convert `$anchor`s to block ids and rewrite links Obsidian resolves
    /// differently (SilverBullet pull routes whose `local_root` lies
    /// outside every `[silverbullet]` scope; mirror routes keep both as
    /// written so pages round-trip).
    pub link_transforms: bool,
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
    /// Overlapping edits are written with diff3 conflict markers, to be
    /// resolved and continued or aborted.
    ConflictMarkers,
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

impl PlanAction for SpacePullAction {
    fn verb(&self) -> PlanVerb {
        match self.kind {
            SpacePullActionKind::Create => PlanVerb::Create,
            SpacePullActionKind::Update => PlanVerb::Update,
            SpacePullActionKind::Merge => PlanVerb::Merge,
            SpacePullActionKind::Adopt => PlanVerb::Adopt,
            SpacePullActionKind::Move => PlanVerb::Move,
            SpacePullActionKind::Conflict | SpacePullActionKind::ConflictMarkers => {
                PlanVerb::Conflict
            }
            SpacePullActionKind::Overwrite => PlanVerb::Overwrite,
            SpacePullActionKind::Retain => PlanVerb::Retain,
            SpacePullActionKind::Archive => PlanVerb::Archive,
        }
    }

    fn local_path(&self) -> Option<&str> {
        Some(&self.local_path)
    }
}

/// What a pull planned or did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpacePullReport {
    pub route: String,
    /// What the remote is.
    pub system: SpaceKind,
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
    /// Files written with conflict markers, now waiting for review.
    pub conflict_markers: usize,
    pub overwritten: usize,
    pub retained: usize,
    pub archived: usize,
    pub actions: Vec<SpacePullAction>,
    pub diagnostics: Vec<SpaceDiagnostic>,
    /// Editors who have a note the pull moves open in the web app, by the
    /// note's path; they follow it.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub live_editors: BTreeMap<String, usize>,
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
                | SpacePullActionKind::ConflictMarkers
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
        self.created
            + self.updated
            + self.merged
            + self.conflict_markers
            + self.moved
            + self.overwritten
            + self.archived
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
    /// Merged content with conflict markers; the mapping keeps its agreed
    /// version and records the remote one as pending.
    Mark {
        remote: SpaceFileMeta,
        revision: String,
        local_path: String,
        bytes: Vec<u8>,
        base_text: String,
        expected_local: Option<String>,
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
    state: RouteState,
}

fn selected_listing(
    kind: SpaceKind,
    listing: Vec<SpaceFileMeta>,
    request: &SpacePullRequest<'_>,
) -> Result<Vec<SpaceFileMeta>, AppError> {
    // The HTTP client refuses such listings already; any other remote must
    // not get a path out of the route's folder either.
    if let Some(unsafe_path) = listing.iter().find(|file| !is_safe_space_path(&file.name)) {
        return Err(SpaceError::Protocol(format!(
            "{} listed an unsafe path `{}`",
            kind.label(),
            unsafe_path.name.escape_debug()
        ))
        .into());
    }
    let mut selected = listing
        .into_iter()
        .filter(|file| {
            relative_to_root(&file.name, request.remote_root).is_some_and(|relative| {
                !kind.is_control_path(relative)
                    && !kind.is_control_path(&file.name)
                    && !is_excluded(&file.name, request.excluded)
            })
        })
        .collect::<Vec<_>>();
    selected.sort_by(|left, right| left.name.cmp(&right.name));
    if selected.len() > request.max_files {
        return Err(AppError::operation_with_code(
            "remote_too_large",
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
    let kind = space.kind();
    let state = load_state(paths, kind, request.route)?.unwrap_or_else(|| RouteState {
        version: STATE_VERSION,
        space_url: request.space_url.to_string(),
        server_version: server_version.clone(),
        files: BTreeMap::new(),
    });
    if state.space_url != request.space_url && !state.files.is_empty() {
        return Err(AppError::operation_with_code(
            "route_state_invalid",
            format!(
                "route `{}` was pulled from {}, not {}; remove its state to bind it to the new space",
                request.route, state.space_url, request.space_url
            ),
        ));
    }
    refuse_pending_conflicts(&state, request.route)?;
    let listing = selected_listing(kind, space.list()?, request)?;
    let mut report = SpacePullReport {
        route: request.route.to_string(),
        system: kind,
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
        conflict_markers: 0,
        overwritten: 0,
        retained: 0,
        archived: 0,
        actions: Vec::new(),
        diagnostics: Vec::new(),
        live_editors: BTreeMap::new(),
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
            report.diagnostics.push(SpaceDiagnostic {
                path: file.name.clone(),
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
    let mut fetched = Vec::new();
    for file in &listing {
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
        fetched.push((file, remote));
    }
    let links = if request.link_transforms && kind.transforms() {
        inbound_links(paths, request, &listing, &local_paths, &fetched)?
    } else {
        None
    };
    for (file, remote) in fetched {
        let local_path = local_paths[&file.name].clone();
        let mapping = state.files.get(&file.name);
        let page_text = if is_page(&file.name) {
            if let Ok(text) = std::str::from_utf8(&remote.bytes) {
                Some(if kind.transforms() {
                    let text = transform_inbound(&file.name, text, &mut report.diagnostics);
                    match &links {
                        Some(links) => {
                            links.transform(&file.name, &local_path, &text, &mut report.diagnostics)
                        }
                        None => text,
                    }
                } else {
                    text.to_string()
                })
            } else {
                report.diagnostics.push(SpaceDiagnostic {
                    path: file.name.clone(),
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
            (Some(mapping), Some(_)) if mapping.unedited(local_digest.as_deref()) => {
                (SpacePullActionKind::Update, None, Some(desired))
            }
            (Some(mapping), Some(local_bytes)) => {
                let base = match (&mapping.base, &page_text) {
                    (Some(hash), Some(_)) => load_base(paths, kind, request.route, hash)?,
                    _ => None,
                };
                match (base, page_text.as_deref(), std::str::from_utf8(local_bytes)) {
                    (Some(base), Some(remote_text), Ok(local_text)) => {
                        let merge = crate::text_merge::three_way_merge(
                            local_text,
                            &base,
                            remote_text,
                            &format!("{}{}", kind.marker_label(), file.name),
                        )?;
                        if merge.has_conflicts
                            && request.conflict_markers
                            && request.authority == SpacePullAuthority::Review
                        {
                            (
                                SpacePullActionKind::ConflictMarkers,
                                Some(
                                    "local and remote edits overlap; marked for review".to_string(),
                                ),
                                Some(merge.content.into_bytes()),
                            )
                        } else if merge.has_conflicts {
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
            (SpacePullActionKind::ConflictMarkers, Some(bytes)) => {
                report.conflict_markers += 1;
                report
                    .actions
                    .push(action(SpacePullActionKind::ConflictMarkers, reason));
                changes.push(Planned::Mark {
                    remote: file.clone(),
                    revision: remote.revision.clone(),
                    local_path: local_path.clone(),
                    bytes,
                    base_text: page_text.clone().unwrap_or_default(),
                    expected_local: local_digest.clone(),
                });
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
        let unedited = mapping.unedited(local.as_deref().map(local_hash).as_deref());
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

    report.live_editors = crate::collab::moves::live_editors_of(
        paths,
        report
            .actions
            .iter()
            .filter_map(|action| action.from_local_path.as_deref()),
    );
    Ok(Plan {
        report,
        changes,
        listing,
        state,
    })
}

/// The link model of a pull, from the folder as the space lists it: the
/// pages fetched in this run as the space holds them, the others as the
/// vault holds them now.
fn inbound_links(
    paths: &VaultPaths,
    request: &SpacePullRequest<'_>,
    listing: &[SpaceFileMeta],
    local_paths: &BTreeMap<String, String>,
    fetched: &[(&SpaceFileMeta, super::SpaceFile)],
) -> Result<Option<InboundLinks>, AppError> {
    let fetched = fetched
        .iter()
        .map(|(file, remote)| (file.name.as_str(), remote.bytes.as_slice()))
        .collect::<BTreeMap<_, _>>();
    let mut local_texts = BTreeMap::new();
    for file in listing {
        let local_path = &local_paths[&file.name];
        if is_page(&file.name) && !fetched.contains_key(file.name.as_str()) {
            if let Some(bytes) = read_local(paths, local_path)? {
                if let Ok(text) = String::from_utf8(bytes) {
                    local_texts.insert(file.name.as_str(), text);
                }
            }
        }
    }
    let files = listing
        .iter()
        .map(|file| {
            let known = if !is_page(&file.name) {
                PulledFile::Other
            } else if let Some(bytes) = fetched.get(file.name.as_str()) {
                std::str::from_utf8(bytes).map_or(PulledFile::Other, PulledFile::Fetched)
            } else {
                local_texts
                    .get(file.name.as_str())
                    .map_or(PulledFile::Other, |text| PulledFile::Local(text))
            };
            (local_paths[&file.name].clone(), known)
        })
        .collect::<Vec<_>>();
    let config = vulcan_core::load_vault_config(paths).config;
    let indexed = vulcan_core::scan::load_indexed_resolver_documents(paths).unwrap_or_default();
    Ok(InboundLinks::build(
        config,
        request.local_root,
        request.remote_root,
        &files,
        indexed,
    ))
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

/// Moves `from` to `to`; open editors follow a note (design §9.4).
fn move_file(
    paths: &VaultPaths,
    live: &mut ConnectorMoves,
    from: &str,
    to: &str,
) -> Result<(), AppError> {
    let guard = live.before_move(paths, from, to)?;
    let moved = move_file_unguarded(paths, from, to);
    guard.finish(moved.is_ok());
    moved
}

fn move_file_unguarded(paths: &VaultPaths, from: &str, to: &str) -> Result<(), AppError> {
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
        secure_write_atomic(paths.vault_root(), Path::new(to), &bytes)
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
    let kind = space.kind();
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
    // Open notes the pull moves save their unsaved text and get ready to
    // follow before the write lock, which their save needs (web co-editing
    // design §9.4); the checks below then see what they saved.
    let mut live = ConnectorMoves::prepare(
        paths,
        changes.iter().filter_map(|change| match change {
            Planned::Move { from, to, .. } | Planned::Archive { from, to, .. } => {
                Some((from.as_str(), to.as_str()))
            }
            _ => None,
        }),
        [],
    )?;
    let _write_lock =
        vulcan_core::write_lock::acquire_write_lock(paths).map_err(AppError::operation)?;
    let recheck = selected_listing(kind, space.list()?, request)?;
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
            }
            | Planned::Mark {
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
                    secure_write_atomic(paths.vault_root(), Path::new(&local_path), &bytes)
                        .map_err(|error| {
                            AppError::operation(format!("failed to write `{local_path}`: {error}"))
                        })?;
                    written = true;
                }
                let base = base_text
                    .map(|text| store_base(paths, kind, request.route, &text))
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
                        pending: None,
                    },
                );
            }
            Planned::Mark {
                remote,
                revision,
                local_path,
                bytes,
                base_text,
                ..
            } => {
                secure_write_atomic(paths.vault_root(), Path::new(&local_path), &bytes).map_err(
                    |error| AppError::operation(format!("failed to write `{local_path}`: {error}")),
                )?;
                written = true;
                let base = store_base(paths, kind, request.route, &base_text)?;
                if let Some(mapping) = state.files.get_mut(&remote.name) {
                    mapping.pending = Some(PendingConflict {
                        revision,
                        last_modified: remote.last_modified,
                        size: remote.size,
                        content_type: remote.content_type,
                        base,
                    });
                }
            }
            Planned::Move {
                remote,
                old_remote,
                from,
                to,
                expected_local,
            } => {
                move_file(paths, &mut live, &from, &to)?;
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
                        pending: None,
                    },
                );
            }
            Planned::Archive {
                old_remote,
                from,
                to,
                ..
            } => {
                move_file(paths, &mut live, &from, &to)?;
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
    save_state(paths, kind, request.route, &state)?;
    if written {
        vulcan_core::scan::scan_vault_unlocked(paths, vulcan_core::ScanMode::Incremental)
            .map_err(AppError::operation)?;
    }
    report.applied = true;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::super::state::{pulled_file_count, state_relative};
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
            conflict_markers: false,
            link_transforms: false,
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
    fn pulls_convert_anchors_and_rewrite_links_obsidian_reads_differently() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        let index = "See [[Garden/Plan$goal]], [[$goal]], and [[Plan@3]].\n";
        let plan_page = "# Plan\nThe goal $goal\n";
        space.put("Garden/Index.md", index);
        space.put("Garden/Plan.md", plan_page);
        let excluded = Vec::new();
        let linked = SpacePullRequest {
            link_transforms: true,
            ..request(&excluded)
        };

        // The plan reports every conversion and what stays, and writes nothing.
        let plan = pull(
            &paths,
            &space,
            &SpacePullRequest {
                dry_run: true,
                ..linked.clone()
            },
        );
        let kinds = plan
            .diagnostics
            .iter()
            .map(|diagnostic| (diagnostic.path.as_str(), diagnostic.kind.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            kinds,
            [
                ("Garden/Index.md", "link"),
                ("Garden/Index.md", "link-kept"),
                ("Garden/Plan.md", "anchor"),
            ]
        );
        assert!(local(&paths, "Imported/Garden/Index.md").is_none());

        pull(&paths, &space, &linked);
        assert_eq!(
            local(&paths, "Imported/Garden/Index.md").unwrap(),
            "See [[Garden/Plan#^goal|Garden/Plan#goal]], [[Plan#^goal|goal]], and [[Plan@3]].\n"
        );
        assert_eq!(
            local(&paths, "Imported/Garden/Plan.md").unwrap(),
            "# Plan\nThe goal ^goal\n"
        );
        assert_eq!(pull(&paths, &space, &linked).changes(), 0);

        // A page fetched alone still links to anchors of pages already
        // pulled, which hold block ids now.
        space.put("Garden/Index.md", format!("{index}Again [[$goal]].\n"));
        let report = pull(&paths, &space, &linked);
        assert_eq!(report.updated, 1);
        assert!(local(&paths, "Imported/Garden/Index.md")
            .unwrap()
            .ends_with("Again [[Plan#^goal|goal]].\n"));
    }

    #[test]
    fn pulls_into_space_folders_and_mirrors_keep_links_and_anchors_as_written() {
        let index = "See [[Garden/Plan$goal]] and [[$goal]].\n";
        let plan_page = "The goal $goal\n";
        let excluded = Vec::new();
        for scoped in [false, true] {
            let (_dir, paths) = vault();
            if scoped {
                std::fs::write(
                    paths.vulcan_dir().join("config.toml"),
                    "[silverbullet]\nspaces = [\"Imported\"]\n",
                )
                .unwrap();
            }
            let space = MemorySpace::default();
            space.put("Garden/Index.md", index);
            space.put("Garden/Plan.md", plan_page);
            let report = pull(
                &paths,
                &space,
                &SpacePullRequest {
                    // Mirror routes ask for no link transforms.
                    link_transforms: scoped,
                    ..request(&excluded)
                },
            );
            assert_eq!(report.created, 2);
            assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
            assert_eq!(local(&paths, "Imported/Garden/Index.md").unwrap(), index);
            assert_eq!(local(&paths, "Imported/Garden/Plan.md").unwrap(), plan_page);
        }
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
        assert_eq!(
            pulled_file_count(&paths, SpaceKind::SilverBullet, "garden").unwrap(),
            2
        );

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
        assert_eq!(
            pulled_file_count(&paths, SpaceKind::SilverBullet, "garden").unwrap(),
            1
        );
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
            Some("remote_too_large")
        );
        let few_bytes = SpacePullRequest {
            max_content_bytes: 3,
            ..request(&excluded)
        };
        assert_eq!(
            pull_space(&other, &space, &few_bytes, &|_| Ok(()))
                .unwrap_err()
                .code(),
            Some("remote_too_large")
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
            Some("remote_incompatible")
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
            Some("route_state_invalid")
        );
        std::fs::write(
            crate::device_state::path(&paths, &state_relative(SpaceKind::SilverBullet, "garden"))
                .unwrap(),
            "{not json",
        )
        .unwrap();
        assert_eq!(
            pull_space(&paths, &space, &request(&excluded), &|_| Ok(()))
                .unwrap_err()
                .code(),
            Some("route_state_invalid")
        );
    }

    /// A space that runs `hook` when a pull takes its second listing, the
    /// one under the vault write lock just before writing, and whose reads
    /// fail while `failing_reads` counts down from a nonzero value.
    struct HookedSpace<'a> {
        inner: &'a MemorySpace,
        lists: std::cell::Cell<usize>,
        hook: Box<dyn Fn() + 'a>,
        reads_before_failure: std::cell::Cell<Option<usize>>,
    }

    impl<'a> HookedSpace<'a> {
        fn new(inner: &'a MemorySpace, hook: impl Fn() + 'a) -> Self {
            Self {
                inner,
                lists: std::cell::Cell::new(0),
                hook: Box::new(hook),
                reads_before_failure: std::cell::Cell::new(None),
            }
        }
    }

    impl SpaceApi for HookedSpace<'_> {
        fn server_version(&self) -> Result<String, SpaceError> {
            self.inner.server_version()
        }

        fn list(&self) -> Result<Vec<SpaceFileMeta>, SpaceError> {
            self.lists.set(self.lists.get() + 1);
            if self.lists.get() == 2 {
                (self.hook)();
            }
            self.inner.list()
        }

        fn read(&self, path: &str) -> Result<crate::silverbullet::SpaceFile, SpaceError> {
            match self.reads_before_failure.get() {
                Some(0) => return Err(SpaceError::Transport("connection reset".into())),
                Some(left) => self.reads_before_failure.set(Some(left - 1)),
                None => {}
            }
            self.inner.read(path)
        }

        fn write(
            &self,
            path: &str,
            bytes: &[u8],
            condition: &crate::silverbullet::WriteCondition,
        ) -> Result<String, SpaceError> {
            self.inner.write(path, bytes, condition)
        }

        fn delete(&self, path: &str, revision: &str) -> Result<(), SpaceError> {
            self.inner.delete(path, revision)
        }
    }

    fn state_bytes(paths: &VaultPaths) -> Option<Vec<u8>> {
        std::fs::read(
            crate::device_state::path(paths, &state_relative(SpaceKind::SilverBullet, "garden"))
                .unwrap(),
        )
        .ok()
    }

    #[test]
    fn a_space_that_changes_during_the_run_stops_it_before_any_write() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        space.put("Garden/A.md", "a\n");
        let excluded = Vec::new();
        pull(&paths, &space, &request(&excluded));
        let agreed = state_bytes(&paths);
        space.put("Garden/A.md", "a\nremote\n");
        space.put("Garden/B.md", "b\n");

        // A page created, edited, or deleted between planning and writing.
        let drifts: [fn(&MemorySpace); 3] = [
            |space| space.put("Garden/C.md", "c\n"),
            |space| space.put("Garden/B.md", "b\nmore\n"),
            |space| space.remove("Garden/B.md"),
        ];
        for drift in drifts {
            let changing = MemorySpace::default();
            for path in space.paths() {
                changing.put(&path, space.get(&path).unwrap());
            }
            let hooked = HookedSpace::new(&changing, || drift(&changing));
            let error = pull_space(&paths, &hooked, &request(&excluded), &|_| Ok(())).unwrap_err();
            assert_eq!(error.code(), Some("listing_changed"));
            assert_eq!(local(&paths, "Imported/Garden/A.md").unwrap(), "a\n");
            assert!(local(&paths, "Imported/Garden/B.md").is_none());
            assert_eq!(state_bytes(&paths), agreed, "state is untouched");
        }

        // A local file edited between planning and writing stops it too.
        let hooked = HookedSpace::new(&space, || {
            std::fs::write(
                paths.vault_root().join("Imported/Garden/A.md"),
                "a\nlocal\n",
            )
            .unwrap();
        });
        let error = pull_space(&paths, &hooked, &request(&excluded), &|_| Ok(())).unwrap_err();
        assert_eq!(error.code(), Some("local_changed"));
        assert!(local(&paths, "Imported/Garden/B.md").is_none());
        assert_eq!(state_bytes(&paths), agreed);

        // The rerun plans again and merges the local edit.
        let report = pull(&paths, &space, &request(&excluded));
        assert_eq!((report.created, report.merged, report.conflicts), (1, 0, 1));
        std::fs::write(paths.vault_root().join("Imported/Garden/A.md"), "a\n").unwrap();
        let report = pull(&paths, &space, &request(&excluded));
        assert_eq!((report.created, report.updated), (1, 1));
        assert_eq!(
            local(&paths, "Imported/Garden/A.md").unwrap(),
            "a\nremote\n"
        );
    }

    #[test]
    fn interrupted_pulls_resume_without_conflicts_or_duplicates() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        space.put("Garden/A.md", "a\n");
        space.put("Garden/B.md", "b\n");
        let excluded = Vec::new();
        pull(&paths, &space, &request(&excluded));
        let agreed = state_bytes(&paths).unwrap();

        // A connection that drops while bodies are fetched leaves the vault
        // and the state as they were.
        space.put("Garden/A.md", "a\nremote\n");
        space.put("Garden/B.md", "b\nremote\n");
        space.put("Garden/C.md", "c\n");
        let flaky = HookedSpace::new(&space, || {});
        flaky.reads_before_failure.set(Some(1));
        let error = pull_space(&paths, &flaky, &request(&excluded), &|_| Ok(())).unwrap_err();
        assert_eq!(error.code(), Some("remote_transport"));
        assert_eq!(local(&paths, "Imported/Garden/A.md").unwrap(), "a\n");
        assert!(local(&paths, "Imported/Garden/C.md").is_none());
        assert_eq!(state_bytes(&paths).unwrap(), agreed);

        // A run stopped after writing its files but before saving its state
        // (state is saved last) finds them written on the rerun and adopts
        // them: no conflicts, nothing written twice.
        let applied = pull(&paths, &space, &request(&excluded));
        assert_eq!((applied.updated, applied.created), (2, 1));
        let written =
            ["A", "B", "C"].map(|name| local(&paths, &format!("Imported/Garden/{name}.md")));
        std::fs::write(
            crate::device_state::path(&paths, &state_relative(SpaceKind::SilverBullet, "garden"))
                .unwrap(),
            &agreed,
        )
        .unwrap();
        let resumed = pull(&paths, &space, &request(&excluded));
        assert_eq!(
            (resumed.adopted, resumed.conflicts, resumed.changes()),
            (3, 0, 0)
        );
        assert_eq!(
            ["A", "B", "C"].map(|name| local(&paths, &format!("Imported/Garden/{name}.md"))),
            written
        );
        let again = pull(&paths, &space, &request(&excluded));
        assert_eq!((again.unchanged, again.changes()), (3, 0));
        assert!(again.actions.is_empty());

        // Local edits made after the interruption still merge against the
        // base the resumed run recorded.
        std::fs::write(
            paths.vault_root().join("Imported/Garden/A.md"),
            "local\na\nremote\n",
        )
        .unwrap();
        space.put("Garden/A.md", "a\nremote\nlater\n");
        let merged = pull(&paths, &space, &request(&excluded));
        assert_eq!(merged.merged, 1);
        assert_eq!(
            local(&paths, "Imported/Garden/A.md").unwrap(),
            "local\na\nremote\nlater\n"
        );
    }

    #[test]
    fn merged_local_edits_survive_the_next_remote_change() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        space.put("Garden/A.md", "one\ntwo\nthree\n");
        let excluded = Vec::new();
        pull(&paths, &space, &request(&excluded));
        std::fs::write(
            paths.vault_root().join("Imported/Garden/A.md"),
            "ONE\ntwo\nthree\n",
        )
        .unwrap();
        for last in ["THREE", "3"] {
            space.put("Garden/A.md", format!("one\ntwo\n{last}\n").into_bytes());
            let report = pull(&paths, &space, &request(&excluded));
            assert_eq!((report.merged, report.updated), (1, 0), "{last}");
            assert_eq!(
                local(&paths, "Imported/Garden/A.md").unwrap(),
                format!("ONE\ntwo\n{last}\n")
            );
        }
    }

    /// A space that records what a pull asks of it, and whether a writer
    /// held the vault lock at the time.
    struct RecordingSpace<'a> {
        inner: &'a MemorySpace,
        paths: &'a VaultPaths,
        calls: std::cell::RefCell<Vec<String>>,
    }

    impl RecordingSpace<'_> {
        fn record(&self, call: &str) {
            let locked = vulcan_core::write_lock::try_acquire_read_lock(self.paths)
                .unwrap()
                .is_none();
            self.calls
                .borrow_mut()
                .push(format!("{call}{}", if locked { " (locked)" } else { "" }));
        }
    }

    impl SpaceApi for RecordingSpace<'_> {
        fn server_version(&self) -> Result<String, SpaceError> {
            self.record("version");
            self.inner.server_version()
        }

        fn list(&self) -> Result<Vec<SpaceFileMeta>, SpaceError> {
            self.record("list");
            self.inner.list()
        }

        fn read(&self, path: &str) -> Result<crate::silverbullet::SpaceFile, SpaceError> {
            self.record(&format!("read {path}"));
            self.inner.read(path)
        }

        fn write(
            &self,
            path: &str,
            bytes: &[u8],
            condition: &crate::silverbullet::WriteCondition,
        ) -> Result<String, SpaceError> {
            self.record(&format!("write {path}"));
            self.inner.write(path, bytes, condition)
        }

        fn delete(&self, path: &str, revision: &str) -> Result<(), SpaceError> {
            self.record(&format!("delete {path}"));
            self.inner.delete(path, revision)
        }
    }

    /// SB.8's event order: the server is authenticated and its listing
    /// validated before the vault lock is taken; bodies are fetched and
    /// checked while planning, unlocked; the second listing, the writes, the
    /// state, and the rescan happen under the lock; the pulled note is
    /// indexed when the pull returns, before a route run records the
    /// completion its daemon events report. Pulled pages are never run.
    #[test]
    fn pulls_authenticate_and_validate_before_locking_and_index_before_returning() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        let page = "# A\n\n```dataviewjs\nawait dv.io.write('Escaped.md', 'ran')\n```\n\n```space-lua\nspace.writePage('Escaped', 'ran')\n```\n\n${space.writePage('Escaped', 'ran')}\n";
        space.put("Garden/A.md", page);
        let excluded = Vec::new();
        let recording = RecordingSpace {
            inner: &space,
            paths: &paths,
            calls: std::cell::RefCell::default(),
        };
        let report = pull_space(&paths, &recording, &request(&excluded), &|_| Ok(())).unwrap();
        assert_eq!(report.created, 1);
        assert_eq!(
            recording.calls.borrow().as_slice(),
            ["version", "list", "read Garden/A.md", "list (locked)"]
        );
        // Released, indexed, and kept as written.
        assert!(vulcan_core::write_lock::try_acquire_read_lock(&paths)
            .unwrap()
            .is_some());
        assert!(
            vulcan_core::resolve_note_reference(&paths, "Imported/Garden/A").is_ok(),
            "the pulled note is indexed before the pull returns"
        );
        assert_eq!(local(&paths, "Imported/Garden/A.md").unwrap(), page);
        assert!(!paths.vault_root().join("Escaped.md").exists());
        assert!(!paths
            .vault_root()
            .join("Imported/Garden/Escaped.md")
            .exists());
        assert!(report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == "space-lua"));

        // A listing with a path out of the folder stops before the lock.
        let hostile = MemorySpace::default();
        hostile.put("Garden/../.obsidian/app.json", "{}");
        let recording = RecordingSpace {
            inner: &hostile,
            paths: &paths,
            calls: std::cell::RefCell::default(),
        };
        let error = pull_space(&paths, &recording, &request(&excluded), &|_| Ok(())).unwrap_err();
        assert_eq!(error.code(), Some("remote_protocol"));
        assert_eq!(recording.calls.borrow().as_slice(), ["version", "list"]);
        assert!(!paths.vault_root().join(".obsidian").exists());
    }
}
