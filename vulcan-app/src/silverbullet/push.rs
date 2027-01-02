//! Publishing vault notes into a SilverBullet folder (roadmap SB.5.3).
//!
//! A push route selects notes (the profile's query, or everything under the
//! route's `local_root`) as its 9.41 audience, redacts links the audience
//! may not follow, converts callouts to admonitions, and writes each page
//! whose projection differs from the revision last agreed. New pages are
//! created with `If-None-Match: *` and updates carry `If-Match` with that
//! revision, so a page someone edited in the space is never overwritten
//! silently: the write is refused, reported as a conflict, and the rest of
//! the run continues. Only pages the route manages are touched; pages whose
//! notes left the selection are archived into the remote archive folder.
//!
//! Push shares the route state with pull, so a page pulled earlier is
//! published through the same mapping and a mirror route has one base.

use super::state::{
    load_state, local_hash, refuse_pending_conflicts, save_state, store_base, Mapping, RouteState,
    STATE_VERSION,
};
use super::transform::transform_outbound;
use super::{
    content_revision, SpaceApi, SpaceDiagnostic, SpaceError, SpaceFileMeta, SpaceKind,
    WriteCondition,
};
use crate::integrations::contract::{PlanAction, PlanVerb};
use crate::integrations::planner::{
    decide_departure, decide_push, Departed, DepartureDecision, Managed, PushConflict,
    PushDecision, Remote,
};
use crate::publication::{
    apply_link_replacements, gate_publication_selection, link_span, unreadable_link_replacements,
    GateOptions, LinkReplacement, PublicationAudience, PublicationAudienceSummary,
    PublicationGateReport, PublicationSource,
};
use crate::AppError;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use vulcan_core::paths::secure_read;
use vulcan_core::VaultPaths;

/// One vault file a push publishes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushSource {
    /// The vault path.
    pub local_path: String,
    /// What is published, in vault form: a note after link redaction, or an
    /// attachment's bytes.
    pub content: Vec<u8>,
    /// BLAKE3 of the file as it is on disk, which pull compares against.
    pub disk_hash: String,
    pub page: bool,
}

/// One push of one route.
#[derive(Debug, Clone)]
pub struct SpacePushRequest<'a> {
    pub route: &'a str,
    /// The normalized space URL the state is bound to.
    pub space_url: &'a str,
    /// The space folder published into; the space root when `None`.
    pub remote_root: Option<&'a str>,
    /// The vault folder whose layout the space folder mirrors.
    pub local_root: &'a str,
    /// Where pages whose notes left the selection are moved; `None` leaves
    /// them in place and forgets them.
    pub remote_archive: Option<&'a str>,
    /// Overwrite pages edited in the space since the last run (a reviewed
    /// decision, never a default).
    pub overwrite_conflicts: bool,
    pub max_files: usize,
    pub max_content_bytes: u64,
    /// Refuse the run when a page's projection would not come back from the
    /// space unchanged (mirror routes).
    pub require_round_trip: bool,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpacePushActionKind {
    Create,
    Update,
    /// The page already holds the projection; only the mapping is recorded.
    Adopt,
    /// A page edited in the space is replaced, as reviewed.
    Overwrite,
    /// The page changed in the space, or an unmanaged page is in the way;
    /// nothing is written.
    Conflict,
    /// The note left the selection; its page moves to the archive folder.
    Archive,
    /// The note left the selection; its page stays and is forgotten.
    Retain,
}

/// One planned or applied change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpacePushAction {
    pub kind: SpacePushActionKind,
    pub local_path: String,
    pub remote_path: String,
    /// The archive path, for an archive.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_remote_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl PlanAction for SpacePushAction {
    fn verb(&self) -> PlanVerb {
        match self.kind {
            SpacePushActionKind::Create => PlanVerb::Create,
            SpacePushActionKind::Update => PlanVerb::Update,
            SpacePushActionKind::Adopt => PlanVerb::Adopt,
            SpacePushActionKind::Overwrite => PlanVerb::Overwrite,
            SpacePushActionKind::Conflict => PlanVerb::Conflict,
            SpacePushActionKind::Archive => PlanVerb::Archive,
            SpacePushActionKind::Retain => PlanVerb::Retain,
        }
    }

    fn local_path(&self) -> Option<&str> {
        Some(&self.local_path)
    }
}

/// What a push planned or did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpacePushReport {
    pub route: String,
    /// What the remote is.
    pub system: SpaceKind,
    pub space_url: String,
    pub server_version: String,
    pub dry_run: bool,
    /// Whether the space was changed.
    pub applied: bool,
    pub selected: usize,
    pub unchanged: usize,
    pub created: usize,
    pub updated: usize,
    pub adopted: usize,
    pub overwritten: usize,
    pub conflicts: usize,
    pub archived: usize,
    pub retained: usize,
    pub actions: Vec<SpacePushAction>,
    pub diagnostics: Vec<SpaceDiagnostic>,
    /// The audience the push ran as, when it is bound to one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permissions: Option<PublicationAudienceSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate: Option<PublicationGateReport>,
}

impl SpacePushReport {
    /// How many pages the run writes or moves.
    #[must_use]
    pub fn changes(&self) -> usize {
        self.created + self.updated + self.overwritten + self.archived
    }
}

/// What a route publishes and as whom.
#[derive(Debug, Clone, Copy)]
pub struct PushSelection<'a> {
    pub route: &'a str,
    pub space_url: &'a str,
    pub local_root: &'a str,
    /// The profile's query; every note under `local_root` when `None`.
    pub query: Option<&'a str>,
    /// The permission profile the route or its profile binds.
    pub bound_permissions: Option<&'a str>,
    /// The permission profile the caller selected (`--permissions`).
    pub selected_permissions: Option<&'a str>,
    /// Publish every non-Markdown file under `local_root`, not only the
    /// attachments selected notes embed (mirror routes, whose space folder
    /// holds everything the vault folder does).
    pub all_files: bool,
    /// Rewrite wiki links between published notes to full space paths
    /// under this remote root (see [`space_link_replacements`]); `None`
    /// leaves links as written, as mirror routes and Git wikis need.
    pub space_links: Option<SpaceLinks<'a>>,
    pub dry_run: bool,
}

/// Where a push route's pages land, for [`PushSelection::space_links`].
#[derive(Debug, Clone, Copy)]
pub struct SpaceLinks<'a> {
    pub remote_root: Option<&'a str>,
}

/// What [`collect_push_sources`] selected.
#[derive(Debug, Clone)]
pub struct CollectedSources {
    pub sources: Vec<PushSource>,
    pub diagnostics: Vec<SpaceDiagnostic>,
    pub permissions: Option<PublicationAudienceSummary>,
    pub gate: Option<PublicationGateReport>,
}

fn under_root<'a>(path: &'a str, root: &str) -> Option<&'a str> {
    let root = root.trim_matches('/');
    if root.is_empty() {
        return Some(path);
    }
    path.strip_prefix(root)
        .and_then(|rest| rest.strip_prefix('/'))
        .filter(|rest| !rest.is_empty())
}

/// Selects the notes a push route publishes and the attachments they embed,
/// as the route's audience: the selection is bounded by what the audience
/// may read and checked by its publication gate, and links to notes it may
/// not read are redacted. Attachments outside `local_root` cannot be placed
/// in the space folder and are reported instead.
///
/// # Errors
///
/// When the audience cannot be resolved, the gate refuses the run, or the
/// selection or a file cannot be read.
#[allow(clippy::too_many_lines)]
pub fn collect_push_sources(
    paths: &VaultPaths,
    selection: &PushSelection<'_>,
) -> Result<CollectedSources, AppError> {
    let default_query = format!(
        "from notes where file.path starts_with \"{}/\"",
        selection.local_root.trim_matches('/').replace('"', "\\\"")
    );
    let query = selection.query.unwrap_or(&default_query);
    let audience = PublicationAudience::resolve(
        paths,
        selection.bound_permissions,
        selection.selected_permissions,
    )?;
    let (report, gate) = if let Some(audience) = &audience {
        let gated = gate_publication_selection(
            paths,
            audience,
            PublicationSource {
                query: Some(query),
                ..PublicationSource::default()
            },
            GateOptions {
                target: "silverbullet",
                profile: selection.route,
                remote_base_url: Some(selection.space_url),
                skip_violations: false,
                dry_run: selection.dry_run,
            },
        )?;
        (gated.report, Some(gated.gate))
    } else {
        vulcan_core::scan_vault(paths, vulcan_core::ScanMode::Incremental)
            .map_err(AppError::operation)?;
        (
            crate::export::execute_export_selection(paths, Some(query), None, None, None)?,
            None,
        )
    };
    let notes = crate::export::load_exported_notes(paths, &report)?;
    let links = crate::export::load_export_links(paths, &notes)?;
    let grouped = crate::publication::links_by_source(&links);
    let redaction = crate::export::LinkRedaction::new(None, None);
    let mut sources = Vec::new();
    let mut diagnostics = Vec::new();
    let mut attachments = BTreeSet::new();
    let published = notes
        .iter()
        .map(|note| note.note.document_path.as_str())
        .filter(|path| under_root(path, selection.local_root).is_some())
        .collect::<BTreeSet<_>>();
    for note in &notes {
        let path = &note.note.document_path;
        if under_root(path, selection.local_root).is_none() {
            diagnostics.push(SpaceDiagnostic {
                path: path.clone(),
                kind: "outside-local-root".to_string(),
                message: "selected, but outside the route's `local_root`; not published"
                    .to_string(),
            });
            continue;
        }
        let note_links = grouped.get(path).cloned().unwrap_or_default();
        let mut replacements = match &audience {
            Some(audience) => {
                unreadable_link_replacements(&note.content, &note_links, audience, &redaction)?
            }
            None => Vec::new(),
        };
        if let Some(space) = selection.space_links {
            replacements.extend(space_link_replacements(
                &note.content,
                &note_links,
                selection.local_root,
                space.remote_root,
                &published,
            )?);
        }
        let content = apply_link_replacements(&note.content, replacements);
        for link in &note_links {
            let Some(target) = link.resolved_target_path.as_deref() else {
                continue;
            };
            if super::state::is_page(target)
                || audience
                    .as_ref()
                    .is_some_and(|audience| !audience.can_read(target))
            {
                continue;
            }
            if under_root(target, selection.local_root).is_some() {
                attachments.insert(target.to_string());
            } else {
                diagnostics.push(SpaceDiagnostic {
                    path: target.to_string(),
                    kind: "attachment-outside-local-root".to_string(),
                    message: format!(
                        "embedded by `{path}` but outside the route's `local_root`; not published"
                    ),
                });
            }
        }
        sources.push(PushSource {
            local_path: path.clone(),
            disk_hash: local_hash(note.content.as_bytes()),
            content: content.into_bytes(),
            page: true,
        });
    }
    if selection.all_files {
        collect_files(
            paths,
            selection.local_root.trim_matches('/'),
            &mut attachments,
        )?;
        if let Some(audience) = &audience {
            attachments.retain(|path| audience.can_read(path));
        }
    }
    for path in attachments {
        let bytes = secure_read(paths.vault_root(), Path::new(&path))
            .map_err(|error| AppError::operation(format!("failed to read `{path}`: {error}")))?;
        sources.push(PushSource {
            local_path: path,
            disk_hash: local_hash(&bytes),
            content: bytes,
            page: false,
        });
    }
    diagnostics.sort_by(|left, right| left.path.cmp(&right.path));
    diagnostics.dedup();
    Ok(CollectedSources {
        sources,
        diagnostics,
        permissions: audience.as_ref().map(PublicationAudience::summary),
        gate,
    })
}

/// Rewrites each wiki link or embed to a note `published` alongside it to
/// the full space path of that note's page, keeping the written target as
/// the link's alias: SilverBullet resolves an exact path from the space
/// root before any name lookup, so the link reaches the same page however
/// the rest of the space is named. Headings stay; links already written as
/// the space path, links with escaped pipes (inside tables), and links to
/// anything else are left alone.
///
/// # Errors
///
/// When a link is no longer where the index recorded it.
pub fn space_link_replacements(
    content: &str,
    links: &[&crate::export::ExportLinkRecord],
    local_root: &str,
    remote_root: Option<&str>,
    published: &BTreeSet<&str>,
) -> Result<Vec<LinkReplacement>, AppError> {
    let mut replacements = Vec::new();
    for link in links {
        let Some(target) = link.resolved_target_path.as_deref() else {
            continue;
        };
        if !published.contains(target) {
            continue;
        }
        let raw = link.raw_text.as_str();
        let (embed, inner) = if let Some(rest) = raw.strip_prefix("![[") {
            (true, rest)
        } else if let Some(rest) = raw.strip_prefix("[[") {
            (false, rest)
        } else {
            continue;
        };
        let Some(inner) = inner.strip_suffix("]]") else {
            continue;
        };
        if inner.contains("\\|") {
            continue;
        }
        let (destination, alias) = match inner.split_once('|') {
            Some((destination, alias)) => (destination, Some(alias)),
            None => (inner, None),
        };
        let (page, fragment) = match destination.split_once('#') {
            Some((page, fragment)) => (page, Some(fragment)),
            None => (destination, None),
        };
        let Some(relative) = under_root(target, local_root) else {
            continue;
        };
        let remote = remote_path_for(remote_root, relative);
        let space_page = remote.strip_suffix(".md").unwrap_or(&remote);
        if page == space_page {
            continue;
        }
        let fragment = fragment.map_or_else(String::new, |fragment| format!("#{fragment}"));
        let text = if embed {
            let alias = alias.map_or_else(String::new, |alias| format!("|{alias}"));
            format!("![[{space_page}{fragment}{alias}]]")
        } else {
            format!(
                "[[{space_page}{fragment}|{}]]",
                alias.unwrap_or(destination)
            )
        };
        let (start, end) = link_span(content, link)?;
        replacements.push(LinkReplacement { start, end, text });
    }
    Ok(replacements)
}

/// Every non-Markdown file under `folder`, skipping hidden entries.
fn collect_files(
    paths: &VaultPaths,
    folder: &str,
    files: &mut BTreeSet<String>,
) -> Result<(), AppError> {
    let directory = paths.vault_root().join(folder);
    let entries = match std::fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(AppError::operation(error)),
    };
    for entry in entries {
        let entry = entry.map_err(AppError::operation)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = if folder.is_empty() {
            name
        } else {
            format!("{folder}/{name}")
        };
        let file_type = entry.file_type().map_err(AppError::operation)?;
        if file_type.is_dir() {
            collect_files(paths, &path, files)?;
        } else if file_type.is_file() && !super::state::is_page(&path) {
            files.insert(path);
        }
    }
    Ok(())
}

fn remote_path_for(remote_root: Option<&str>, relative: &str) -> String {
    match remote_root
        .map(|root| root.trim_matches('/'))
        .filter(|root| !root.is_empty())
    {
        Some(root) => format!("{root}/{relative}"),
        None => relative.to_string(),
    }
}

/// The archive path for `remote_path`, unique against `taken`.
fn archive_path(archive: &str, remote_root: Option<&str>, remote_path: &str) -> String {
    let relative = remote_root
        .map(|root| root.trim_matches('/'))
        .filter(|root| !root.is_empty())
        .and_then(|root| {
            remote_path
                .strip_prefix(root)
                .and_then(|rest| rest.strip_prefix('/'))
        })
        .unwrap_or(remote_path);
    format!("{}/{relative}", archive.trim_matches('/'))
}

enum Planned {
    Write {
        remote_path: String,
        local_path: String,
        projection: Vec<u8>,
        condition: WriteCondition,
        base_text: Option<String>,
        disk_hash: String,
        content_type: &'static str,
        action: usize,
    },
    Record {
        remote_path: String,
        mapping: Mapping,
        base_text: Option<String>,
    },
    Archive {
        remote_path: String,
        to: String,
        revision: String,
        action: usize,
    },
    Forget {
        remote_path: String,
    },
}

/// The revision of `remote_path` now, reading it only when the listing
/// shows it changed since `mapping` was recorded.
fn current_revision(
    space: &dyn SpaceApi,
    listing: &BTreeMap<String, SpaceFileMeta>,
    remote_path: &str,
    mapping: &Mapping,
) -> Result<Option<String>, AppError> {
    let Some(meta) = listing.get(remote_path) else {
        return Ok(None);
    };
    if mapping.last_modified != 0
        && meta.last_modified == mapping.last_modified
        && meta.size == mapping.size
    {
        return Ok(Some(mapping.revision.clone()));
    }
    match space.read(remote_path) {
        Ok(file) => Ok(Some(file.revision)),
        Err(SpaceError::NotFound) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn content_type_for(page: bool, path: &str) -> &'static str {
    if page {
        return "text/markdown";
    }
    match Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

/// Publishes `sources` into the route's space folder. A dry run plans
/// only; a live run writes each change under its precondition, reports a
/// refused write as a conflict and continues, and saves the route state as
/// it goes.
///
/// # Errors
///
/// On space failures other than refused preconditions, malformed state, or
/// a selection over the route's limits.
#[allow(clippy::too_many_lines)]
pub fn push_space(
    paths: &VaultPaths,
    space: &dyn SpaceApi,
    request: &SpacePushRequest<'_>,
    collected: CollectedSources,
) -> Result<SpacePushReport, AppError> {
    let kind = space.kind();
    let server_version = space.server_version()?;
    let mut state = load_state(paths, kind, request.route)?.unwrap_or_else(|| RouteState {
        version: STATE_VERSION,
        space_url: request.space_url.to_string(),
        server_version: server_version.clone(),
        files: BTreeMap::new(),
    });
    if state.space_url != request.space_url && !state.files.is_empty() {
        return Err(AppError::operation_with_code(
            "route_state_invalid",
            format!(
                "route `{}` is bound to {}, not {}; remove its state to bind it to the new space",
                request.route, state.space_url, request.space_url
            ),
        ));
    }
    // A page whose local file still holds conflict markers is never pushed.
    refuse_pending_conflicts(&state, request.route)?;
    let CollectedSources {
        sources,
        mut diagnostics,
        permissions,
        gate,
    } = collected;
    if sources.len() > request.max_files {
        return Err(AppError::operation_with_code(
            "remote_too_large",
            format!(
                "the push selects {} files, more than the route's limit of {}",
                sources.len(),
                request.max_files
            ),
        ));
    }
    let listing = space
        .list()?
        .into_iter()
        .map(|file| (file.name.clone(), file))
        .collect::<BTreeMap<_, _>>();
    let mut report = SpacePushReport {
        route: request.route.to_string(),
        system: kind,
        space_url: request.space_url.to_string(),
        server_version: server_version.clone(),
        dry_run: request.dry_run,
        applied: false,
        selected: sources.len(),
        unchanged: 0,
        created: 0,
        updated: 0,
        adopted: 0,
        overwritten: 0,
        conflicts: 0,
        archived: 0,
        retained: 0,
        actions: Vec::new(),
        diagnostics: Vec::new(),
        permissions,
        gate,
    };
    let mut plan = Vec::new();
    let mut published = BTreeSet::new();
    let mut unstable = Vec::new();
    let mut total_bytes = 0_u64;
    for source in sources {
        let relative = under_root(&source.local_path, request.local_root)
            .unwrap_or(&source.local_path)
            .to_string();
        let remote_path = remote_path_for(request.remote_root, &relative);
        if !super::is_safe_space_path(&remote_path) || kind.is_control_path(&remote_path) {
            diagnostics.push(SpaceDiagnostic {
                path: source.local_path.clone(),
                kind: "unsafe-remote-path".to_string(),
                message: format!("would land at `{remote_path}`, which a route may not write"),
            });
            continue;
        }
        published.insert(remote_path.clone());
        let (projection, base_text) = if source.page {
            match String::from_utf8(source.content.clone()) {
                Ok(text) if !kind.transforms() => (text.clone().into_bytes(), Some(text)),
                Ok(text) => {
                    let page = transform_outbound(&source.local_path, &text, &mut diagnostics);
                    if request.require_round_trip
                        && super::transform::transform_inbound(&remote_path, &page, &mut Vec::new())
                            != text
                    {
                        unstable.push(source.local_path.clone());
                    }
                    (page.into_bytes(), Some(text))
                }
                Err(_) => (source.content.clone(), None),
            }
        } else {
            (source.content.clone(), None)
        };
        total_bytes = total_bytes.saturating_add(projection.len() as u64);
        if total_bytes > request.max_content_bytes {
            return Err(SpaceError::TooLarge {
                limit: request.max_content_bytes,
            }
            .into());
        }
        let revision = content_revision(&projection);
        let mapping = state.files.get(&remote_path).cloned();
        let mut action = |kind, reason: Option<&str>| {
            report.actions.push(SpacePushAction {
                kind,
                local_path: source.local_path.clone(),
                remote_path: remote_path.clone(),
                to_remote_path: None,
                reason: reason.map(str::to_string),
            });
            report.actions.len() - 1
        };
        let current = match &mapping {
            Some(mapping) => current_revision(space, &listing, &remote_path, mapping)?,
            None if listing.contains_key(&remote_path) => Some(space.read(&remote_path)?.revision),
            None => None,
        };
        let write = |condition, action| Planned::Write {
            remote_path: remote_path.clone(),
            local_path: source.local_path.clone(),
            projection: projection.clone(),
            condition,
            base_text: base_text.clone(),
            disk_hash: source.disk_hash.clone(),
            content_type: content_type_for(source.page, &source.local_path),
            action,
        };
        let managed = mapping.as_ref().map(|mapping| Managed {
            projection_unchanged: mapping.revision == revision,
            local_unchanged: mapping.local_hash == source.disk_hash,
        });
        let remote = current
            .as_ref()
            .map_or(Remote::Absent, |current| Remote::Present {
                holds_projection: *current == revision,
                unchanged: mapping
                    .as_ref()
                    .is_some_and(|mapping| *current == mapping.revision),
            });
        let decision = decide_push(managed, remote, request.overwrite_conflicts);
        match decision {
            PushDecision::Unchanged => report.unchanged += 1,
            PushDecision::Refresh | PushDecision::Adopt => {
                if decision == PushDecision::Adopt {
                    report.adopted += 1;
                    action(SpacePushActionKind::Adopt, None);
                } else {
                    report.unchanged += 1;
                }
                plan.push(Planned::Record {
                    remote_path: remote_path.clone(),
                    mapping: Mapping {
                        local_path: source.local_path.clone(),
                        revision: revision.clone(),
                        last_modified: listing
                            .get(&remote_path)
                            .map_or(0, |meta| meta.last_modified),
                        size: projection.len() as u64,
                        content_type: content_type_for(source.page, &source.local_path).to_string(),
                        local_hash: source.disk_hash.clone(),
                        base: None,
                        pending: None,
                    },
                    base_text: base_text.clone(),
                });
            }
            PushDecision::RemoteDrift => {
                // Nothing to publish; the page changed in the space, which a
                // pull (or a reviewed overwrite once the note changes) settles.
                report.unchanged += 1;
                diagnostics.push(SpaceDiagnostic {
                    path: source.local_path.clone(),
                    kind: "remote-drift".to_string(),
                    message: format!("`{remote_path}` was edited in the space; the note is unchanged, so nothing was written"),
                });
            }
            PushDecision::Create => {
                report.created += 1;
                let index = action(SpacePushActionKind::Create, None);
                plan.push(write(WriteCondition::Create, index));
            }
            PushDecision::Update => {
                report.updated += 1;
                let index = action(SpacePushActionKind::Update, None);
                let current = current.clone().expect("an update has a remote page");
                plan.push(write(WriteCondition::Matches(current), index));
            }
            PushDecision::Overwrite => {
                report.overwritten += 1;
                let index = action(
                    SpacePushActionKind::Overwrite,
                    Some("changed in the space since the last run; overwriting as reviewed"),
                );
                let condition = current
                    .clone()
                    .map_or(WriteCondition::Create, WriteCondition::Matches);
                plan.push(write(condition, index));
            }
            PushDecision::Conflict(conflict) => {
                report.conflicts += 1;
                action(
                    SpacePushActionKind::Conflict,
                    Some(match conflict {
                        PushConflict::Unmanaged => "a page the route does not manage is in the way",
                        PushConflict::RemoteDeleted => "deleted in the space since the last run",
                        PushConflict::RemoteEdited => "edited in the space since the last run",
                    }),
                );
            }
        }
    }

    // Managed pages whose notes left the selection.
    let local_root = request.local_root.trim_matches('/');
    let departed = state
        .files
        .iter()
        .filter(|(remote_path, mapping)| {
            !published.contains(*remote_path)
                && (local_root.is_empty() || under_root(&mapping.local_path, local_root).is_some())
                && request.remote_root.is_none_or(|root| {
                    under_root(remote_path, root).is_some() || root.trim_matches('/').is_empty()
                })
        })
        .map(|(remote_path, mapping)| (remote_path.clone(), mapping.clone()))
        .collect::<Vec<_>>();
    for (remote_path, mapping) in departed {
        let push_action = |kind, to: Option<String>, reason: &str| SpacePushAction {
            kind,
            local_path: mapping.local_path.clone(),
            remote_path: remote_path.clone(),
            to_remote_path: to,
            reason: Some(reason.to_string()),
        };
        let current = current_revision(space, &listing, &remote_path, &mapping)?;
        let remote = match &current {
            None => Departed::Absent,
            Some(current) if *current == mapping.revision => Departed::Unchanged,
            Some(_) => Departed::Edited,
        };
        match decide_departure(remote, request.remote_archive.is_some()) {
            DepartureDecision::Forget => {
                plan.push(Planned::Forget {
                    remote_path: remote_path.clone(),
                });
            }
            DepartureDecision::Archive => {
                let archive = request.remote_archive.expect("archiving needs an archive");
                let to = archive_path(archive, request.remote_root, &remote_path);
                report.archived += 1;
                report.actions.push(push_action(
                    SpacePushActionKind::Archive,
                    Some(to.clone()),
                    "the note left the selection",
                ));
                plan.push(Planned::Archive {
                    remote_path: remote_path.clone(),
                    to,
                    revision: current.expect("an archived page exists"),
                    action: report.actions.len() - 1,
                });
            }
            DepartureDecision::Conflict => {
                report.conflicts += 1;
                report.actions.push(push_action(
                    SpacePushActionKind::Conflict,
                    None,
                    "the note left the selection, but the page was edited in the space; not archived",
                ));
            }
            DepartureDecision::Retain => {
                report.retained += 1;
                report.actions.push(push_action(
                    SpacePushActionKind::Retain,
                    None,
                    "the note left the selection; the page stays in the space",
                ));
                plan.push(Planned::Forget {
                    remote_path: remote_path.clone(),
                });
            }
        }
    }
    if !unstable.is_empty() {
        return Err(AppError::operation_with_code(
            "unstable_projection",
            format!(
                "a mirror route needs pages that come back from SilverBullet unchanged, but these would not: {}; a literal `> **note**` quote opener is the usual cause",
                unstable.join(", ")
            ),
        ));
    }
    report.diagnostics = diagnostics;
    if request.dry_run {
        return Ok(report);
    }

    state.space_url = request.space_url.to_string();
    state.server_version = server_version;
    let refused = |report: &mut SpacePushReport, index: usize, kind: SpacePushActionKind| {
        let action = &mut report.actions[index];
        match kind {
            SpacePushActionKind::Create => report.created -= 1,
            SpacePushActionKind::Update => report.updated -= 1,
            SpacePushActionKind::Overwrite => report.overwritten -= 1,
            SpacePushActionKind::Archive => report.archived -= 1,
            _ => {}
        }
        report.conflicts += 1;
        action.kind = SpacePushActionKind::Conflict;
        action.reason = Some("the page changed in the space while the push ran (412)".to_string());
    };
    let mut result = Ok(());
    for change in plan {
        let step = match change {
            Planned::Write {
                remote_path,
                local_path,
                projection,
                condition,
                base_text,
                disk_hash,
                content_type,
                action,
            } => match space.write(&remote_path, &projection, &condition) {
                Ok(revision) => (|| {
                    let base = base_text
                        .map(|text| store_base(paths, kind, request.route, &text))
                        .transpose()?;
                    state.files.insert(
                        remote_path,
                        Mapping {
                            local_path,
                            revision,
                            // Unknown until the next listing; zero makes the
                            // next run read the page to check for drift.
                            last_modified: 0,
                            size: projection.len() as u64,
                            content_type: content_type.to_string(),
                            local_hash: disk_hash,
                            base,
                            pending: None,
                        },
                    );
                    Ok(())
                })(),
                Err(SpaceError::PreconditionFailed { .. }) => {
                    let action_kind = report.actions[action].kind;
                    refused(&mut report, action, action_kind);
                    Ok(())
                }
                Err(error) => Err(AppError::from(error)),
            },
            Planned::Record {
                remote_path,
                mut mapping,
                base_text,
            } => (|| {
                mapping.base = match base_text {
                    Some(text) => Some(store_base(paths, kind, request.route, &text)?),
                    None => state
                        .files
                        .get(&remote_path)
                        .and_then(|existing| existing.base.clone()),
                };
                state.files.insert(remote_path, mapping);
                Ok(())
            })(),
            Planned::Archive {
                remote_path,
                to,
                revision,
                action,
            } => match archive_page(space, &remote_path, &to, &revision) {
                Ok(()) => {
                    state.files.remove(&remote_path);
                    Ok(())
                }
                Err(SpaceError::PreconditionFailed { .. }) => {
                    refused(&mut report, action, SpacePushActionKind::Archive);
                    Ok(())
                }
                Err(error) => Err(AppError::from(error)),
            },
            Planned::Forget { remote_path } => {
                state.files.remove(&remote_path);
                Ok(())
            }
        };
        if let Err(error) = step {
            result = Err(error);
            break;
        }
    }
    // Keep what was written even when a later step failed.
    save_state(paths, kind, request.route, &state)?;
    result?;
    report.applied = true;
    Ok(report)
}

/// Copies the page to `to` (never over an existing page), then deletes it
/// if it is still at `revision`. A page edited meanwhile keeps its copy and
/// its original.
fn archive_page(
    space: &dyn SpaceApi,
    remote_path: &str,
    to: &str,
    revision: &str,
) -> Result<(), SpaceError> {
    let file = space.read(remote_path)?;
    if file.revision != revision {
        return Err(SpaceError::PreconditionFailed {
            current: Some(file.revision),
        });
    }
    match space.write(to, &file.bytes, &WriteCondition::Create) {
        Ok(_) => {}
        // An earlier interrupted run already archived the same bytes.
        Err(SpaceError::PreconditionFailed { current }) if current.as_deref() == Some(revision) => {
        }
        Err(error) => return Err(error),
    }
    space.delete(remote_path, revision)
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

    fn request() -> SpacePushRequest<'static> {
        SpacePushRequest {
            route: "garden",
            space_url: "https://sb.example/notes/",
            remote_root: Some("Garden"),
            local_root: "Publish/Garden",
            remote_archive: Some("Garden/_archive"),
            overwrite_conflicts: false,
            max_files: 100,
            max_content_bytes: 1_000_000,
            require_round_trip: false,
            dry_run: false,
        }
    }

    fn page(path: &str, text: &str) -> PushSource {
        PushSource {
            local_path: path.to_string(),
            content: text.as_bytes().to_vec(),
            disk_hash: local_hash(text.as_bytes()),
            page: true,
        }
    }

    fn sources(sources: Vec<PushSource>) -> CollectedSources {
        CollectedSources {
            sources,
            diagnostics: Vec::new(),
            permissions: None,
            gate: None,
        }
    }

    fn push(paths: &VaultPaths, space: &MemorySpace, list: Vec<PushSource>) -> SpacePushReport {
        push_space(paths, space, &request(), sources(list)).expect("push")
    }

    fn remote(space: &MemorySpace, path: &str) -> Option<String> {
        space
            .get(path)
            .map(|bytes| String::from_utf8(bytes).expect("utf-8"))
    }

    #[test]
    fn links_between_published_notes_become_space_paths() {
        let content = "[[Roses]] [[Roses#Thorns]] [[Roses|the roses]] ![[Roses]] \
                       [[Garden/Roses]] [[Elsewhere]] [[Roses\\|t]] [x](Roses.md)";
        let link = |raw: &str, target: &str| crate::export::ExportLinkRecord {
            source_document_path: "Publish/Garden/Index.md".into(),
            raw_text: raw.into(),
            link_kind: "wikilink".into(),
            display_text: None,
            target_path_candidate: None,
            target_heading: None,
            target_block: None,
            resolved_target_path: Some(target.into()),
            origin_context: "body".into(),
            byte_offset: i64::try_from(content.find(raw).expect("raw in content")).unwrap(),
            resolved_target_extension: Some("md".into()),
        };
        let records = [
            link("[[Roses]]", "Publish/Garden/Roses.md"),
            link("[[Roses#Thorns]]", "Publish/Garden/Roses.md"),
            link("[[Roses|the roses]]", "Publish/Garden/Roses.md"),
            link("![[Roses]]", "Publish/Garden/Roses.md"),
            link("[[Garden/Roses]]", "Publish/Garden/Roses.md"),
            link("[[Elsewhere]]", "Elsewhere.md"),
            link("[[Roses\\|t]]", "Publish/Garden/Roses.md"),
            link("[x](Roses.md)", "Publish/Garden/Roses.md"),
        ];
        let links = records.iter().collect::<Vec<_>>();
        let published = BTreeSet::from(["Publish/Garden/Roses.md"]);
        let replacements = space_link_replacements(
            content,
            &links,
            "Publish/Garden",
            Some("Garden"),
            &published,
        )
        .unwrap();
        assert_eq!(
            apply_link_replacements(content, replacements),
            "[[Garden/Roses|Roses]] [[Garden/Roses#Thorns|Roses#Thorns]] \
             [[Garden/Roses|the roses]] ![[Garden/Roses]] [[Garden/Roses]] [[Elsewhere]] \
             [[Roses\\|t]] [x](Roses.md)"
        );

        // A link the index placed elsewhere is refused, not guessed at.
        let mut moved = link("[[Roses]]", "Publish/Garden/Roses.md");
        moved.byte_offset += 1;
        assert!(space_link_replacements(
            content,
            &[&moved],
            "Publish/Garden",
            Some("Garden"),
            &published
        )
        .is_err());
    }

    #[test]
    fn first_push_creates_pages_and_repeats_are_unchanged() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        let notes = || {
            vec![
                page(
                    "Publish/Garden/Roses.md",
                    "# Roses\n\n> [!warning] Thorns\n",
                ),
                PushSource {
                    local_path: "Publish/Garden/img/rose.png".into(),
                    content: vec![0, 1, 2],
                    disk_hash: local_hash(&[0, 1, 2]),
                    page: false,
                },
            ]
        };
        let plan = push_space(
            &paths,
            &space,
            &SpacePushRequest {
                dry_run: true,
                ..request()
            },
            sources(notes()),
        )
        .unwrap();
        assert_eq!(plan.created, 2);
        assert!(space.paths().is_empty(), "a dry run writes nothing");

        let report = push(&paths, &space, notes());
        assert!(report.applied);
        assert_eq!(report.created, 2);
        assert_eq!(
            remote(&space, "Garden/Roses.md").unwrap(),
            "# Roses\n\n> **warning** Thorns\n"
        );
        assert_eq!(space.get("Garden/img/rose.png").unwrap(), vec![0, 1, 2]);
        assert!(report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == "callout"));

        let again = push(&paths, &space, notes());
        assert_eq!((again.unchanged, again.changes()), (2, 0));
        assert!(again.actions.is_empty());
    }

    #[test]
    fn local_edits_update_and_remote_drift_is_a_conflict_unless_reviewed() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        push(&paths, &space, vec![page("Publish/Garden/A.md", "one\n")]);

        let updated = push(&paths, &space, vec![page("Publish/Garden/A.md", "two\n")]);
        assert_eq!(updated.updated, 1);
        assert_eq!(remote(&space, "Garden/A.md").unwrap(), "two\n");

        // Someone edits the page in SilverBullet.
        space.put("Garden/A.md", "theirs\n");
        let conflicted = push(&paths, &space, vec![page("Publish/Garden/A.md", "three\n")]);
        assert_eq!((conflicted.conflicts, conflicted.updated), (1, 0));
        assert_eq!(remote(&space, "Garden/A.md").unwrap(), "theirs\n");

        // A note unchanged since the last push does not conflict with remote
        // drift: nothing is written, and the drift is reported.
        let quiet = push(&paths, &space, vec![page("Publish/Garden/A.md", "two\n")]);
        assert_eq!((quiet.conflicts, quiet.unchanged), (0, 1));
        assert_eq!(quiet.diagnostics[0].kind, "remote-drift");
        assert_eq!(remote(&space, "Garden/A.md").unwrap(), "theirs\n");

        let overwritten = push_space(
            &paths,
            &space,
            &SpacePushRequest {
                overwrite_conflicts: true,
                ..request()
            },
            sources(vec![page("Publish/Garden/A.md", "three\n")]),
        )
        .unwrap();
        assert_eq!(overwritten.overwritten, 1);
        assert_eq!(remote(&space, "Garden/A.md").unwrap(), "three\n");
    }

    #[test]
    fn unmanaged_pages_are_never_overwritten_but_identical_ones_are_adopted() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        space.put("Garden/Theirs.md", "someone else's\n");
        space.put("Garden/Same.md", "same\n");
        let report = push(
            &paths,
            &space,
            vec![
                page("Publish/Garden/Theirs.md", "mine\n"),
                page("Publish/Garden/Same.md", "same\n"),
            ],
        );
        assert_eq!((report.conflicts, report.adopted), (1, 1));
        assert_eq!(
            remote(&space, "Garden/Theirs.md").unwrap(),
            "someone else's\n"
        );
    }

    #[test]
    fn a_write_refused_mid_run_is_reported_and_the_rest_proceed() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        push(&paths, &space, vec![page("Publish/Garden/A.md", "one\n")]);
        // The page is edited with a same-size body, and the recorded listing
        // metadata is made to match, so planning takes the page as unchanged
        // and only the write's `If-Match` catches the edit.
        space.put("Garden/A.md", "xyz\n");
        let listing = space.list().unwrap();
        let mut state = load_state(&paths, SpaceKind::SilverBullet, "garden")
            .unwrap()
            .unwrap();
        state.files.get_mut("Garden/A.md").unwrap().last_modified = listing[0].last_modified;
        save_state(&paths, SpaceKind::SilverBullet, "garden", &state).unwrap();

        let report = push(
            &paths,
            &space,
            vec![
                page("Publish/Garden/A.md", "two\n"),
                page("Publish/Garden/B.md", "new\n"),
            ],
        );
        assert_eq!(
            (report.conflicts, report.updated, report.created),
            (1, 0, 1)
        );
        assert!(report.applied);
        assert_eq!(remote(&space, "Garden/A.md").unwrap(), "xyz\n");
        assert_eq!(remote(&space, "Garden/B.md").unwrap(), "new\n");
    }

    #[test]
    fn notes_leaving_the_selection_archive_or_stay() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        push(
            &paths,
            &space,
            vec![
                page("Publish/Garden/Keep.md", "keep\n"),
                page("Publish/Garden/Old.md", "old\n"),
                page("Publish/Garden/Edited.md", "edited\n"),
            ],
        );
        space.put("Garden/Edited.md", "theirs\n");
        let report = push(
            &paths,
            &space,
            vec![page("Publish/Garden/Keep.md", "keep\n")],
        );
        assert_eq!((report.archived, report.conflicts), (1, 1));
        assert!(space.get("Garden/Old.md").is_none());
        assert_eq!(remote(&space, "Garden/_archive/Old.md").unwrap(), "old\n");
        assert_eq!(remote(&space, "Garden/Edited.md").unwrap(), "theirs\n");

        let retain = SpacePushRequest {
            remote_archive: None,
            ..request()
        };
        let (_dir2, other) = vault();
        let space = MemorySpace::default();
        push_space(
            &other,
            &space,
            &retain,
            sources(vec![page("Publish/Garden/A.md", "a\n")]),
        )
        .unwrap();
        let report = push_space(&other, &space, &retain, sources(Vec::new())).unwrap();
        assert_eq!(report.retained, 1);
        assert_eq!(remote(&space, "Garden/A.md").unwrap(), "a\n");
        let again = push_space(&other, &space, &retain, sources(Vec::new())).unwrap();
        assert!(again.actions.is_empty(), "a retained page is forgotten");
    }

    #[test]
    fn limits_and_unsafe_paths_are_enforced() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        let small = SpacePushRequest {
            max_files: 1,
            ..request()
        };
        let two = vec![
            page("Publish/Garden/A.md", "a\n"),
            page("Publish/Garden/B.md", "b\n"),
        ];
        assert_eq!(
            push_space(&paths, &space, &small, sources(two))
                .unwrap_err()
                .code(),
            Some("remote_too_large")
        );
        let report = push(
            &paths,
            &space,
            vec![page("Publish/Garden/.hidden.md", "x\n")],
        );
        assert_eq!(report.created, 0);
        assert_eq!(report.diagnostics[0].kind, "unsafe-remote-path");
    }

    #[test]
    fn pushed_pages_pull_back_without_changes() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        std::fs::create_dir_all(paths.vault_root().join("Publish/Garden")).unwrap();
        let text = "# Roses\n\n> [!note] Hi\n";
        std::fs::write(paths.vault_root().join("Publish/Garden/Roses.md"), text).unwrap();
        push(&paths, &space, vec![page("Publish/Garden/Roses.md", text)]);
        let excluded = Vec::new();
        let pulled = crate::silverbullet::pull_space(
            &paths,
            &space,
            &crate::silverbullet::SpacePullRequest {
                route: "garden",
                space_url: "https://sb.example/notes/",
                remote_root: Some("Garden"),
                local_root: "Publish/Garden",
                excluded: &excluded,
                authority: crate::silverbullet::SpacePullAuthority::Review,
                missing: crate::silverbullet::SpaceMissingPolicy::Retain,
                apply_remote_moves: false,
                conflict_markers: false,
                link_transforms: false,
                max_files: 100,
                max_content_bytes: 1_000_000,
                dry_run: false,
            },
            &|_| Ok(()),
        )
        .unwrap();
        assert_eq!(pulled.changes() + pulled.conflicts, 0, "{pulled:?}");
        assert_eq!(
            std::fs::read_to_string(paths.vault_root().join("Publish/Garden/Roses.md")).unwrap(),
            text
        );
    }

    /// One mirror run, as the route runner composes it: pull, then push of
    /// every file under the local root.
    fn mirror(
        paths: &VaultPaths,
        space: &MemorySpace,
    ) -> (crate::silverbullet::SpacePullReport, SpacePushReport) {
        let pulled = mirror_pull(paths, space, false).expect("pull phase");
        (pulled, mirror_push(paths, space).expect("push phase"))
    }

    fn mirror_pull(
        paths: &VaultPaths,
        space: &MemorySpace,
        conflict_markers: bool,
    ) -> Result<crate::silverbullet::SpacePullReport, AppError> {
        let excluded = vec!["Garden/_archive".to_string()];
        crate::silverbullet::pull_space(
            paths,
            space,
            &crate::silverbullet::SpacePullRequest {
                route: "garden",
                space_url: "https://sb.example/notes/",
                remote_root: Some("Garden"),
                local_root: "Publish/Garden",
                excluded: &excluded,
                authority: crate::silverbullet::SpacePullAuthority::Review,
                missing: crate::silverbullet::SpaceMissingPolicy::Archive("Archive/Garden".into()),
                apply_remote_moves: true,
                conflict_markers,
                link_transforms: false,
                max_files: 100,
                max_content_bytes: 1_000_000,
                dry_run: false,
            },
            &|_| Ok(()),
        )
    }

    fn mirror_push(paths: &VaultPaths, space: &MemorySpace) -> Result<SpacePushReport, AppError> {
        vulcan_core::scan_vault(paths, vulcan_core::ScanMode::Incremental).expect("scan");
        let collected = collect_push_sources(
            paths,
            &PushSelection {
                route: "garden",
                space_url: "https://sb.example/notes/",
                local_root: "Publish/Garden",
                query: None,
                bound_permissions: None,
                selected_permissions: None,
                all_files: true,
                space_links: None,
                dry_run: false,
            },
        )
        .expect("sources");
        push_space(
            paths,
            space,
            &SpacePushRequest {
                require_round_trip: true,
                ..request()
            },
            collected,
        )
    }

    #[test]
    fn mirror_conflicts_wait_for_review_and_continue_pushes_the_resolution() {
        use crate::silverbullet::{space_conflicts, SpaceConflictOperation};
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        space.put("Garden/A.md", "one\ntwo\nthree\n");
        mirror(&paths, &space);
        space.put("Garden/A.md", "one\ntwo\nremote\n");
        write_local(&paths, "Publish/Garden/A.md", "one\ntwo\nlocal\n");

        let marked = mirror_pull(&paths, &space, true).expect("marking pull");
        assert_eq!((marked.conflict_markers, marked.conflicts), (1, 0));
        assert!(read_local(&paths, "Publish/Garden/A.md")
            .unwrap()
            .contains(">>>>>>> SILVERBULLET Garden/A.md"));
        // Neither phase runs while the markers wait for review.
        let refused = mirror_push(&paths, &space).unwrap_err();
        assert_eq!(refused.code(), Some("conflicts_unresolved"));
        let refused = mirror_pull(&paths, &space, true).unwrap_err();
        assert_eq!(refused.code(), Some("conflicts_unresolved"));
        assert_eq!(remote(&space, "Garden/A.md").unwrap(), "one\ntwo\nremote\n");

        write_local(&paths, "Publish/Garden/A.md", "one\ntwo\nboth\n");
        let continued = space_conflicts(
            &paths,
            SpaceKind::SilverBullet,
            "garden",
            SpaceConflictOperation::Continue,
            false,
            &|_| Ok(()),
        )
        .expect("continue");
        assert_eq!((continued.continued, continued.applied), (1, true));

        // The resolution is a local edit against the remote version, so the
        // next run pushes it under that version's precondition.
        let (pulled, pushed) = mirror(&paths, &space);
        assert_eq!((pulled.changes(), pulled.conflicts), (0, 0));
        assert_eq!((pushed.updated, pushed.conflicts), (1, 0));
        assert_eq!(remote(&space, "Garden/A.md").unwrap(), "one\ntwo\nboth\n");
        let (pulled, pushed) = mirror(&paths, &space);
        assert_eq!((pulled.changes(), pushed.changes()), (0, 0));
    }

    fn write_local(paths: &VaultPaths, path: &str, text: &str) {
        let path = paths.vault_root().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn read_local(paths: &VaultPaths, path: &str) -> Option<String> {
        std::fs::read_to_string(paths.vault_root().join(path)).ok()
    }

    #[test]
    fn mirror_runs_merge_both_sides_and_settle() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        space.put("Garden/A.md", "> **note** Hi\none\ntwo\nthree\n");
        space.put("Garden/pic.png", vec![9_u8, 9]);
        write_local(&paths, "Publish/Garden/Local.md", "# Local\n");

        let (pulled, pushed) = mirror(&paths, &space);
        assert_eq!((pulled.created, pushed.created), (2, 1));
        assert_eq!(remote(&space, "Garden/Local.md").unwrap(), "# Local\n");
        assert_eq!(
            read_local(&paths, "Publish/Garden/A.md").unwrap(),
            "> [!note] Hi\none\ntwo\nthree\n"
        );
        // The unembedded attachment the pull brought in is not archived.
        assert_eq!(pushed.archived, 0, "{pushed:?}");

        // Separate edits on both sides merge locally, then go out.
        space.put("Garden/A.md", "> **note** Hi\none\ntwo\nTHREE\n");
        write_local(
            &paths,
            "Publish/Garden/A.md",
            "> [!note] Hi\nONE\ntwo\nthree\n",
        );
        let (pulled, pushed) = mirror(&paths, &space);
        assert_eq!((pulled.merged, pushed.updated), (1, 1));
        assert_eq!(
            remote(&space, "Garden/A.md").unwrap(),
            "> **note** Hi\nONE\ntwo\nTHREE\n"
        );

        // Nothing changes on a repeat.
        let (pulled, pushed) = mirror(&paths, &space);
        assert_eq!(pulled.changes() + pulled.conflicts, 0, "{pulled:?}");
        assert_eq!(pushed.changes() + pushed.conflicts, 0, "{pushed:?}");
    }

    #[test]
    fn mirror_runs_follow_deletes_on_either_side() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        space.put("Garden/Theirs.md", "theirs\n");
        write_local(&paths, "Publish/Garden/Mine.md", "mine\n");
        mirror(&paths, &space);

        space.remove("Garden/Theirs.md");
        std::fs::remove_file(paths.vault_root().join("Publish/Garden/Mine.md")).unwrap();
        let (pulled, pushed) = mirror(&paths, &space);
        assert_eq!((pulled.archived, pushed.archived), (1, 1));
        assert!(read_local(&paths, "Publish/Garden/Theirs.md").is_none());
        assert_eq!(
            read_local(&paths, "Archive/Garden/Theirs.md").unwrap(),
            "theirs\n"
        );
        assert!(space.get("Garden/Mine.md").is_none());
        assert_eq!(remote(&space, "Garden/_archive/Mine.md").unwrap(), "mine\n");

        // The archive is never pulled back.
        let (pulled, pushed) = mirror(&paths, &space);
        assert_eq!(pulled.changes() + pushed.changes(), 0);
        assert!(read_local(&paths, "Publish/Garden/_archive/Mine.md").is_none());
    }

    #[test]
    fn mirror_pushes_refuse_pages_that_would_not_come_back_unchanged() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        let unstable = page("Publish/Garden/Bold.md", "> **note** literally bold\n");
        let error = push_space(
            &paths,
            &space,
            &SpacePushRequest {
                require_round_trip: true,
                ..request()
            },
            sources(vec![unstable.clone()]),
        )
        .unwrap_err();
        assert_eq!(error.code(), Some("unstable_projection"));
        assert!(space.paths().is_empty());
        // A plain push route publishes it as an admonition.
        assert_eq!(push(&paths, &space, vec![unstable]).created, 1);
    }

    /// A space whose transport fails after `writes` more writes, as a
    /// connection that drops mid-run would.
    struct DroppingSpace<'a> {
        inner: &'a MemorySpace,
        writes: std::cell::Cell<usize>,
    }

    impl SpaceApi for DroppingSpace<'_> {
        fn server_version(&self) -> Result<String, SpaceError> {
            self.inner.server_version()
        }

        fn list(&self) -> Result<Vec<crate::silverbullet::SpaceFileMeta>, SpaceError> {
            self.inner.list()
        }

        fn read(&self, path: &str) -> Result<crate::silverbullet::SpaceFile, SpaceError> {
            self.inner.read(path)
        }

        fn write(
            &self,
            path: &str,
            bytes: &[u8],
            condition: &crate::silverbullet::WriteCondition,
        ) -> Result<String, SpaceError> {
            let left = self.writes.get();
            if left == 0 {
                return Err(SpaceError::Transport("connection reset".into()));
            }
            self.writes.set(left - 1);
            self.inner.write(path, bytes, condition)
        }

        fn delete(&self, path: &str, revision: &str) -> Result<(), SpaceError> {
            self.inner.delete(path, revision)
        }
    }

    #[test]
    fn a_push_cut_off_mid_run_resumes_without_duplicates_or_conflicts() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        let notes = || {
            vec![
                page("Publish/Garden/A.md", "a\n"),
                page("Publish/Garden/B.md", "b\n"),
                page("Publish/Garden/C.md", "c\n"),
            ]
        };
        let dropping = DroppingSpace {
            inner: &space,
            writes: std::cell::Cell::new(1),
        };
        let cut = push_space(&paths, &dropping, &request(), sources(notes()));
        let written = space.paths();
        assert_eq!(written.len(), 1, "one write got through: {cut:?}");

        let retry = push(&paths, &space, notes());
        assert_eq!(retry.conflicts, 0, "{retry:?}");
        assert_eq!(
            retry.created + retry.unchanged + retry.adopted,
            3,
            "{retry:?}"
        );
        assert_eq!(space.paths(), ["Garden/A.md", "Garden/B.md", "Garden/C.md"]);
        let settled = push(&paths, &space, notes());
        assert_eq!((settled.changes(), settled.conflicts), (0, 0));
    }

    #[test]
    fn a_mirror_run_stopped_between_its_phases_resumes_cleanly() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        space.put("Garden/A.md", "one\ntwo\nthree\n");
        mirror(&paths, &space);

        // The space changes, the next run pulls it and stops before pushing.
        space.put("Garden/A.md", "one\ntwo\nTHREE\n");
        write_local(&paths, "Publish/Garden/New.md", "new\n");
        let excluded = vec!["Garden/_archive".to_string()];
        let pulled = crate::silverbullet::pull_space(
            &paths,
            &space,
            &crate::silverbullet::SpacePullRequest {
                route: "garden",
                space_url: "https://sb.example/notes/",
                remote_root: Some("Garden"),
                local_root: "Publish/Garden",
                excluded: &excluded,
                authority: crate::silverbullet::SpacePullAuthority::Review,
                missing: crate::silverbullet::SpaceMissingPolicy::Archive("Archive/Garden".into()),
                apply_remote_moves: true,
                conflict_markers: false,
                link_transforms: false,
                max_files: 100,
                max_content_bytes: 1_000_000,
                dry_run: false,
            },
            &|_| Ok(()),
        )
        .expect("pull phase");
        assert_eq!(pulled.updated, 1);

        // Before the next run, the vault edits the page the pull brought in.
        write_local(&paths, "Publish/Garden/A.md", "ONE\ntwo\nTHREE\n");
        let (pulled, pushed) = mirror(&paths, &space);
        assert_eq!(pulled.changes() + pulled.conflicts, 0, "{pulled:?}");
        assert_eq!(
            (pushed.updated, pushed.created, pushed.conflicts),
            (1, 1, 0),
            "{pushed:?}"
        );
        assert_eq!(remote(&space, "Garden/A.md").unwrap(), "ONE\ntwo\nTHREE\n");
        assert_eq!(remote(&space, "Garden/New.md").unwrap(), "new\n");
        let (pulled, pushed) = mirror(&paths, &space);
        assert_eq!(pulled.changes() + pushed.changes(), 0);
    }

    #[test]
    fn a_mirror_whose_push_failed_after_a_merge_keeps_the_local_edits() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        space.put("Garden/A.md", "one\ntwo\nthree\n");
        mirror(&paths, &space);

        // The pull phase merges, and the run fails before anything is pushed.
        space.put("Garden/A.md", "one\ntwo\nTHREE\n");
        write_local(&paths, "Publish/Garden/A.md", "ONE\ntwo\nthree\n");
        assert_eq!(mirror_pull(&paths, &space, false).unwrap().merged, 1);

        // The space changes again before the next run.
        space.put("Garden/A.md", "one\ntwo\n3\n");
        let (pulled, pushed) = mirror(&paths, &space);
        assert_eq!(
            (pulled.merged, pulled.updated, pushed.updated),
            (1, 0, 1),
            "{pulled:?}"
        );
        for text in [
            read_local(&paths, "Publish/Garden/A.md").unwrap(),
            remote(&space, "Garden/A.md").unwrap(),
        ] {
            assert_eq!(text, "ONE\ntwo\n3\n");
        }
    }

    /// The starter pages `silverbullet setup` writes (SilverBullet 3.0.1,
    /// MIT; see `fixtures/starter/PROVENANCE.md`).
    const STARTER: [(&str, &[u8]); 3] = [
        ("index.md", include_bytes!("fixtures/starter/index.md")),
        (
            "Journal/2026-11-19.md",
            include_bytes!("fixtures/starter/Journal/2026-11-19.md"),
        ),
        (
            "Library/Config.md",
            include_bytes!("fixtures/starter/Library/Config.md"),
        ),
    ];

    #[test]
    fn upstream_starter_pages_mirror_byte_for_byte() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        for (path, bytes) in STARTER {
            space.put(&format!("Garden/{path}"), bytes);
        }
        let (pulled, pushed) = mirror(&paths, &space);
        // `Library/` is SilverBullet's configuration and code, even below
        // the route's folder.
        assert_eq!(pulled.created, 2, "{pulled:?}");
        assert!(read_local(&paths, "Publish/Garden/Library/Config.md").is_none());
        for (path, bytes) in &STARTER[..2] {
            assert_eq!(
                std::fs::read(paths.vault_root().join("Publish/Garden").join(path)).unwrap(),
                *bytes,
                "{path} comes in unchanged"
            );
        }
        // The projections round-trip, so the push phase has nothing to do.
        assert_eq!(pushed.changes() + pushed.conflicts, 0, "{pushed:?}");
        for (path, bytes) in STARTER {
            assert_eq!(space.get(&format!("Garden/{path}")).unwrap(), bytes);
        }
    }

    /// Pins every plan decision the push makes, dry and live, so the shared
    /// planner refactor can prove it changed nothing.
    #[test]
    fn push_plans_match_their_golden() {
        let (_dir, paths) = vault();
        let space = MemorySpace::default();
        let mut reports = Vec::new();
        let mut run = |request: SpacePushRequest<'_>, list: Vec<PushSource>| {
            let report = push_space(&paths, &space, &request, sources(list)).expect("push");
            reports.push(report);
        };
        space.put("Garden/Theirs.md", "someone else's\n");
        space.put("Garden/Same.md", "same\n");
        let first = || {
            vec![
                page("Publish/Garden/Same.md", "same\n"),
                page("Publish/Garden/Theirs.md", "mine\n"),
                page("Publish/Garden/Edit.md", "one\n"),
                page("Publish/Garden/Drift.md", "drift\n"),
                page("Publish/Garden/Gone.md", "gone\n"),
                page("Publish/Garden/Old.md", "old\n"),
                page("Publish/Garden/Touched.md", "touched\n"),
                page("Publish/Garden/Vanished.md", "vanished\n"),
                page("Publish/Garden/Callout.md", "> [!note] Hi\n"),
                PushSource {
                    local_path: "Publish/Garden/img/rose.png".into(),
                    content: vec![0, 1, 2],
                    disk_hash: local_hash(&[0, 1, 2]),
                    page: false,
                },
            ]
        };
        run(
            SpacePushRequest {
                dry_run: true,
                ..request()
            },
            first(),
        );
        run(request(), first());
        run(request(), first());

        space.put("Garden/Drift.md", "theirs\n");
        space.put("Garden/Edit.md", "theirs\n");
        space.remove("Garden/Gone.md");
        space.put("Garden/Touched.md", "theirs\n");
        space.remove("Garden/Vanished.md");
        let second = || {
            vec![
                page("Publish/Garden/Same.md", "same, changed\n"),
                page("Publish/Garden/Edit.md", "two\n"),
                page("Publish/Garden/Drift.md", "drift\n"),
                page("Publish/Garden/Gone.md", "gone, changed\n"),
                page("Publish/Garden/New.md", "new\n"),
            ]
        };
        run(
            SpacePushRequest {
                dry_run: true,
                ..request()
            },
            second(),
        );
        run(request(), second());
        run(
            SpacePushRequest {
                overwrite_conflicts: true,
                remote_archive: None,
                ..request()
            },
            second(),
        );
        crate::integrations::golden::assert_golden("silverbullet-push", &reports);
    }
}
