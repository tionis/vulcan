//! HedgeDoc 1 as an integration connector (roadmap 15.8, contract in
//! `docs/specs/hedgedoc-connector.md`).
//!
//! Notes bind to HedgeDoc notes one by one through a frontmatter property in
//! the HedgeSync Obsidian plugin's format, read by `hedgesync-core`. Only the
//! body below the frontmatter syncs; the frontmatter stays local. A route
//! visits the bound notes of its selection that point at its profile's
//! server and, per note, pulls, pushes, or both, deciding from the text both
//! sides last agreed on (the base), which lives in the route's state outside
//! the cache. Remote writes are conditional: a note that changed on the
//! server since it was read is not overwritten.

#[cfg(feature = "web")]
mod client;
mod state;

#[cfg(feature = "web")]
pub use client::{hedgedoc_error, HedgeDocClient};

use crate::AppError;
use hedgesync_core::merge::{merge_with, Granularity};
use hedgesync_core::note_ref::{
    normalize_server_url, resolve_binding, split_frontmatter, BindingError, NoteRef,
};
use serde::Serialize;
use state::{load_base, load_state, local_hash, save_state, store_base, Mapping, RouteState};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use vulcan_core::paths::{secure_read, secure_write};
use vulcan_core::VaultPaths;

pub use state::bound_note_count;

/// The frontmatter property HedgeSync binds notes with.
pub const DEFAULT_PROPERTY: &str = "hedgedoc";

/// Note names HedgeDoc 1 answers by creating its bundled documentation page
/// on any lookup, with or without free URLs; bindings to them are refused.
const BUNDLED_DOCS: &[&str] = &[
    "features",
    "release-notes",
    "slide-example",
    "yaml-metadata",
    "privacy",
];

/// A profile's `server_url`, normalized as bindings are (origin plus path,
/// no trailing slash).
///
/// # Errors
///
/// When it is not an `http` or `https` URL.
pub fn profile_server_url(server: &str) -> Result<String, String> {
    let scheme = server.trim().split_once("://").map(|(scheme, _)| scheme);
    if !scheme.is_some_and(|scheme| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    }) {
        return Err(format!("`{server}` is not an http(s) URL"));
    }
    normalize_server_url(server).map_err(|error| error.to_string())
}

/// A HedgeDoc note's identity: equal identities are the same note, so a
/// note that later took over a deleted alias is told apart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteIdentity {
    pub public_id: String,
    pub created: String,
}

/// What a route needs from a HedgeDoc server.
pub trait HedgeDocApi {
    /// The note's identity, without creating it. A missing note is
    /// `remote_not_found`, one this session may not read `remote_forbidden`.
    ///
    /// # Errors
    ///
    /// On remote failures.
    fn identity(&self, note_id: &str) -> Result<RemoteIdentity, AppError>;
    /// The note's whole text.
    ///
    /// # Errors
    ///
    /// On remote failures.
    fn download(&self, note_id: &str) -> Result<String, AppError>;
    /// Replaces the note's text with `text` only if it still holds
    /// `expected`; `Ok(false)` when it changed, with nothing written.
    ///
    /// # Errors
    ///
    /// On remote failures.
    fn replace_if_unchanged(
        &self,
        note_id: &str,
        expected: &str,
        text: &str,
    ) -> Result<bool, AppError>;
}

/// Who wins when the note and its HedgeDoc note both changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HedgeDocAuthority {
    Local,
    Remote,
    Review,
}

/// Which way a route moves text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HedgeDocDirection {
    Pull,
    Push,
    Mirror,
}

impl HedgeDocDirection {
    const fn pulls(self) -> bool {
        matches!(self, Self::Pull | Self::Mirror)
    }

    const fn pushes(self) -> bool {
        matches!(self, Self::Push | Self::Mirror)
    }
}

/// One route run over bound notes.
pub struct HedgeDocRouteRequest<'a> {
    pub route: &'a str,
    /// The profile's server; bindings to other servers are skipped.
    pub server_url: &'a str,
    /// The frontmatter property holding bindings.
    pub property: &'a str,
    pub direction: HedgeDocDirection,
    pub authority: HedgeDocAuthority,
    /// The vault notes the route considers; unbound ones are ignored.
    pub candidates: &'a [String],
    pub max_notes: usize,
    pub max_content_bytes: u64,
    /// The most notes a run may change, on either side.
    pub max_changes: Option<usize>,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum HedgeDocActionKind {
    /// Both sides hold what they last agreed on.
    Unchanged,
    /// Both sides hold the same text; it becomes the base.
    Adopt,
    /// The HedgeDoc text is written into the note's body.
    Pull,
    /// The note's body is written to HedgeDoc.
    Push,
    /// Both sides changed without overlapping; the merge is written to both.
    Merge,
    /// Both sides changed and the route will not decide; nothing is written.
    Conflict,
    /// The HedgeDoc note cannot be read: deleted, not visible, or too large.
    Unavailable,
    /// The binding is malformed, names another server, or is refused.
    Skipped,
    /// The note no longer binds this HedgeDoc note; its state is dropped.
    Forget,
}

/// What a route does, or did, for one bound note.
#[derive(Debug, Clone, Serialize)]
pub struct HedgeDocAction {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note_url: Option<String>,
    pub kind: HedgeDocActionKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HedgeDocRouteReport {
    pub route: String,
    pub server_url: String,
    pub dry_run: bool,
    /// Whether the plan was carried out.
    pub applied: bool,
    pub bound: usize,
    pub pulled: usize,
    pub pushed: usize,
    pub merged: usize,
    pub conflicts: usize,
    pub unavailable: usize,
    pub skipped: usize,
    pub actions: Vec<HedgeDocAction>,
}

impl HedgeDocRouteReport {
    /// Vault paths whose files the run wrote.
    #[must_use]
    pub fn changed_paths(&self) -> Vec<String> {
        if !self.applied {
            return Vec::new();
        }
        self.actions
            .iter()
            .filter(|action| {
                matches!(
                    action.kind,
                    HedgeDocActionKind::Pull | HedgeDocActionKind::Merge
                )
            })
            .map(|action| action.path.clone())
            .collect()
    }

    /// Notes written into the vault.
    #[must_use]
    pub const fn local_changes(&self) -> usize {
        self.pulled + self.merged
    }

    /// Notes written to HedgeDoc.
    #[must_use]
    pub const fn remote_changes(&self) -> usize {
        self.pushed + self.merged
    }

    fn count(&mut self) {
        let count = |kind| {
            self.actions
                .iter()
                .filter(|action| action.kind == kind)
                .count()
        };
        self.pulled = count(HedgeDocActionKind::Pull);
        self.pushed = count(HedgeDocActionKind::Push);
        self.merged = count(HedgeDocActionKind::Merge);
        self.conflicts = count(HedgeDocActionKind::Conflict);
        self.unavailable = count(HedgeDocActionKind::Unavailable);
        self.skipped = count(HedgeDocActionKind::Skipped);
    }
}

/// One bound note as a route found it.
struct BoundNote {
    path: String,
    note: NoteRef,
    /// The file's bytes before the body, kept as they are.
    head: String,
    body: String,
    file_hash: String,
}

/// What the route will write for one note.
enum Planned {
    /// Record the agreed text without writing.
    Agree {
        url: String,
        identity: RemoteIdentity,
        text: String,
    },
    /// Write `text` into the note's body and record `base` as agreed.
    Local {
        url: String,
        identity: RemoteIdentity,
        text: String,
        base: String,
    },
    /// Write `text` to HedgeDoc if it still holds `expected`, and into the
    /// note too when `local` is set.
    Remote {
        url: String,
        identity: RemoteIdentity,
        expected: String,
        text: String,
        local: bool,
    },
}

/// Reads a note's binding: `Ok(None)` when it has none.
///
/// # Errors
///
/// When the frontmatter is not valid YAML or the value names no note.
pub fn read_binding(
    markdown: &str,
    property: &str,
    default_server: &str,
) -> Result<Option<NoteRef>, String> {
    let (frontmatter, _) = split_frontmatter(markdown);
    let Some(frontmatter) = frontmatter else {
        return Ok(None);
    };
    let yaml = frontmatter_yaml(frontmatter);
    let value: serde_json::Value = if yaml.trim().is_empty() {
        serde_json::Value::Null
    } else {
        yaml_serde::from_str(yaml).map_err(|error| format!("invalid frontmatter: {error}"))?
    };
    match resolve_binding(value.get(property), default_server) {
        Ok(note) => Ok(Some(note)),
        Err(BindingError::Missing) => Ok(None),
        Err(BindingError::Invalid(message)) => Err(message),
    }
}

/// The YAML between a frontmatter block's delimiter lines.
fn frontmatter_yaml(block: &str) -> &str {
    let inner = block.split_once('\n').map_or("", |(_, rest)| rest);
    let inner = inner.trim_end_matches(['\r', '\n', ' ', '\t']);
    inner.strip_suffix("---").unwrap_or(inner)
}

fn is_blank(text: &str) -> bool {
    text.trim().is_empty()
}

fn action(
    path: &str,
    note_url: Option<&str>,
    kind: HedgeDocActionKind,
    message: Option<&str>,
) -> HedgeDocAction {
    HedgeDocAction {
        path: path.to_string(),
        note_url: note_url.map(str::to_string),
        kind,
        message: message.map(str::to_string),
    }
}

/// Finds the bound notes among `candidates`, recording skipped bindings.
fn bound_notes(
    paths: &VaultPaths,
    request: &HedgeDocRouteRequest<'_>,
    actions: &mut Vec<HedgeDocAction>,
) -> Result<Vec<BoundNote>, AppError> {
    let mut notes = Vec::new();
    let candidates = request.candidates.iter().collect::<BTreeSet<_>>();
    for path in candidates {
        let bytes = match secure_read(paths.vault_root(), Path::new(path)) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(AppError::operation(format!(
                    "failed to read `{path}`: {error}"
                )))
            }
        };
        let Ok(markdown) = String::from_utf8(bytes) else {
            continue;
        };
        let note = match read_binding(&markdown, request.property, request.server_url) {
            Ok(Some(note)) => note,
            Ok(None) => continue,
            Err(message) => {
                actions.push(action(
                    path,
                    None,
                    HedgeDocActionKind::Skipped,
                    Some(&message),
                ));
                continue;
            }
        };
        let url = note.url();
        if normalize_server_url(&note.server_url).ok().as_deref() != Some(request.server_url) {
            actions.push(action(
                path,
                Some(&url),
                HedgeDocActionKind::Skipped,
                Some("bound to another HedgeDoc server than the route's profile"),
            ));
            continue;
        }
        if BUNDLED_DOCS.contains(&note.note_id.to_ascii_lowercase().as_str()) {
            actions.push(action(
                path,
                Some(&url),
                HedgeDocActionKind::Skipped,
                Some("HedgeDoc creates its bundled page of this name whenever it is looked up; bind another note"),
            ));
            continue;
        }
        let (_, body) = split_frontmatter(&markdown);
        let head = markdown[..markdown.len() - body.len()].to_string();
        notes.push(BoundNote {
            path: path.clone(),
            file_hash: local_hash(markdown.as_bytes()),
            body: body.to_string(),
            head,
            note,
        });
    }
    Ok(notes)
}

/// Plans and, unless the request is a dry run or the plan has conflicts,
/// carries out one route run. `authorize_write` sees every vault path before
/// it is written.
///
/// # Errors
///
/// On remote failures other than a missing or invisible note, malformed
/// state, more bound notes than `max_notes`, a note that changed locally
/// while the run was planned, or a write `authorize_write` refuses.
#[allow(clippy::too_many_lines)]
pub fn run_route(
    paths: &VaultPaths,
    api: &dyn HedgeDocApi,
    request: &HedgeDocRouteRequest<'_>,
    authorize_write: &dyn Fn(&str) -> Result<(), AppError>,
) -> Result<HedgeDocRouteReport, AppError> {
    let mut state =
        load_state(paths, request.route)?.unwrap_or_else(|| RouteState::new(request.server_url));
    if state.server_url != request.server_url {
        return Err(AppError::operation_with_code(
            "route_state_invalid",
            format!(
                "HedgeDoc route `{}` has state for {}, not {}; nothing was changed. Remove the route's state to start over",
                request.route, state.server_url, request.server_url
            ),
        ));
    }
    let mut actions = Vec::new();
    let notes = bound_notes(paths, request, &mut actions)?;
    if notes.len() > request.max_notes {
        return Err(AppError::operation_with_code(
            "work_budget_exceeded",
            format!(
                "the route selects {} bound notes, more than its `max_documents = {}`; nothing was changed",
                notes.len(),
                request.max_notes
            ),
        ));
    }
    let mut bound_by = BTreeMap::<String, Vec<&str>>::new();
    for note in &notes {
        bound_by
            .entry(note.note.url())
            .or_default()
            .push(note.path.as_str());
    }
    let mut planned = Vec::new();
    for note in &notes {
        let url = note.note.url();
        if bound_by[&url].len() > 1 {
            actions.push(action(
                &note.path,
                Some(&url),
                HedgeDocActionKind::Conflict,
                Some(&format!(
                    "{} notes bind this HedgeDoc note: {}",
                    bound_by[&url].len(),
                    bound_by[&url].join(", ")
                )),
            ));
            continue;
        }
        let (kind, message, plan) = plan_note(paths, api, request, &state, note)?;
        actions.push(action(&note.path, Some(&url), kind, message.as_deref()));
        if let Some(plan) = plan {
            planned.push((note, plan));
        }
    }
    let bound_urls = notes
        .iter()
        .map(|note| note.note.url())
        .collect::<BTreeSet<_>>();
    let forgotten = state
        .notes
        .iter()
        .filter(|(url, _)| !bound_urls.contains(*url))
        .map(|(url, mapping)| (url.clone(), mapping.local_path.clone()))
        .collect::<Vec<_>>();
    for (url, path) in &forgotten {
        actions.push(action(
            path,
            Some(url),
            HedgeDocActionKind::Forget,
            Some("no note binds this HedgeDoc note any more; the route forgets it and changes neither side"),
        ));
    }
    let mut report = HedgeDocRouteReport {
        route: request.route.to_string(),
        server_url: request.server_url.to_string(),
        dry_run: request.dry_run,
        applied: false,
        bound: notes.len(),
        pulled: 0,
        pushed: 0,
        merged: 0,
        conflicts: 0,
        unavailable: 0,
        skipped: 0,
        actions,
    };
    report.count();
    if request.dry_run || report.conflicts > 0 {
        return Ok(report);
    }
    let changes = report.local_changes() + report.pushed;
    if let Some(max) = request.max_changes.filter(|max| changes > *max) {
        return Err(AppError::operation_with_code(
            "work_budget_exceeded",
            format!(
                "the run would change {changes} notes, more than the route's `max_changes = {max}`; nothing was changed. Run it with --dry-run to review"
            ),
        ));
    }
    for (note, plan) in &planned {
        if matches!(
            plan,
            Planned::Local { .. } | Planned::Remote { local: true, .. }
        ) {
            authorize_write(&note.path)?;
        }
    }

    // Remote writes first: one that finds the note changed becomes a
    // conflict and its local half is not written.
    let mut lost = BTreeSet::new();
    for (note, plan) in &planned {
        if let Planned::Remote { expected, text, .. } = plan {
            if !api.replace_if_unchanged(&note.note.note_id, expected, text)? {
                lost.insert(note.path.clone());
            }
        }
    }
    for entry in &mut report.actions {
        if lost.contains(&entry.path) {
            entry.kind = HedgeDocActionKind::Conflict;
            entry.message = Some(
                "the HedgeDoc note changed while the run was planned; nothing was written, rerun the route"
                    .to_string(),
            );
        }
    }

    let _write_lock =
        vulcan_core::write_lock::acquire_write_lock(paths).map_err(AppError::operation)?;
    for (note, plan) in &planned {
        let writes_local = matches!(
            plan,
            Planned::Local { .. } | Planned::Remote { local: true, .. }
        );
        if !writes_local || lost.contains(&note.path) {
            continue;
        }
        let now = secure_read(paths.vault_root(), Path::new(&note.path))
            .map(|bytes| local_hash(&bytes))
            .ok();
        if now.as_deref() != Some(note.file_hash.as_str()) {
            return Err(AppError::operation_with_code(
                "local_changed",
                format!(
                    "`{}` changed while the HedgeDoc route was planned; rerun the route",
                    note.path
                ),
            ));
        }
    }
    let mut written = false;
    for (note, plan) in planned {
        if lost.contains(&note.path) {
            continue;
        }
        let (url, identity, text, base, write) = match plan {
            Planned::Agree {
                url,
                identity,
                text,
            } => (url, identity, text.clone(), text, false),
            Planned::Local {
                url,
                identity,
                text,
                base,
            } => (url, identity, text, base, true),
            Planned::Remote {
                url,
                identity,
                text,
                local,
                ..
            } => (url, identity, text.clone(), text, local),
        };
        let file = format!("{}{}", note.head, text);
        if write {
            secure_write(paths.vault_root(), Path::new(&note.path), file.as_bytes()).map_err(
                |error| AppError::operation(format!("failed to write `{}`: {error}", note.path)),
            )?;
            written = true;
        }
        let base = store_base(paths, request.route, &base)?;
        state.notes.insert(
            url,
            Mapping {
                local_path: note.path.clone(),
                public_id: identity.public_id,
                created: identity.created,
                base,
            },
        );
    }
    for (url, _) in &forgotten {
        state.notes.remove(url);
    }
    save_state(paths, request.route, &state)?;
    if written {
        vulcan_core::scan::scan_vault_unlocked(paths, vulcan_core::ScanMode::Incremental)
            .map_err(AppError::operation)?;
    }
    report.applied = true;
    report.count();
    Ok(report)
}

type NotePlan = (HedgeDocActionKind, Option<String>, Option<Planned>);

/// Decides one bound note from its body, the HedgeDoc text, and the base.
#[allow(clippy::too_many_lines)]
fn plan_note(
    paths: &VaultPaths,
    api: &dyn HedgeDocApi,
    request: &HedgeDocRouteRequest<'_>,
    state: &RouteState,
    note: &BoundNote,
) -> Result<NotePlan, AppError> {
    use HedgeDocActionKind as Kind;
    let url = note.note.url();
    let unavailable = |error: AppError| -> Result<NotePlan, AppError> {
        match crate::remote_error::RemoteErrorKind::of(&error) {
            Some(
                crate::remote_error::RemoteErrorKind::NotFound
                | crate::remote_error::RemoteErrorKind::Forbidden
                | crate::remote_error::RemoteErrorKind::TooLarge,
            ) => Ok((Kind::Unavailable, Some(error.message().to_string()), None)),
            _ => Err(error),
        }
    };
    let identity = match api.identity(&note.note.note_id) {
        Ok(identity) => identity,
        Err(error) => return unavailable(error),
    };
    let mapping = state.notes.get(&url);
    if let Some(mapping) = mapping {
        if mapping.public_id != identity.public_id || mapping.created != identity.created {
            return Ok((
                Kind::Conflict,
                Some("the HedgeDoc note is not the one this route synced before (it was deleted and its name reused); rebind the note or remove the route's state for it".to_string()),
                None,
            ));
        }
    }
    let remote = match api.download(&note.note.note_id) {
        Ok(remote) => remote,
        Err(error) => return unavailable(error),
    };
    let limit = usize::try_from(request.max_content_bytes).unwrap_or(usize::MAX);
    if remote.len() > limit || note.body.len() > limit {
        return Ok((
            Kind::Unavailable,
            Some(format!(
                "larger than the route's `max_content_bytes = {}`",
                request.max_content_bytes
            )),
            None,
        ));
    }
    let local = note.body.as_str();
    let base = match mapping {
        Some(mapping) => load_base(paths, request.route, &mapping.base)?,
        None => None,
    };
    let agree = |text: &str| Planned::Agree {
        url: url.clone(),
        identity: identity.clone(),
        text: text.to_string(),
    };
    let pull = |text: &str| Planned::Local {
        url: url.clone(),
        identity: identity.clone(),
        text: text.to_string(),
        base: text.to_string(),
    };
    let push = |text: &str, also_local: bool| Planned::Remote {
        url: url.clone(),
        identity: identity.clone(),
        expected: remote.clone(),
        text: text.to_string(),
        local: also_local,
    };
    if local == remote {
        return Ok(if base.as_deref() == Some(local) {
            (Kind::Unchanged, None, Some(agree(local)))
        } else {
            (Kind::Adopt, None, Some(agree(local)))
        });
    }
    let direction = request.direction;
    let authority = request.authority;
    let Some(base) = base else {
        // First run for this note: no base to tell who changed what.
        let first = "the note and its HedgeDoc note differ and have never been synced; empty one side, or run a route with `local` or `remote` authority once";
        return Ok(match direction {
            HedgeDocDirection::Pull
                if authority == HedgeDocAuthority::Remote || is_blank(local) =>
            {
                (Kind::Pull, None, Some(pull(&remote)))
            }
            HedgeDocDirection::Push
                if authority == HedgeDocAuthority::Local || is_blank(&remote) =>
            {
                (Kind::Push, None, Some(push(local, false)))
            }
            HedgeDocDirection::Mirror if is_blank(local) => (Kind::Pull, None, Some(pull(&remote))),
            HedgeDocDirection::Mirror if is_blank(&remote) => {
                (Kind::Push, None, Some(push(local, false)))
            }
            _ => (Kind::Conflict, Some(first.to_string()), None),
        });
    };
    let local_changed = local != base;
    let remote_changed = remote != base;
    let pull_only = "changed in the vault; this pull route leaves it for a push";
    let push_only = "changed in HedgeDoc; this push route leaves it for a pull";
    Ok(match (local_changed, remote_changed) {
        (false, false) => (Kind::Unchanged, None, None),
        (false, true) if direction.pulls() => (Kind::Pull, None, Some(pull(&remote))),
        (true, false) if direction.pushes() => (Kind::Push, None, Some(push(local, false))),
        (false, true) => (Kind::Unchanged, Some(push_only.to_string()), None),
        (true, false) => (Kind::Unchanged, Some(pull_only.to_string()), None),
        (true, true) => match (direction, authority) {
            (HedgeDocDirection::Pull, HedgeDocAuthority::Remote) => {
                (Kind::Pull, None, Some(pull(&remote)))
            }
            (HedgeDocDirection::Push, HedgeDocAuthority::Local) => {
                (Kind::Push, None, Some(push(local, false)))
            }
            _ => {
                let merged =
                    merge_with(&base, local, &remote, Granularity::Line).map_err(|error| {
                        AppError::operation(format!("failed to merge `{}`: {error}", note.path))
                    })?;
                if !merged.conflicts.is_empty() {
                    let lines = merged
                        .conflicts
                        .iter()
                        .map(|range| base[..range.start].matches('\n').count() + 1)
                        .map(|line| line.to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    (
                        Kind::Conflict,
                        Some(format!(
                            "the note and its HedgeDoc note both changed the same lines (base line {lines})"
                        )),
                        None,
                    )
                } else if direction == HedgeDocDirection::Mirror {
                    (Kind::Merge, None, Some(push(&merged.text, true)))
                } else if direction == HedgeDocDirection::Pull {
                    // The note keeps its own edits merged with HedgeDoc's; the
                    // base becomes HedgeDoc's text, so the local edits remain
                    // for a push.
                    (
                        Kind::Pull,
                        None,
                        Some(Planned::Local {
                            url: url.clone(),
                            identity: identity.clone(),
                            text: merged.text,
                            base: remote.clone(),
                        }),
                    )
                } else {
                    (
                        Kind::Conflict,
                        Some("both changed; a push route with `review` authority does not overwrite HedgeDoc edits".to_string()),
                        None,
                    )
                }
            }
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const SERVER: &str = "https://md.example";

    /// HedgeDoc in memory: notes by ID with their identity and text.
    #[derive(Default)]
    struct MemoryHedgeDoc {
        notes: RefCell<BTreeMap<String, (RemoteIdentity, String)>>,
        /// Text another editor writes just before our conditional write.
        race: RefCell<Option<(String, String)>>,
    }

    impl MemoryHedgeDoc {
        fn add(&self, id: &str, text: &str) {
            self.notes.borrow_mut().insert(
                id.to_string(),
                (
                    RemoteIdentity {
                        public_id: id.to_string(),
                        created: "2026-01-01".to_string(),
                    },
                    text.to_string(),
                ),
            );
        }

        fn text(&self, id: &str) -> String {
            self.notes.borrow()[id].1.clone()
        }

        fn set(&self, id: &str, text: &str) {
            self.notes.borrow_mut().get_mut(id).unwrap().1 = text.to_string();
        }
    }

    impl HedgeDocApi for MemoryHedgeDoc {
        fn identity(&self, note_id: &str) -> Result<RemoteIdentity, AppError> {
            self.notes
                .borrow()
                .get(note_id)
                .map(|(identity, _)| identity.clone())
                .ok_or_else(|| crate::remote_error::RemoteErrorKind::NotFound.error("no such note"))
        }

        fn download(&self, note_id: &str) -> Result<String, AppError> {
            Ok(self.notes.borrow()[note_id].1.clone())
        }

        fn replace_if_unchanged(
            &self,
            note_id: &str,
            expected: &str,
            text: &str,
        ) -> Result<bool, AppError> {
            if let Some((id, racing)) = self.race.borrow_mut().take() {
                self.set(&id, &racing);
            }
            let mut notes = self.notes.borrow_mut();
            let note = notes.get_mut(note_id).unwrap();
            if note.1 != expected {
                return Ok(false);
            }
            note.1 = text.to_string();
            Ok(true)
        }
    }

    fn vault() -> (tempfile::TempDir, VaultPaths) {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(paths.vulcan_dir()).expect("vulcan dir");
        (dir, paths)
    }

    fn write(paths: &VaultPaths, path: &str, text: &str) {
        let full = paths.vault_root().join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }

    fn read(paths: &VaultPaths, path: &str) -> String {
        std::fs::read_to_string(paths.vault_root().join(path)).unwrap()
    }

    fn bound(id: &str, body: &str) -> String {
        format!("---\ntitle: Kept\nhedgedoc: {SERVER}/{id}\n---\n{body}")
    }

    fn run(
        paths: &VaultPaths,
        api: &MemoryHedgeDoc,
        direction: HedgeDocDirection,
        authority: HedgeDocAuthority,
        candidates: &[&str],
    ) -> HedgeDocRouteReport {
        try_run(paths, api, direction, authority, candidates, None).expect("run")
    }

    fn try_run(
        paths: &VaultPaths,
        api: &MemoryHedgeDoc,
        direction: HedgeDocDirection,
        authority: HedgeDocAuthority,
        candidates: &[&str],
        max_changes: Option<usize>,
    ) -> Result<HedgeDocRouteReport, AppError> {
        let candidates = candidates
            .iter()
            .map(|path| (*path).to_string())
            .collect::<Vec<_>>();
        run_route(
            paths,
            api,
            &HedgeDocRouteRequest {
                route: "pad",
                server_url: SERVER,
                property: DEFAULT_PROPERTY,
                direction,
                authority,
                candidates: &candidates,
                max_notes: 100,
                max_content_bytes: 1_000_000,
                max_changes,
                dry_run: false,
            },
            &|_| Ok(()),
        )
    }

    fn kinds(report: &HedgeDocRouteReport) -> Vec<HedgeDocActionKind> {
        report.actions.iter().map(|action| action.kind).collect()
    }

    #[test]
    fn bindings_take_every_hedgesync_form() {
        let id = |markdown: &str| {
            read_binding(markdown, "hedgedoc", SERVER)
                .unwrap()
                .map(|note| (note.server_url, note.note_id))
        };
        assert_eq!(
            id("---\nhedgedoc: https://other.example/pad/abc\n---\n"),
            Some(("https://other.example/pad".to_string(), "abc".to_string()))
        );
        assert_eq!(
            id("---\nhedgedoc: https://md.example/s/abc\n---\n"),
            Some((SERVER.to_string(), "abc".to_string()))
        );
        assert_eq!(
            id("---\nhedgedoc: abc\n---\n"),
            Some((SERVER.to_string(), "abc".to_string()))
        );
        assert_eq!(
            id("---\nhedgedoc:\n  noteId: abc\n  server: https://x.example\n---\n"),
            Some(("https://x.example".to_string(), "abc".to_string()))
        );
        assert_eq!(id("---\ntitle: x\n---\nbody"), None);
        assert_eq!(id("no frontmatter"), None);
        assert!(read_binding("---\nhedgedoc: [1]\n---\n", "hedgedoc", SERVER).is_err());
    }

    #[test]
    fn a_pull_fills_an_empty_note_keeping_its_frontmatter_and_repeats_are_unchanged() {
        let (_dir, paths) = vault();
        let api = MemoryHedgeDoc::default();
        api.add("plan", "# Plan\n\nfrom HedgeDoc\n");
        write(&paths, "Plan.md", &bound("plan", ""));
        let report = run(
            &paths,
            &api,
            HedgeDocDirection::Pull,
            HedgeDocAuthority::Review,
            &["Plan.md"],
        );
        assert_eq!(kinds(&report), [HedgeDocActionKind::Pull]);
        assert!(report.applied);
        assert_eq!(report.changed_paths(), ["Plan.md"]);
        assert_eq!(
            read(&paths, "Plan.md"),
            bound("plan", "# Plan\n\nfrom HedgeDoc\n")
        );
        assert_eq!(bound_note_count(&paths, "pad").unwrap(), 1);

        let again = run(
            &paths,
            &api,
            HedgeDocDirection::Pull,
            HedgeDocAuthority::Review,
            &["Plan.md"],
        );
        assert_eq!(kinds(&again), [HedgeDocActionKind::Unchanged]);
        assert!(again.changed_paths().is_empty());
    }

    #[test]
    fn a_first_sync_of_two_different_texts_is_a_conflict_unless_an_authority_decides() {
        let (_dir, paths) = vault();
        let api = MemoryHedgeDoc::default();
        api.add("plan", "remote\n");
        write(&paths, "Plan.md", &bound("plan", "local\n"));
        let report = run(
            &paths,
            &api,
            HedgeDocDirection::Mirror,
            HedgeDocAuthority::Review,
            &["Plan.md"],
        );
        assert_eq!(kinds(&report), [HedgeDocActionKind::Conflict]);
        assert!(!report.applied);
        assert_eq!(api.text("plan"), "remote\n");

        let pushed = run(
            &paths,
            &api,
            HedgeDocDirection::Push,
            HedgeDocAuthority::Local,
            &["Plan.md"],
        );
        assert_eq!(kinds(&pushed), [HedgeDocActionKind::Push]);
        assert_eq!(api.text("plan"), "local\n");
        assert_eq!(read(&paths, "Plan.md"), bound("plan", "local\n"));
    }

    #[test]
    fn a_mirror_moves_one_sided_edits_and_merges_edits_on_different_lines() {
        let (_dir, paths) = vault();
        let api = MemoryHedgeDoc::default();
        api.add("plan", "one\ntwo\nthree\n");
        write(&paths, "Plan.md", &bound("plan", "one\ntwo\nthree\n"));
        let adopt = run(
            &paths,
            &api,
            HedgeDocDirection::Mirror,
            HedgeDocAuthority::Review,
            &["Plan.md"],
        );
        assert_eq!(kinds(&adopt), [HedgeDocActionKind::Adopt]);

        write(&paths, "Plan.md", &bound("plan", "ONE\ntwo\nthree\n"));
        let push = run(
            &paths,
            &api,
            HedgeDocDirection::Mirror,
            HedgeDocAuthority::Review,
            &["Plan.md"],
        );
        assert_eq!(kinds(&push), [HedgeDocActionKind::Push]);
        assert_eq!(api.text("plan"), "ONE\ntwo\nthree\n");

        api.set("plan", "ONE\ntwo\nTHREE\n");
        write(&paths, "Plan.md", &bound("plan", "ONE\nTWO\nthree\n"));
        let merge = run(
            &paths,
            &api,
            HedgeDocDirection::Mirror,
            HedgeDocAuthority::Review,
            &["Plan.md"],
        );
        assert_eq!(kinds(&merge), [HedgeDocActionKind::Merge]);
        assert_eq!(api.text("plan"), "ONE\nTWO\nTHREE\n");
        assert_eq!(read(&paths, "Plan.md"), bound("plan", "ONE\nTWO\nTHREE\n"));

        api.set("plan", "ONE\nremote\nTHREE\n");
        write(&paths, "Plan.md", &bound("plan", "ONE\nlocal\nTHREE\n"));
        let conflict = run(
            &paths,
            &api,
            HedgeDocDirection::Mirror,
            HedgeDocAuthority::Review,
            &["Plan.md"],
        );
        assert_eq!(kinds(&conflict), [HedgeDocActionKind::Conflict]);
        assert!(conflict.actions[0]
            .message
            .as_deref()
            .unwrap()
            .contains("line 2"));
        assert_eq!(api.text("plan"), "ONE\nremote\nTHREE\n");
        assert_eq!(
            read(&paths, "Plan.md"),
            bound("plan", "ONE\nlocal\nTHREE\n")
        );
    }

    #[test]
    fn one_way_routes_leave_the_other_sides_edits_alone() {
        let (_dir, paths) = vault();
        let api = MemoryHedgeDoc::default();
        api.add("plan", "same\n");
        write(&paths, "Plan.md", &bound("plan", "same\n"));
        run(
            &paths,
            &api,
            HedgeDocDirection::Pull,
            HedgeDocAuthority::Review,
            &["Plan.md"],
        );

        write(&paths, "Plan.md", &bound("plan", "local edit\n"));
        let pull = run(
            &paths,
            &api,
            HedgeDocDirection::Pull,
            HedgeDocAuthority::Review,
            &["Plan.md"],
        );
        assert_eq!(kinds(&pull), [HedgeDocActionKind::Unchanged]);
        assert_eq!(api.text("plan"), "same\n");

        api.set("plan", "remote edit\n");
        let push = run(
            &paths,
            &api,
            HedgeDocDirection::Push,
            HedgeDocAuthority::Review,
            &["Plan.md"],
        );
        assert_eq!(kinds(&push), [HedgeDocActionKind::Conflict]);
        let forced = run(
            &paths,
            &api,
            HedgeDocDirection::Pull,
            HedgeDocAuthority::Remote,
            &["Plan.md"],
        );
        assert_eq!(kinds(&forced), [HedgeDocActionKind::Pull]);
        assert_eq!(read(&paths, "Plan.md"), bound("plan", "remote edit\n"));
    }

    #[test]
    fn replaced_missing_foreign_and_duplicate_bindings_are_reported() {
        let (_dir, paths) = vault();
        let api = MemoryHedgeDoc::default();
        api.add("plan", "text\n");
        api.add("other", "text\n");
        write(&paths, "Plan.md", &bound("plan", "text\n"));
        write(&paths, "Gone.md", &bound("gone", "text\n"));
        write(
            &paths,
            "Foreign.md",
            "---\nhedgedoc: https://elsewhere.example/x\n---\n",
        );
        write(&paths, "Docs.md", &bound("features", ""));
        write(&paths, "A.md", &bound("other", "text\n"));
        write(&paths, "B.md", &bound("other", "text\n"));
        let all = [
            "Plan.md",
            "Gone.md",
            "Foreign.md",
            "Docs.md",
            "A.md",
            "B.md",
        ];
        let report = run(
            &paths,
            &api,
            HedgeDocDirection::Mirror,
            HedgeDocAuthority::Review,
            &all,
        );
        let by_path = report
            .actions
            .iter()
            .map(|action| (action.path.as_str(), action.kind))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(by_path["Plan.md"], HedgeDocActionKind::Adopt);
        assert_eq!(by_path["Gone.md"], HedgeDocActionKind::Unavailable);
        assert_eq!(by_path["Foreign.md"], HedgeDocActionKind::Skipped);
        assert_eq!(by_path["Docs.md"], HedgeDocActionKind::Skipped);
        assert_eq!(by_path["A.md"], HedgeDocActionKind::Conflict);
        assert_eq!(by_path["B.md"], HedgeDocActionKind::Conflict);
        assert!(!report.applied);

        // Without the duplicate, the rest syncs; a reused name is a conflict.
        let fine = run(
            &paths,
            &api,
            HedgeDocDirection::Mirror,
            HedgeDocAuthority::Review,
            &["Plan.md", "Gone.md"],
        );
        assert!(fine.applied);
        assert_eq!(fine.unavailable, 1);
        api.notes.borrow_mut().get_mut("plan").unwrap().0.created = "2026-06-01".to_string();
        let replaced = run(
            &paths,
            &api,
            HedgeDocDirection::Mirror,
            HedgeDocAuthority::Review,
            &["Plan.md"],
        );
        assert_eq!(kinds(&replaced), [HedgeDocActionKind::Conflict]);
    }

    #[test]
    fn a_remote_edit_during_the_run_is_not_overwritten() {
        let (_dir, paths) = vault();
        let api = MemoryHedgeDoc::default();
        api.add("plan", "base\n");
        write(&paths, "Plan.md", &bound("plan", "base\n"));
        run(
            &paths,
            &api,
            HedgeDocDirection::Mirror,
            HedgeDocAuthority::Review,
            &["Plan.md"],
        );
        write(&paths, "Plan.md", &bound("plan", "local\n"));
        *api.race.borrow_mut() = Some(("plan".to_string(), "racing\n".to_string()));
        let report = run(
            &paths,
            &api,
            HedgeDocDirection::Mirror,
            HedgeDocAuthority::Review,
            &["Plan.md"],
        );
        assert_eq!(kinds(&report), [HedgeDocActionKind::Conflict]);
        assert_eq!(api.text("plan"), "racing\n");
        // The base is unchanged, so the next run sees both edits.
        let next = run(
            &paths,
            &api,
            HedgeDocDirection::Mirror,
            HedgeDocAuthority::Review,
            &["Plan.md"],
        );
        assert_eq!(kinds(&next), [HedgeDocActionKind::Conflict]);
    }

    #[test]
    fn unbinding_forgets_and_budgets_stop_before_writing() {
        let (_dir, paths) = vault();
        let api = MemoryHedgeDoc::default();
        api.add("a", "a\n");
        api.add("b", "b\n");
        write(&paths, "A.md", &bound("a", ""));
        write(&paths, "B.md", &bound("b", ""));
        let error = try_run(
            &paths,
            &api,
            HedgeDocDirection::Pull,
            HedgeDocAuthority::Review,
            &["A.md", "B.md"],
            Some(1),
        )
        .unwrap_err();
        assert_eq!(error.code(), Some("work_budget_exceeded"));
        assert_eq!(read(&paths, "A.md"), bound("a", ""));
        run(
            &paths,
            &api,
            HedgeDocDirection::Pull,
            HedgeDocAuthority::Review,
            &["A.md", "B.md"],
        );
        assert_eq!(bound_note_count(&paths, "pad").unwrap(), 2);

        write(&paths, "B.md", "---\ntitle: unbound\n---\nb\n");
        let report = run(
            &paths,
            &api,
            HedgeDocDirection::Pull,
            HedgeDocAuthority::Review,
            &["A.md", "B.md"],
        );
        assert!(kinds(&report).contains(&HedgeDocActionKind::Forget));
        assert_eq!(bound_note_count(&paths, "pad").unwrap(), 1);
        assert_eq!(api.text("b"), "b\n");
    }
}
