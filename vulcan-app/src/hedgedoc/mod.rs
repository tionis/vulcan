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

mod attachments;
pub mod bindings;
pub use attachments::{HedgeDocTransfer, HedgeDocTransferKind};
#[cfg(feature = "web")]
mod client;
mod links;
#[cfg(feature = "web")]
pub mod live;
mod metadata;
pub mod migrate;
#[cfg(feature = "web")]
pub mod notes;
mod state;

#[cfg(feature = "web")]
pub use client::{hedgedoc_error, HedgeDocClient};

use crate::integrations::contract::{PlanAction, PlanVerb};
use crate::integrations::sessions;
use crate::AppError;
use hedgesync_core::markdown::HeaderStyle;
use hedgesync_core::merge::{merge_with, Granularity};
use hedgesync_core::note_ref::{
    normalize_server_url, resolve_binding, split_frontmatter, BindingError, NoteRef,
};
use hedgesync_core::translate::{Rendering, Span};
use links::LinkContext;
use serde::Serialize;
use state::{load_base, load_state, local_hash, save_state, store_base, Mapping, RouteState};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use vulcan_core::paths::{secure_read, secure_write};
use vulcan_core::VaultPaths;

pub use state::bound_note_count;
pub(crate) use state::route_bindings;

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

/// A note in the signed-in account's HedgeDoc history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryNote {
    /// The note's ID as it was visited (alias or long ID).
    pub id: String,
    pub title: String,
    pub tags: Vec<String>,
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
    /// The notes in the account's history; `remote_unauthorized` without a
    /// signed-in session.
    ///
    /// # Errors
    ///
    /// On remote failures.
    fn history(&self) -> Result<Vec<HistoryNote>, AppError>;
    /// Creates a HedgeDoc note holding `text`, with `permission` set when
    /// given (which needs a signed-in session); returns its note ID.
    ///
    /// # Errors
    ///
    /// On remote failures.
    fn create_note(&self, text: &str, permission: Option<&str>) -> Result<String, AppError>;
    /// How the server makes heading ids (`linkifyHeaderStyle` in its
    /// `/config`), for heading links under `links = "translate"`.
    ///
    /// # Errors
    ///
    /// On remote failures.
    fn header_style(&self) -> Result<HeaderStyle, AppError> {
        Ok(HeaderStyle::default())
    }
    /// A file uploaded to the server, by its name under `/uploads/`;
    /// refused when it is larger than `max_bytes`.
    ///
    /// # Errors
    ///
    /// On remote failures, or when the API cannot download uploads.
    fn download_upload(&self, name: &str, max_bytes: usize) -> Result<Vec<u8>, AppError> {
        let _ = max_bytes;
        Err(AppError::operation_with_code(
            "remote_unsupported",
            format!("could not download the upload `{name}`"),
        ))
    }
    /// Uploads an image as HedgeDoc's editor does; returns its URL.
    ///
    /// # Errors
    ///
    /// On remote failures, or when the API cannot upload.
    fn upload(&self, data: &[u8], filename: &str, content_type: &str) -> Result<String, AppError> {
        let _ = (data, content_type);
        Err(AppError::operation_with_code(
            "remote_unsupported",
            format!("could not upload `{filename}`"),
        ))
    }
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
    /// Creates bound notes for history notes no note binds yet.
    pub import: Option<HedgeDocImport<'a>>,
    /// Translates links (`links = "translate"`); bodies sync verbatim
    /// without.
    pub links: Option<HedgeDocLinks<'a>>,
    /// Creates HedgeDoc notes for candidates no binding names yet
    /// (`create_unbound`); pushing routes only.
    pub create: Option<HedgeDocCreate<'a>>,
    /// Keeps HedgeDoc's metadata block out of the vault and writes a
    /// generated one (`remote_metadata = "managed"`).
    pub managed_metadata: bool,
    pub dry_run: bool,
}

/// How a route creates HedgeDoc notes for unbound notes.
#[derive(Debug, Clone, Copy)]
pub struct HedgeDocCreate<'a> {
    /// The new notes' HedgeDoc permission; the server's default when unset.
    pub permission: Option<&'a str>,
}

/// What translating links needs from the vault.
#[derive(Clone, Copy)]
pub struct HedgeDocLinks<'a> {
    /// How links resolve and which link style new links take.
    pub config: &'a vulcan_core::config::VaultConfig,
    /// The notes the route may read; links to others render as labels.
    pub filter: Option<&'a vulcan_core::PermissionFilter>,
    /// Whether images travel: downloaded from HedgeDoc, and with `Both`
    /// uploaded to it.
    pub attachments: vulcan_core::config::HedgeDocAttachmentsConfig,
}

/// Where and which history notes a route brings in.
#[derive(Debug, Clone, Copy)]
pub struct HedgeDocImport<'a> {
    /// The vault folder new notes are created in.
    pub local_root: &'a str,
    /// Only history notes with one of these tags; every note when empty.
    pub tags: &'a [String],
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
    /// A history note no note binds yet becomes a new bound note.
    Import,
    /// A note no binding names gets a new HedgeDoc note and is bound to it.
    Create,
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
    /// Links HedgeDoc cannot follow, shown there as their labels.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl PlanAction for HedgeDocAction {
    fn verb(&self) -> PlanVerb {
        match self.kind {
            HedgeDocActionKind::Unchanged => PlanVerb::Unchanged,
            HedgeDocActionKind::Adopt => PlanVerb::Adopt,
            HedgeDocActionKind::Pull | HedgeDocActionKind::Push => PlanVerb::Update,
            HedgeDocActionKind::Merge => PlanVerb::Merge,
            HedgeDocActionKind::Conflict => PlanVerb::Conflict,
            HedgeDocActionKind::Unavailable | HedgeDocActionKind::Skipped => PlanVerb::Skip,
            HedgeDocActionKind::Forget => PlanVerb::Retain,
            HedgeDocActionKind::Import | HedgeDocActionKind::Create => PlanVerb::Create,
        }
    }

    fn local_path(&self) -> Option<&str> {
        Some(&self.path)
    }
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
    pub imported: usize,
    pub created: usize,
    pub conflicts: usize,
    pub unavailable: usize,
    pub skipped: usize,
    /// Whether imports and creations were carried out, even though the
    /// bound notes then stopped at a conflict.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub counterparts_written: bool,
    pub actions: Vec<HedgeDocAction>,
    /// Attachments downloaded or uploaded (or, in a dry run, to be).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub transfers: Vec<HedgeDocTransfer>,
}

impl HedgeDocRouteReport {
    /// Vault paths whose files the run wrote.
    #[must_use]
    pub fn changed_paths(&self) -> Vec<String> {
        self.actions
            .iter()
            .filter(|action| match action.kind {
                HedgeDocActionKind::Pull | HedgeDocActionKind::Merge => self.applied,
                HedgeDocActionKind::Import | HedgeDocActionKind::Create => {
                    self.applied || self.counterparts_written
                }
                _ => false,
            })
            .map(|action| action.path.clone())
            .collect()
    }

    /// Notes written into the vault, a new binding included.
    #[must_use]
    pub const fn local_changes(&self) -> usize {
        self.pulled + self.merged + self.imported + self.created
    }

    /// Notes written to HedgeDoc, new ones included.
    #[must_use]
    pub const fn remote_changes(&self) -> usize {
        self.pushed + self.merged + self.created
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
        self.imported = count(HedgeDocActionKind::Import);
        self.created = count(HedgeDocActionKind::Create);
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

/// What both sides agree on after a run: the vault body and HedgeDoc's
/// text (the same unless links are translated), and where they differ.
struct Agreed {
    base: String,
    remote: String,
    spans: Vec<Span>,
    /// HedgeDoc's block under managed metadata, which neither text holds.
    metadata: Option<metadata::ManagedMetadata>,
}

/// What the route will write for one note.
enum Planned {
    /// Record the agreed texts without writing.
    Agree {
        url: String,
        identity: RemoteIdentity,
        agreed: Agreed,
    },
    /// Write `text` into the note's body, under `head` when set.
    Local {
        url: String,
        identity: RemoteIdentity,
        text: String,
        head: Option<String>,
        agreed: Agreed,
    },
    /// Write `write` to HedgeDoc if it still holds `expected`, and `local`
    /// into the note's body when set.
    Remote {
        url: String,
        identity: RemoteIdentity,
        expected: String,
        write: String,
        local: Option<String>,
        head: Option<String>,
        agreed: Agreed,
    },
}

impl Planned {
    const fn writes_local(&self) -> bool {
        matches!(
            self,
            Self::Local { .. } | Self::Remote { local: Some(_), .. }
        )
    }
}

/// The state's record of an agreed pair, storing its texts.
fn record_mapping(
    paths: &VaultPaths,
    route: &str,
    local_path: String,
    identity: RemoteIdentity,
    agreed: Agreed,
) -> Result<Mapping, AppError> {
    let base = store_base(paths, route, &agreed.base)?;
    let remote_base = if agreed.remote == agreed.base {
        None
    } else {
        Some(store_base(paths, route, &agreed.remote)?)
    };
    Ok(Mapping {
        local_path,
        public_id: identity.public_id,
        created: identity.created,
        base,
        remote_base,
        spans: agreed.spans,
        metadata: agreed.metadata,
    })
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
    read_route_binding(markdown, property, None, default_server)
}

/// Reads the HedgeDoc note a note binds for `route`: its HedgeSync
/// `property`, or a `vulcan.bindings` entry on `route` whose `remote_id` is
/// a note URL or ID. `Ok(None)` when it has neither.
///
/// # Errors
///
/// When the frontmatter is not valid YAML, a value names no note, or the
/// two forms (or two entries) name different notes.
pub fn read_route_binding(
    markdown: &str,
    property: &str,
    route: Option<&str>,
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
    frontmatter_route_binding(&value, property, route, default_server)
}

/// [`read_route_binding`] over frontmatter already parsed (as JSON).
///
/// # Errors
///
/// As [`read_route_binding`].
pub fn frontmatter_route_binding(
    frontmatter: &serde_json::Value,
    property: &str,
    route: Option<&str>,
    default_server: &str,
) -> Result<Option<NoteRef>, String> {
    let mut found: Option<NoteRef> =
        match resolve_binding(frontmatter.get(property), default_server) {
            Ok(note) => Some(note),
            Err(BindingError::Missing) => None,
            Err(BindingError::Invalid(message)) => return Err(message),
        };
    let Some(route) = route else {
        return Ok(found);
    };
    let generic = vulcan_core::bindings::parse_note_bindings("", frontmatter);
    for binding in generic
        .bindings
        .iter()
        .filter(|binding| binding.route == route)
    {
        let value = serde_json::Value::String(binding.remote_id.clone());
        let note = match resolve_binding(Some(&value), default_server) {
            Ok(note) => note,
            Err(BindingError::Missing) => continue,
            Err(BindingError::Invalid(message)) => {
                return Err(format!("binding on route `{route}`: {message}"))
            }
        };
        match &found {
            Some(existing) if existing.url() != note.url() => {
                return Err(format!(
                    "binds two HedgeDoc notes, {} and {}",
                    existing.url(),
                    note.url()
                ))
            }
            Some(_) => {}
            None => found = Some(note),
        }
    }
    Ok(found)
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
        warnings: Vec::new(),
    }
}

/// A note in the route's selection that no binding names.
struct UnboundNote {
    path: String,
    head: String,
    body: String,
}

/// Finds the bound notes among `candidates`, recording skipped bindings,
/// and the unbound ones when the route creates HedgeDoc notes for them.
fn bound_notes(
    paths: &VaultPaths,
    request: &HedgeDocRouteRequest<'_>,
    actions: &mut Vec<HedgeDocAction>,
) -> Result<(Vec<BoundNote>, Vec<UnboundNote>), AppError> {
    let creates = request.create.is_some() && request.direction.pushes();
    let mut notes = Vec::new();
    let mut unbound = Vec::new();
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
        let note = match read_route_binding(
            &markdown,
            request.property,
            Some(request.route),
            request.server_url,
        ) {
            Ok(Some(note)) => note,
            Ok(None) => {
                if creates {
                    let (_, body) = split_frontmatter(&markdown);
                    unbound.push(UnboundNote {
                        path: path.clone(),
                        head: markdown[..markdown.len() - body.len()].to_string(),
                        body: body.to_string(),
                    });
                }
                continue;
            }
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
        if sessions::is_held(paths, path) {
            actions.push(action(
                path,
                Some(&url),
                HedgeDocActionKind::Skipped,
                Some("a live session holds this note; it syncs there until `vulcan hedgedoc stop`"),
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
    Ok((notes, unbound))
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
    // What imports and creations report, kept apart: they are carried out
    // first, and the bound notes are then planned again.
    let mut counterpart_actions = Vec::new();
    let (notes, unbound) = bound_notes(paths, request, &mut actions)?;
    let bound_now = notes
        .iter()
        .map(|note| note.note.url())
        .collect::<BTreeSet<_>>();
    let creations = plan_creations(
        request,
        &state,
        &bound_now,
        unbound,
        &mut counterpart_actions,
    );
    let mut links = match request.links {
        Some(links) => Some(LinkContext::new(
            paths,
            links.config,
            links.filter,
            request.property,
            request.route,
            request.server_url,
            api.header_style()?,
        )?),
        None => None,
    };
    if let (Some(context), Some(settings)) = (links.as_mut(), request.links) {
        if let Some(attachments) = attachment_context(paths, request, settings, &state) {
            context.set_attachments(attachments);
        }
    }
    if notes.len() + creations.len() > request.max_notes {
        let unbound = if creations.is_empty() {
            String::new()
        } else {
            format!(" and {} unbound notes to create", creations.len())
        };
        return Err(AppError::operation_with_code(
            "work_budget_exceeded",
            format!(
                "the route selects {} bound notes{unbound}, more than its `max_documents = {}`; nothing was changed",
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
    // Every HedgeDoc note the vault already binds, by identity, so an import
    // never duplicates one bound under another name.
    let mut known = state
        .notes
        .values()
        .map(|mapping| (mapping.public_id.clone(), mapping.created.clone()))
        .collect::<BTreeSet<_>>();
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
        let mut warnings = Vec::new();
        let (kind, message, plan) = plan_note(
            paths,
            api,
            request,
            &state,
            note,
            &mut known,
            links.as_ref(),
            &mut warnings,
        )?;
        let mut entry = action(&note.path, Some(&url), kind, message.as_deref());
        if matches!(kind, HedgeDocActionKind::Push | HedgeDocActionKind::Merge) {
            entry.warnings = warnings;
        }
        actions.push(entry);
        if let Some(plan) = plan {
            planned.push((note, plan));
        }
    }
    let bound_urls = notes
        .iter()
        .map(|note| note.note.url())
        .collect::<BTreeSet<_>>();
    let rebound = creations
        .iter()
        .filter_map(|create| create.existing.as_ref())
        .collect::<BTreeSet<_>>();
    let forgotten = state
        .notes
        .iter()
        .filter(|(url, _)| !bound_urls.contains(*url) && !rebound.contains(url))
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
    let imports = match request.import {
        Some(import) => plan_imports(
            paths,
            api,
            request,
            import,
            &notes,
            &known,
            links.as_mut(),
            &mut counterpart_actions,
        )?,
        None => Vec::new(),
    };
    actions.extend(counterpart_actions.iter().cloned());
    let mut report = HedgeDocRouteReport {
        route: request.route.to_string(),
        server_url: request.server_url.to_string(),
        dry_run: request.dry_run,
        applied: false,
        bound: notes.len(),
        pulled: 0,
        pushed: 0,
        merged: 0,
        imported: 0,
        created: 0,
        conflicts: 0,
        unavailable: 0,
        skipped: 0,
        counterparts_written: false,
        actions,
        transfers: links
            .as_ref()
            .and_then(LinkContext::attachments)
            .map_or_default(attachments::Attachments::transfers),
    };
    report.count();
    if request.dry_run {
        return Ok(report);
    }
    if report.conflicts > 0 {
        // Uploads made while planning stay known, so the next run does not
        // upload them again.
        if let Some(attachments) = links.as_ref().and_then(LinkContext::attachments) {
            if report
                .transfers
                .iter()
                .any(|t| t.kind == HedgeDocTransferKind::Upload)
            {
                state.attachments = attachments.records();
                save_state(paths, request.route, &state)?;
            }
        }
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
        if plan.writes_local() {
            authorize_write(&note.path)?;
        }
    }
    for import in &imports {
        authorize_write(&import.path)?;
    }
    for create in &creations {
        authorize_write(&create.path)?;
    }
    if let Some(attachments) = links.as_ref().and_then(LinkContext::attachments) {
        for path in attachments.pending_paths() {
            authorize_write(&path)?;
        }
    }
    if !imports.is_empty() || !creations.is_empty() {
        let created = write_counterparts(
            paths,
            api,
            request,
            &mut state,
            imports,
            creations,
            links.as_mut(),
        )?;
        for entry in &mut counterpart_actions {
            if entry.kind == HedgeDocActionKind::Create && entry.note_url.is_none() {
                entry.note_url = created.get(&entry.path).cloned();
            }
        }
        let transfers = std::mem::take(&mut report.transfers);
        return follow_counterparts(
            paths,
            api,
            request,
            authorize_write,
            counterpart_actions,
            transfers,
        );
    }

    // Remote writes first: one that finds the note changed becomes a
    // conflict and its local half is not written.
    let mut lost = BTreeSet::new();
    for (note, plan) in &planned {
        if let Planned::Remote {
            expected, write, ..
        } = plan
        {
            if !api.replace_if_unchanged(&note.note.note_id, expected, write)? {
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
        if !plan.writes_local() || lost.contains(&note.path) {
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
    let mut written = keep_attachments(paths, links.as_ref(), &mut state)?;
    for (note, plan) in planned {
        if lost.contains(&note.path) {
            continue;
        }
        let (url, identity, text, head, agreed) = match plan {
            Planned::Agree {
                url,
                identity,
                agreed,
            } => (url, identity, None, None, agreed),
            Planned::Local {
                url,
                identity,
                text,
                head,
                agreed,
            } => (url, identity, Some(text), head, agreed),
            Planned::Remote {
                url,
                identity,
                local,
                head,
                agreed,
                ..
            } => (url, identity, local, head, agreed),
        };
        if let Some(text) = text {
            let file = format!("{}{}", head.as_deref().unwrap_or(&note.head), text);
            secure_write(paths.vault_root(), Path::new(&note.path), file.as_bytes()).map_err(
                |error| AppError::operation(format!("failed to write `{}`: {error}", note.path)),
            )?;
            written = true;
        }
        let mapping = record_mapping(paths, request.route, note.path.clone(), identity, agreed)?;
        state.notes.insert(url, mapping);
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

/// A history note the route will create a bound note for.
struct PlannedImport {
    path: String,
    url: String,
    identity: RemoteIdentity,
    /// The new file's frontmatter, holding the binding.
    head: String,
    /// The body (in `agreed.base`) and HedgeDoc's text.
    agreed: Agreed,
}

/// A frontmatter key as YAML: bare when it is a plain word, quoted otherwise.
fn yaml_key(key: &str) -> String {
    if !key.is_empty()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        key.to_string()
    } else {
        serde_json::Value::String(key.to_string()).to_string()
    }
}

/// The path an imported note gets: its title, or its title with the
/// published ID appended when that is taken on disk or by another import.
fn free_import_path(
    paths: &VaultPaths,
    root: &str,
    stem: &str,
    public_id: &str,
    taken: &BTreeSet<String>,
) -> Option<String> {
    let free = |name: &str| {
        let path = if root.is_empty() {
            format!("{name}.md")
        } else {
            format!("{root}/{name}.md")
        };
        (!taken.contains(&path.to_lowercase()) && !paths.vault_root().join(&path).exists())
            .then_some(path)
    };
    free(stem).or_else(|| {
        free(&crate::pull::outline::safe_title(
            &format!("{stem} ({public_id})"),
            public_id,
        ))
    })
}

/// Picks the history notes to bring in: tagged as asked, not bound by any
/// note (by name or identity), still readable, and within the size limit,
/// each with a free path under the import folder named after its title.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn plan_imports(
    paths: &VaultPaths,
    api: &dyn HedgeDocApi,
    request: &HedgeDocRouteRequest<'_>,
    import: HedgeDocImport<'_>,
    notes: &[BoundNote],
    known: &BTreeSet<(String, String)>,
    mut links: Option<&mut LinkContext>,
    actions: &mut Vec<HedgeDocAction>,
) -> Result<Vec<PlannedImport>, AppError> {
    let bound_ids = notes
        .iter()
        .map(|note| note.note.note_id.as_str())
        .collect::<BTreeSet<_>>();
    let mut seen = known.clone();
    let mut taken = BTreeSet::new();
    let mut entries = api.history()?;
    entries.sort_by(|left, right| left.id.cmp(&right.id));
    entries.dedup_by(|left, right| left.id == right.id);
    let limit = usize::try_from(request.max_content_bytes).unwrap_or(usize::MAX);
    let root = import.local_root.trim_matches('/');
    let mut imports = Vec::new();
    for entry in entries {
        if bound_ids.contains(entry.id.as_str())
            || BUNDLED_DOCS.contains(&entry.id.to_ascii_lowercase().as_str())
            || (!import.tags.is_empty()
                && !entry.tags.iter().any(|tag| {
                    import
                        .tags
                        .iter()
                        .any(|wanted| wanted.eq_ignore_ascii_case(tag))
                }))
        {
            continue;
        }
        // History keeps notes that were deleted or made private since.
        let identity = match api.identity(&entry.id) {
            Ok(identity) => identity,
            Err(error)
                if matches!(
                    crate::remote_error::RemoteErrorKind::of(&error),
                    Some(
                        crate::remote_error::RemoteErrorKind::NotFound
                            | crate::remote_error::RemoteErrorKind::Forbidden
                    )
                ) =>
            {
                continue
            }
            Err(error) => return Err(error),
        };
        if !seen.insert((identity.public_id.clone(), identity.created.clone())) {
            continue;
        }
        let url = NoteRef {
            server_url: request.server_url.to_string(),
            note_id: entry.id.clone(),
        }
        .url();
        let text = api.download(&entry.id)?;
        let title = if entry.title.trim().is_empty() {
            entry.id.as_str()
        } else {
            entry.title.as_str()
        };
        let stem = crate::pull::outline::safe_title(title, &identity.public_id);
        let path = free_import_path(paths, root, &stem, &identity.public_id, &taken);
        let Some(path) = path else {
            actions.push(action(
                &stem,
                Some(&url),
                HedgeDocActionKind::Skipped,
                Some("no free note name for this history note in the import folder"),
            ));
            continue;
        };
        if text.len() > limit {
            actions.push(action(
                &path,
                Some(&url),
                HedgeDocActionKind::Unavailable,
                Some(&format!(
                    "larger than the route's `max_content_bytes = {}`",
                    request.max_content_bytes
                )),
            ));
            continue;
        }
        taken.insert(path.to_lowercase());
        actions.push(action(&path, Some(&url), HedgeDocActionKind::Import, None));
        let mut head = format!(
            "---\n{}: {}\n---\n",
            yaml_key(request.property),
            serde_json::Value::String(url.clone())
        );
        // Under managed metadata HedgeDoc's block stays out of the body:
        // its tags become the note's, the rest goes to the route's state.
        let (text, managed) = match request
            .managed_metadata
            .then(|| metadata::split(&text))
            .flatten()
        {
            Some((block, body)) => {
                let tags = block.tags.unwrap_or_default();
                if !tags.is_empty() {
                    head = metadata::with_tags(&head, &path, &tags)?;
                }
                let managed = metadata::ManagedMetadata {
                    tags,
                    title: block.title,
                    keys: block.keys,
                };
                (body.to_string(), Some(managed))
            }
            None => (
                text.clone(),
                request
                    .managed_metadata
                    .then(metadata::ManagedMetadata::default),
            ),
        };
        if let Some(links) = links.as_deref_mut() {
            links.bind(
                &path,
                NoteRef {
                    server_url: request.server_url.to_string(),
                    note_id: entry.id.clone(),
                },
            );
        }
        imports.push(PlannedImport {
            path,
            url,
            identity,
            head,
            agreed: Agreed {
                base: text.clone(),
                remote: text,
                spans: Vec::new(),
                metadata: managed,
            },
        });
    }
    // With every import bound, links between imported notes come back as
    // vault links too.
    if let Some(links) = links {
        for import in &mut imports {
            let text = std::mem::take(&mut import.agreed.remote);
            links.fetch_uploads(api, &text);
            let body = links.unrender(&import.path, &text, &text);
            let managed = import.agreed.metadata.take();
            import.agreed = agreed_pair(links, &import.path, &import.head, body, text);
            import.agreed.metadata = managed;
        }
    }
    Ok(imports)
}

/// An unbound note the route will create a HedgeDoc note for.
struct PlannedCreate {
    path: String,
    /// The file's bytes before the body.
    head: String,
    body: String,
    /// The HedgeDoc note the state already records for this note, left by
    /// a run interrupted before it wrote the binding: it is bound, not
    /// created again.
    existing: Option<String>,
}

/// Picks the unbound notes to create HedgeDoc notes for: those within the
/// size limit, and those the state already records a HedgeDoc note for
/// that no other note binds now (`bound`).
fn plan_creations(
    request: &HedgeDocRouteRequest<'_>,
    state: &RouteState,
    bound: &BTreeSet<String>,
    unbound: Vec<UnboundNote>,
    actions: &mut Vec<HedgeDocAction>,
) -> Vec<PlannedCreate> {
    let limit = usize::try_from(request.max_content_bytes).unwrap_or(usize::MAX);
    let mut creations = Vec::new();
    for note in unbound {
        let existing = state
            .notes
            .iter()
            .find(|(url, mapping)| mapping.local_path == note.path && !bound.contains(*url))
            .map(|(url, _)| url.clone());
        if let Some(url) = &existing {
            actions.push(action(
                &note.path,
                Some(url),
                HedgeDocActionKind::Create,
                Some("the route's state records this note's HedgeDoc note; its binding is written back"),
            ));
        } else if note.body.len() > limit {
            actions.push(action(
                &note.path,
                None,
                HedgeDocActionKind::Unavailable,
                Some(&format!(
                    "larger than the route's `max_content_bytes = {}`; no HedgeDoc note is created",
                    request.max_content_bytes
                )),
            ));
            continue;
        } else {
            actions.push(action(&note.path, None, HedgeDocActionKind::Create, None));
        }
        creations.push(PlannedCreate {
            path: note.path,
            head: note.head,
            body: note.body,
            existing,
        });
    }
    creations
}

/// Writes a run's imported notes and the attachments it downloaded, and
/// records them in the state.
///
/// # Errors
///
/// When an import's path was taken meanwhile, and when a file or the state
/// cannot be written.
fn write_imports(
    paths: &VaultPaths,
    request: &HedgeDocRouteRequest<'_>,
    state: &mut RouteState,
    imports: Vec<PlannedImport>,
    links: Option<&LinkContext>,
) -> Result<(), AppError> {
    let _write_lock =
        vulcan_core::write_lock::acquire_write_lock(paths).map_err(AppError::operation)?;
    for import in &imports {
        if paths.vault_root().join(&import.path).exists() {
            return Err(AppError::operation_with_code(
                "local_changed",
                format!(
                    "`{}` appeared while the HedgeDoc route was planned; rerun the route",
                    import.path
                ),
            ));
        }
    }
    for import in imports {
        let file = format!("{}{}", import.head, import.agreed.base);
        secure_write(paths.vault_root(), Path::new(&import.path), file.as_bytes()).map_err(
            |error| AppError::operation(format!("failed to write `{}`: {error}", import.path)),
        )?;
        let mapping = record_mapping(
            paths,
            request.route,
            import.path,
            import.identity,
            import.agreed,
        )?;
        state.notes.insert(import.url, mapping);
    }
    keep_attachments(paths, links, state)?;
    save_state(paths, request.route, state)?;
    Ok(())
}

/// Writes a run's imports, then creates its HedgeDoc notes, recording each
/// pair in the state as soon as both sides exist: a created note is saved
/// before its binding is written, so a run interrupted in between binds it
/// on retry instead of creating it again. Returns the new notes' URLs by
/// vault path.
///
/// # Errors
///
/// When an import's path was taken meanwhile, on remote failures, and when
/// a file or the state cannot be written.
fn write_counterparts(
    paths: &VaultPaths,
    api: &dyn HedgeDocApi,
    request: &HedgeDocRouteRequest<'_>,
    state: &mut RouteState,
    imports: Vec<PlannedImport>,
    creations: Vec<PlannedCreate>,
    mut links: Option<&mut LinkContext>,
) -> Result<BTreeMap<String, String>, AppError> {
    let mut created = BTreeMap::new();
    write_imports(paths, request, state, imports, links.as_deref())?;
    let permission = request.create.and_then(|create| create.permission);
    for create in creations {
        let url = if let Some(url) = create.existing {
            url
        } else {
            // Links to notes without a counterpart yet render as labels;
            // the bound notes' pass renders them once every note has one.
            let (remote, spans) = match links.as_deref() {
                Some(links) => {
                    links.upload_embeds(api, &create.path, &create.head, &create.body, false);
                    if let Some(attachments) = links.attachments() {
                        state.attachments = attachments.records();
                    }
                    let (rendering, _) = links.render(&create.path, &create.head, &create.body);
                    (rendering.remote().to_string(), rendering.spans().to_vec())
                }
                None => (create.body.clone(), Vec::new()),
            };
            // Under managed metadata the new note starts with its block.
            let managed = request.managed_metadata.then(|| metadata::ManagedMetadata {
                tags: metadata::vault_tags(&create.head),
                title: metadata::title_for(&create.path, &create.body),
                keys: serde_json::Map::new(),
            });
            let block = managed.as_ref().map_or_else(String::new, |managed| {
                metadata::render(managed.title.as_deref(), &managed.tags, &managed.keys)
            });
            let note_id = api.create_note(&format!("{block}{remote}"), permission)?;
            let url = NoteRef {
                server_url: request.server_url.to_string(),
                note_id: note_id.clone(),
            }
            .url();
            let orphaned = |error: AppError| {
                AppError::operation(format!(
                    "HedgeDoc created {url} for `{}`, but recording it failed: {}; bind it by hand with `{}: {url}`",
                    create.path,
                    error.message(),
                    request.property
                ))
            };
            let identity = api.identity(&note_id).map_err(orphaned)?;
            let mapping = record_mapping(
                paths,
                request.route,
                create.path.clone(),
                identity,
                Agreed {
                    base: create.body.clone(),
                    remote,
                    spans,
                    metadata: managed,
                },
            )
            .map_err(orphaned)?;
            state.notes.insert(url.clone(), mapping);
            save_state(paths, request.route, state).map_err(orphaned)?;
            url
        };
        write_binding(paths, request, &create.path, &url).map_err(|error| {
            AppError::operation(format!(
                "`{}` could not be bound to {url}: {}; the route's next run binds it",
                create.path,
                error.message()
            ))
        })?;
        if let Some(links) = links.as_deref_mut() {
            if let Ok(note) = hedgesync_core::note_ref::parse_note_url(&url) {
                links.bind(&create.path, note);
            }
        }
        created.insert(create.path, url);
    }
    vulcan_core::scan_vault(paths, vulcan_core::ScanMode::Incremental)
        .map_err(AppError::operation)?;
    Ok(created)
}

/// Writes the binding to `url` into the note at `path` as `vulcan hedgedoc
/// create` does, keeping the rest of the file as it is now.
fn write_binding(
    paths: &VaultPaths,
    request: &HedgeDocRouteRequest<'_>,
    path: &str,
    url: &str,
) -> Result<(), AppError> {
    let _write_lock =
        vulcan_core::write_lock::acquire_write_lock(paths).map_err(AppError::operation)?;
    let bytes = secure_read(paths.vault_root(), Path::new(path))
        .map_err(|error| AppError::operation(format!("failed to read `{path}`: {error}")))?;
    let markdown = String::from_utf8(bytes)
        .map_err(|_| AppError::operation(format!("`{path}` is no longer UTF-8 text")))?;
    match read_route_binding(
        &markdown,
        request.property,
        Some(request.route),
        request.server_url,
    ) {
        Ok(None) => {}
        Ok(Some(note)) if note.url() == url => return Ok(()),
        Ok(Some(note)) => {
            return Err(AppError::operation_with_code(
                "local_changed",
                format!("`{path}` was bound to {} while the route ran", note.url()),
            ))
        }
        Err(message) => {
            return Err(AppError::operation(format!(
                "`{path}` has a malformed binding: {message}"
            )))
        }
    }
    let updated = vulcan_core::refactor::patch_frontmatter_source(
        &markdown,
        path,
        &[(
            request.property.to_string(),
            Some(crate::templates::YamlValue::String(url.to_string())),
        )],
    )
    .map_err(AppError::operation)?;
    secure_write(paths.vault_root(), Path::new(path), updated.as_bytes())
        .map_err(|error| AppError::operation(format!("failed to write `{path}`: {error}")))
}

/// Syncs the bound notes once imports and creations gave every note its
/// counterpart, so links to the new notes render at once, and reports the
/// imports and creations with them.
fn follow_counterparts(
    paths: &VaultPaths,
    api: &dyn HedgeDocApi,
    request: &HedgeDocRouteRequest<'_>,
    authorize_write: &dyn Fn(&str) -> Result<(), AppError>,
    counterpart_actions: Vec<HedgeDocAction>,
    transfers: Vec<HedgeDocTransfer>,
) -> Result<HedgeDocRouteReport, AppError> {
    let new = counterpart_actions
        .iter()
        .filter(|action| {
            matches!(
                action.kind,
                HedgeDocActionKind::Import | HedgeDocActionKind::Create
            )
        })
        .map(|action| action.path.clone())
        .collect::<BTreeSet<_>>();
    let mut candidates = request.candidates.to_vec();
    candidates.extend(new.iter().cloned());
    let follow = HedgeDocRouteRequest {
        candidates: &candidates,
        import: None,
        create: None,
        ..*request
    };
    let mut report = run_route(paths, api, &follow, authorize_write)?;
    report.actions.retain(|action| {
        !(action.kind == HedgeDocActionKind::Unchanged && new.contains(&action.path))
    });
    report.actions.extend(counterpart_actions);
    let mut all = transfers;
    all.append(&mut report.transfers);
    report.transfers = all;
    report.counterparts_written = true;
    report.count();
    Ok(report)
}

/// What a translating route knows about attachments, unless they are off.
fn attachment_context(
    paths: &VaultPaths,
    request: &HedgeDocRouteRequest<'_>,
    settings: HedgeDocLinks<'_>,
    state: &RouteState,
) -> Option<attachments::Attachments> {
    use vulcan_core::config::HedgeDocAttachmentsConfig as Config;
    let mode = match settings.attachments {
        Config::Off => return None,
        Config::Pull => attachments::Mode::Pull,
        Config::Both => attachments::Mode::Both,
    };
    Some(attachments::Attachments::new(
        mode,
        request.server_url,
        &settings.config.attachment_folder,
        paths,
        state.attachments.clone(),
    ))
}

/// Writes the attachments a run downloaded and keeps its table of uploads
/// in `state`; call under the vault write lock. Returns whether a file was
/// written.
fn keep_attachments(
    paths: &VaultPaths,
    links: Option<&LinkContext>,
    state: &mut RouteState,
) -> Result<bool, AppError> {
    let Some(attachments) = links.and_then(LinkContext::attachments) else {
        return Ok(false);
    };
    let written = attachments::write_files(paths, attachments.take_writes())?;
    state.attachments = attachments.records();
    Ok(written)
}

/// The agreed pair of a vault body and HedgeDoc's text under translation:
/// the spans rendering `base` gives when that is HedgeDoc's text, else the
/// regions where the two differ.
fn agreed_pair(
    links: &LinkContext,
    path: &str,
    head: &str,
    base: String,
    remote: String,
) -> Agreed {
    let (rendering, _) = links.render(path, head, &base);
    let spans = if rendering.remote() == remote {
        rendering.spans().to_vec()
    } else {
        links::diff_rendering(&base, &remote).spans().to_vec()
    };
    Agreed {
        base,
        remote,
        spans,
        metadata: None,
    }
}

/// HedgeDoc's text in vault terms: the agreed vault base where HedgeDoc
/// still holds the agreed remote text, changes translated through the
/// spans between them, and everything unrendered without a base.
fn remote_in_vault_terms(
    links: &LinkContext,
    note: &BoundNote,
    mapping: Option<&Mapping>,
    base: Option<&str>,
    remote_base: Option<&str>,
    remote: &str,
) -> String {
    if let (Some(base), Some(remote_base)) = (base, remote_base) {
        if remote_base == remote {
            return base.to_string();
        }
    }
    let rendering = match (base, remote_base) {
        (Some(base), Some(remote_base)) => Rendering::from_parts(
            base.to_string(),
            remote_base.to_string(),
            mapping.map_or_else(Vec::new, |mapping| mapping.spans.clone()),
        )
        .unwrap_or_default(),
        _ => Rendering::default(),
    };
    rendering.to_host(remote, |text| links.unrender(&note.path, remote, text))
}

/// Decides one bound note from its body, the HedgeDoc text, and the base.
/// Under translation the decision compares vault forms: HedgeDoc's text is
/// turned into vault terms first, and what goes to HedgeDoc is rendered.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
fn plan_note(
    paths: &VaultPaths,
    api: &dyn HedgeDocApi,
    request: &HedgeDocRouteRequest<'_>,
    state: &RouteState,
    note: &BoundNote,
    known: &mut BTreeSet<(String, String)>,
    links: Option<&LinkContext>,
    warnings: &mut Vec<String>,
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
    known.insert((identity.public_id.clone(), identity.created.clone()));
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
    let full_remote = match api.download(&note.note.note_id) {
        Ok(remote) => remote,
        Err(error) => return unavailable(error),
    };
    let limit = usize::try_from(request.max_content_bytes).unwrap_or(usize::MAX);
    if full_remote.len() > limit || note.body.len() > limit {
        return Ok((
            Kind::Unavailable,
            Some(format!(
                "larger than the route's `max_content_bytes = {}`",
                request.max_content_bytes
            )),
            None,
        ));
    }
    // Under managed metadata the bodies are compared without HedgeDoc's
    // block, on either side and in the bases (a route switching to managed
    // still has it in both).
    let managed = request.managed_metadata;
    let strip = |text: String| {
        if managed {
            metadata::strip(&text).to_string()
        } else {
            text
        }
    };
    let (remote_block, remote) = match managed.then(|| metadata::split(&full_remote)).flatten() {
        Some((block, body)) => (Some(block), body.to_string()),
        None => (None, full_remote.clone()),
    };
    let (vault_block, local) = match managed.then(|| metadata::split(&note.body)).flatten() {
        Some((block, body)) => (Some(block), body),
        None => (None, note.body.as_str()),
    };
    let base = match mapping {
        Some(mapping) => load_base(paths, request.route, &mapping.base)?.map(strip),
        None => None,
    };
    if let Some(links) = links {
        // Attachments travel before the texts are compared: HedgeDoc's new
        // uploads come down, the vault's embedded images go up.
        if request.direction.pulls() {
            links.fetch_uploads(api, &remote);
        }
        if request.direction.pushes() {
            links.upload_embeds(api, &note.path, &note.head, local, request.dry_run);
        }
    }
    let remote_vault = match links {
        Some(links) => {
            let remote_base = match mapping.and_then(|mapping| mapping.remote_base.as_ref()) {
                Some(hash) => load_base(paths, request.route, hash)?.map(strip),
                None => base.clone(),
            };
            remote_in_vault_terms(
                links,
                note,
                mapping,
                base.as_deref(),
                remote_base.as_deref(),
                &remote,
            )
        }
        None => remote.clone(),
    };
    let render = |text: &str| match links {
        Some(links) => {
            let (rendering, found) = links.render(&note.path, &note.head, text);
            (rendering.remote().to_string(), found)
        }
        None => (text.to_string(), Vec::new()),
    };
    let agreed = |base: &str, remote_text: &str| match links {
        Some(links) => agreed_pair(
            links,
            &note.path,
            &note.head,
            base.to_string(),
            remote_text.to_string(),
        ),
        None => Agreed {
            base: base.to_string(),
            remote: remote_text.to_string(),
            spans: Vec::new(),
            metadata: None,
        },
    };
    let agree = |text: &str| Planned::Agree {
        url: url.clone(),
        identity: identity.clone(),
        agreed: agreed(text, &remote),
    };
    let pull = |text: &str| Planned::Local {
        url: url.clone(),
        identity: identity.clone(),
        text: text.to_string(),
        head: None,
        agreed: agreed(text, &remote),
    };
    let mut rendered_warnings = Vec::new();
    let mut push = |text: &str, also_local: bool| {
        let (write, found) = render(text);
        rendered_warnings = found;
        Planned::Remote {
            url: url.clone(),
            identity: identity.clone(),
            expected: full_remote.clone(),
            agreed: agreed(text, &write),
            write,
            local: also_local.then(|| text.to_string()),
            head: None,
        }
    };
    let direction = request.direction;
    let authority = request.authority;
    let decided: NotePlan = if local == remote_vault {
        // The same text in vault terms. Under translation HedgeDoc may still
        // hold another rendering of it (a link target gained its HedgeDoc
        // note, or the route just started translating): a pushing route
        // writes the current one.
        if links.is_some() && direction.pushes() && render(local).0 != remote {
            (
                Kind::Push,
                Some("renders the note's links for HedgeDoc".to_string()),
                Some(push(local, false)),
            )
        } else if base.as_deref() == Some(local) {
            (Kind::Unchanged, None, Some(agree(local)))
        } else {
            (Kind::Adopt, None, Some(agree(local)))
        }
    } else if let Some(base) = base {
        let local_changed = local != base;
        let remote_changed = remote_vault != base;
        let pull_only = "changed in the vault; this pull route leaves it for a push";
        let push_only = "changed in HedgeDoc; this push route leaves it for a pull";
        match (local_changed, remote_changed) {
            (false, false) => (Kind::Unchanged, None, None),
            (false, true) if direction.pulls() => (Kind::Pull, None, Some(pull(&remote_vault))),
            (true, false) if direction.pushes() => (Kind::Push, None, Some(push(local, false))),
            (false, true) => (Kind::Unchanged, Some(push_only.to_string()), None),
            (true, false) => (Kind::Unchanged, Some(pull_only.to_string()), None),
            (true, true) => match (direction, authority) {
                (HedgeDocDirection::Pull, HedgeDocAuthority::Remote) => {
                    (Kind::Pull, None, Some(pull(&remote_vault)))
                }
                (HedgeDocDirection::Push, HedgeDocAuthority::Local) => {
                    (Kind::Push, None, Some(push(local, false)))
                }
                _ => {
                    let merged = merge_with(&base, local, &remote_vault, Granularity::Line)
                        .map_err(|error| {
                            AppError::operation(format!("failed to merge `{}`: {error}", note.path))
                        })?;
                    if !merged.conflicts.is_empty() {
                        let conflict_lines = merged
                            .conflicts
                            .iter()
                            .map(|range| base[..range.start].matches('\n').count() + 1)
                            .map(|line| line.to_string())
                            .collect::<Vec<_>>()
                            .join(", ");
                        (
                            Kind::Conflict,
                            Some(format!(
                                "the note and its HedgeDoc note both changed the same lines (base line {conflict_lines})"
                            )),
                            None,
                        )
                    } else if direction == HedgeDocDirection::Mirror {
                        (Kind::Merge, None, Some(push(&merged.text, true)))
                    } else if direction == HedgeDocDirection::Pull {
                        // The note keeps its own edits merged with HedgeDoc's;
                        // the base becomes HedgeDoc's text, so the local edits
                        // remain for a push.
                        (
                            Kind::Pull,
                            None,
                            Some(Planned::Local {
                                url: url.clone(),
                                identity: identity.clone(),
                                text: merged.text,
                                head: None,
                                agreed: agreed(&remote_vault, &remote),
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
        }
    } else {
        // First run for this note: no base to tell who changed what.
        let first = "the note and its HedgeDoc note differ and have never been synced; empty one side, or run a route with `local` or `remote` authority once";
        match direction {
            HedgeDocDirection::Pull
                if authority == HedgeDocAuthority::Remote || is_blank(local) =>
            {
                (Kind::Pull, None, Some(pull(&remote_vault)))
            }
            HedgeDocDirection::Push
                if authority == HedgeDocAuthority::Local || is_blank(&remote) =>
            {
                (Kind::Push, None, Some(push(local, false)))
            }
            HedgeDocDirection::Mirror if is_blank(local) => {
                (Kind::Pull, None, Some(pull(&remote_vault)))
            }
            HedgeDocDirection::Mirror if is_blank(&remote) => {
                (Kind::Push, None, Some(push(local, false)))
            }
            _ => (Kind::Conflict, Some(first.to_string()), None),
        }
    };
    *warnings = rendered_warnings;
    if managed {
        return manage_metadata(
            request,
            note,
            mapping.and_then(|mapping| mapping.metadata.as_ref()),
            decided,
            &full_remote,
            remote_block,
            &remote,
            vault_block,
            local,
        );
    }
    Ok(decided)
}

/// Adds HedgeDoc's metadata block to a note's plan under managed metadata:
/// tags merged three-way between the note's `tags` property and HedgeDoc's
/// block, the block regenerated for routes that push, a block left in the
/// vault body moved into the state, and a changed HedgeDoc title reported.
/// Notes the route leaves alone (conflicts, edits waiting for the other
/// direction) stay as they are.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn manage_metadata(
    request: &HedgeDocRouteRequest<'_>,
    note: &BoundNote,
    state: Option<&metadata::ManagedMetadata>,
    decided: NotePlan,
    full_remote: &str,
    remote_block: Option<metadata::Block>,
    remote_body: &str,
    vault_block: Option<metadata::Block>,
    local_body: &str,
) -> Result<NotePlan, AppError> {
    use HedgeDocActionKind as Kind;
    let (kind, message, Some(plan)) = decided else {
        return Ok(decided);
    };
    let (url, identity, local_text, body_write, mut agreed) = match plan {
        Planned::Agree {
            url,
            identity,
            agreed,
        } => (url, identity, None, None, agreed),
        Planned::Local {
            url,
            identity,
            text,
            agreed,
            ..
        } => (url, identity, Some(text), None, agreed),
        Planned::Remote {
            url,
            identity,
            write,
            local,
            agreed,
            ..
        } => (url, identity, local, Some(write), agreed),
    };
    let pulls = request.direction.pulls();
    let pushes = request.direction.pushes();
    let moved = vault_block.is_some();
    // HedgeDoc's block, completed by a block a route switching to managed
    // still finds at the top of the vault body.
    let held_title = remote_block.as_ref().and_then(|block| block.title.clone());
    let current = remote_block.clone().unwrap_or_default();
    let mut remote = remote_block.unwrap_or_default();
    if let Some(block) = vault_block {
        for (key, value) in block.keys {
            remote.keys.entry(key).or_insert(value);
        }
        if remote.tags.is_none() {
            remote.tags = block.tags;
        }
    }
    let remote_tags = remote.tags.clone().unwrap_or_default();
    let vault_tags = metadata::vault_tags(&note.head);
    let merged = metadata::merge_tags(
        state.map(|state| state.tags.as_slice()),
        &vault_tags,
        &remote_tags,
    );

    let new_vault_tags = if pulls { &merged } else { &vault_tags };
    let head = if *new_vault_tags == vault_tags {
        None
    } else {
        Some(metadata::with_tags(&note.head, &note.path, new_vault_tags)?)
    };
    let local_write = local_text
        .clone()
        .or_else(|| (head.is_some() || moved).then(|| local_body.to_string()));
    let final_body = local_write.as_deref().unwrap_or(local_body);

    let title = metadata::title_for(&note.path, final_body);
    let new_remote_tags = if pushes { &merged } else { &remote_tags };
    // A block that already says the same is left as HedgeDoc has it.
    let same_block = current.title == title
        && current.tags.as_deref().unwrap_or_default() == new_remote_tags.as_slice()
        && current.keys == remote.keys;
    let remote_write = (pushes && (body_write.is_some() || !same_block)).then(|| {
        let block = metadata::render(title.as_deref(), new_remote_tags, &remote.keys);
        format!("{block}{}", body_write.as_deref().unwrap_or(remote_body))
    });
    let remote_write = remote_write.filter(|written| written != full_remote);

    let mut notes = message.into_iter().collect::<Vec<_>>();
    if let (Some(state), Some(now)) = (state, held_title.as_ref()) {
        if state.title.as_ref() != Some(now) && title.as_ref() != Some(now) {
            notes.push(format!(
                "HedgeDoc's title changed to \"{now}\"; the note keeps its name{}",
                if pushes {
                    " and HedgeDoc gets it back"
                } else {
                    ""
                }
            ));
        }
    }
    if moved {
        notes.push(
            "moves HedgeDoc's metadata block out of the body into the route's state".to_string(),
        );
    }
    let kind = match (local_write.is_some(), remote_write.is_some()) {
        (true, true) => Kind::Merge,
        (true, false) if kind != Kind::Pull => {
            if !moved {
                notes.push("takes HedgeDoc's tags into the note's `tags`".to_string());
            }
            Kind::Pull
        }
        (false, true) if kind != Kind::Push => {
            notes.push("writes HedgeDoc's metadata block".to_string());
            Kind::Push
        }
        _ => kind,
    };
    agreed.metadata = Some(metadata::ManagedMetadata {
        // What the side the route does not write holds stays the base, so
        // its tag edits are not mistaken for removals on the next run.
        tags: match (pulls, pushes) {
            (true, false) => remote_tags,
            (false, true) => vault_tags,
            _ => merged,
        },
        title: if remote_write.is_some() {
            title
        } else {
            held_title
        },
        keys: remote.keys,
    });
    let plan = match (local_write, remote_write) {
        (local, Some(write)) => Planned::Remote {
            url,
            identity,
            expected: full_remote.to_string(),
            write,
            local,
            head,
            agreed,
        },
        (Some(text), None) => Planned::Local {
            url,
            identity,
            text,
            head,
            agreed,
        },
        (None, None) => Planned::Agree {
            url,
            identity,
            agreed,
        },
    };
    let message = (!notes.is_empty()).then(|| notes.join("; "));
    Ok((kind, message, Some(plan)))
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
        history: Vec<HistoryNote>,
        /// Notes `create_note` made, with the permission asked for.
        created: RefCell<Vec<(String, Option<String>)>>,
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

        fn history(&self) -> Result<Vec<HistoryNote>, AppError> {
            Ok(self.history.clone())
        }

        fn create_note(&self, text: &str, permission: Option<&str>) -> Result<String, AppError> {
            let id = format!("new{}", self.notes.borrow().len());
            self.add(&id, text);
            self.created
                .borrow_mut()
                .push((id.clone(), permission.map(str::to_string)));
            Ok(id)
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

    fn visited(id: &str, title: &str, tags: &[&str]) -> HistoryNote {
        HistoryNote {
            id: id.to_string(),
            title: title.to_string(),
            tags: tags.iter().map(|tag| (*tag).to_string()).collect(),
        }
    }

    fn import(
        paths: &VaultPaths,
        api: &MemoryHedgeDoc,
        candidates: &[&str],
        tags: &[String],
        dry_run: bool,
    ) -> HedgeDocRouteReport {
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
                direction: HedgeDocDirection::Mirror,
                authority: HedgeDocAuthority::Review,
                candidates: &candidates,
                max_notes: 100,
                max_content_bytes: 20,
                max_changes: None,
                import: Some(HedgeDocImport {
                    local_root: "Shared",
                    tags,
                }),
                links: None,
                create: None,
                managed_metadata: false,
                dry_run,
            },
            &|_| Ok(()),
        )
        .expect("import run")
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
                import: None,
                links: None,
                create: None,
                managed_metadata: false,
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
    fn routes_defer_a_note_the_web_app_co_edits() {
        let (_dir, paths) = vault();
        let api = MemoryHedgeDoc::default();
        api.add("plan", "remote\n");
        write(&paths, "Plan.md", &bound("plan", ""));
        let claim = sessions::claim_app(&paths, "Plan.md", "daemon").unwrap();
        for direction in [HedgeDocDirection::Pull, HedgeDocDirection::Mirror] {
            let report = run(
                &paths,
                &api,
                direction,
                HedgeDocAuthority::Review,
                &["Plan.md"],
            );
            assert_eq!(kinds(&report), [HedgeDocActionKind::Skipped]);
        }
        assert_eq!(read(&paths, "Plan.md"), bound("plan", ""));
        drop(claim);
    }

    #[test]
    fn routes_skip_a_note_a_live_session_holds() {
        let (_dir, paths) = vault();
        let api = MemoryHedgeDoc::default();
        api.add("plan", "remote\n");
        write(&paths, "Plan.md", &bound("plan", ""));
        let claim = sessions::claim(
            &paths,
            &sessions::SessionRecord {
                path: "Plan.md".into(),
                connector: "hedgedoc".into(),
                remote_url: format!("{SERVER}/plan"),
                holder: "cli".into(),
                pid: std::process::id(),
                started_unix_ms: 0,
            },
        )
        .unwrap();
        let report = run(
            &paths,
            &api,
            HedgeDocDirection::Mirror,
            HedgeDocAuthority::Review,
            &["Plan.md"],
        );
        assert_eq!(kinds(&report), [HedgeDocActionKind::Skipped]);
        assert!(report.actions[0]
            .message
            .as_deref()
            .unwrap()
            .contains("live session"));
        assert_eq!(read(&paths, "Plan.md"), bound("plan", ""));
        drop(claim);
        let report = run(
            &paths,
            &api,
            HedgeDocDirection::Mirror,
            HedgeDocAuthority::Review,
            &["Plan.md"],
        );
        assert_eq!(kinds(&report), [HedgeDocActionKind::Pull]);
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

    #[test]
    fn history_notes_nobody_binds_become_bound_notes() {
        let (_dir, paths) = vault();
        let mut api = MemoryHedgeDoc::default();
        api.add("bound", "bound\n");
        api.add("plan", "# Plan\n");
        api.add("Plan2", "# Other plan\n");
        api.add("untagged", "untagged\n");
        api.add("features", "bundled\n");
        api.add("big", "this text is longer than twenty bytes\n");
        // `same` is `bound` visited under another name.
        api.add("same", "bound\n");
        api.notes.borrow_mut().get_mut("same").unwrap().0.public_id = "bound".into();
        api.history = vec![
            visited("bound", "Bound", &["share"]),
            visited("plan", "Plan: Q1/Q2", &["share"]),
            visited("Plan2", "Plan: Q1/Q2", &["Share"]),
            visited("untagged", "Untagged", &[]),
            visited("features", "Features", &["share"]),
            visited("big", "Big", &["share"]),
            visited("same", "Same", &["share"]),
            visited("gone", "Deleted since", &["share"]),
        ];
        write(&paths, "Shared/Bound.md", &bound("bound", "bound\n"));
        let tags = vec!["share".to_string()];

        let planned = import(&paths, &api, &["Shared/Bound.md"], &tags, true);
        assert_eq!(planned.imported, 2, "{:?}", planned.actions);
        assert!(!paths
            .vault_root()
            .join("Shared")
            .join("Plan- Q1-Q2.md")
            .exists());

        let report = import(&paths, &api, &["Shared/Bound.md"], &tags, false);
        let imported = report
            .actions
            .iter()
            .filter(|action| action.kind == HedgeDocActionKind::Import)
            .map(|action| action.path.as_str())
            .collect::<Vec<_>>();
        // Imports go in note ID order; a later one taking a used name gets
        // its published ID appended.
        assert_eq!(
            imported,
            ["Shared/Plan- Q1-Q2.md", "Shared/Plan- Q1-Q2 (plan).md"]
        );
        assert!(report
            .actions
            .iter()
            .any(|action| action.kind == HedgeDocActionKind::Unavailable
                && action.path == "Shared/Big.md"));
        assert_eq!(
            read(&paths, "Shared/Plan- Q1-Q2 (plan).md"),
            format!("---\nhedgedoc: \"{SERVER}/plan\"\n---\n# Plan\n")
        );
        assert_eq!(report.changed_paths().len(), 2);
        assert_eq!(bound_note_count(&paths, "pad").unwrap(), 3);

        // The imported notes now sync like any bound note, and nothing is
        // imported twice.
        api.set("plan", "# Plan\nmore\n");
        let again = import(
            &paths,
            &api,
            &[
                "Shared/Bound.md",
                "Shared/Plan- Q1-Q2.md",
                "Shared/Plan- Q1-Q2 (plan).md",
            ],
            &tags,
            false,
        );
        assert_eq!(
            (again.imported, again.pulled),
            (0, 1),
            "{:?}",
            again.actions
        );
        assert!(read(&paths, "Shared/Plan- Q1-Q2 (plan).md").ends_with("# Plan\nmore\n"));
    }

    #[test]
    fn imports_need_no_tags_to_take_every_history_note() {
        let (_dir, paths) = vault();
        let mut api = MemoryHedgeDoc::default();
        api.add("a", "a\n");
        api.history = vec![visited("a", "", &[])];
        let report = import(&paths, &api, &[], &[], false);
        assert_eq!(report.imported, 1);
        assert!(read(&paths, "Shared/a.md").ends_with("---\na\n"));
    }

    fn translated(
        paths: &VaultPaths,
        api: &MemoryHedgeDoc,
        direction: HedgeDocDirection,
        authority: HedgeDocAuthority,
        candidates: &[&str],
    ) -> HedgeDocRouteReport {
        translated_with(paths, api, direction, authority, candidates, false, false)
    }

    /// A translating run that creates HedgeDoc notes for unbound notes
    /// when `create` is set.
    fn translated_with(
        paths: &VaultPaths,
        api: &MemoryHedgeDoc,
        direction: HedgeDocDirection,
        authority: HedgeDocAuthority,
        candidates: &[&str],
        create: bool,
        dry_run: bool,
    ) -> HedgeDocRouteReport {
        vulcan_core::scan_vault(paths, vulcan_core::ScanMode::Incremental).expect("scan");
        let config = vulcan_core::config::VaultConfig::default();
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
                max_changes: None,
                import: None,
                links: Some(HedgeDocLinks {
                    config: &config,
                    filter: None,
                    attachments: vulcan_core::config::HedgeDocAttachmentsConfig::Pull,
                }),
                create: create.then_some(HedgeDocCreate {
                    permission: Some("private"),
                }),
                managed_metadata: false,
                dry_run,
            },
            &|_| Ok(()),
        )
        .expect("translated run")
    }

    fn kind_of(report: &HedgeDocRouteReport, path: &str) -> HedgeDocActionKind {
        report
            .actions
            .iter()
            .find(|action| action.path == path)
            .map(|action| action.kind)
            .expect("an action for the note")
    }

    #[test]
    fn translated_links_render_for_hedgedoc_and_come_back_as_written() {
        use HedgeDocActionKind as Kind;
        let (_dir, paths) = vault();
        let api = MemoryHedgeDoc::default();
        api.add("plan", "");
        api.add("notes", "");
        let body = "See [[Notes]], [[Notes#Next steps|the steps]] and [[Missing]].\n\nAn image: ![[chart.png]]\n";
        write(&paths, "Plan.md", &bound("plan", body));
        write(
            &paths,
            "Notes.md",
            &bound("notes", "# Notes\n\n## Next steps\n"),
        );
        let both = ["Plan.md", "Notes.md"];
        let mirror = HedgeDocDirection::Mirror;
        let review = HedgeDocAuthority::Review;

        let report = translated(&paths, &api, mirror, review, &both);
        let rendered = format!(
            "See [Notes]({SERVER}/notes), [the steps]({SERVER}/notes#Next-steps) and Missing.\n\nAn image: chart.png (in the vault)\n"
        );
        assert_eq!(api.text("plan"), rendered);
        assert_eq!(api.text("notes"), "# Notes\n\n## Next steps\n");
        assert_eq!(kind_of(&report, "Plan.md"), Kind::Push);
        let plan = report.actions.iter().find(|a| a.path == "Plan.md").unwrap();
        assert!(
            plan.warnings
                .iter()
                .any(|warning| warning.contains("[[Missing]]")),
            "{:?}",
            plan.warnings
        );
        assert_eq!(
            read(&paths, "Plan.md"),
            bound("plan", body),
            "the vault keeps its links"
        );

        let again = translated(&paths, &api, mirror, review, &both);
        assert_eq!(kinds(&again), [Kind::Unchanged, Kind::Unchanged]);

        // In HedgeDoc: a label changed on a line with other links, and a new
        // line with links typed there.
        api.set(
            "plan",
            &rendered
                .replace(
                    &format!("[Notes]({SERVER}/notes),"),
                    &format!("[the notes]({SERVER}/notes),"),
                )
                .replace(
                    "(in the vault)\n",
                    &format!("(in the vault)\nMore in [Notes]({SERVER}/notes#Next-steps) and [the web](https://example.org).\n"),
                ),
        );
        let pulled = translated(&paths, &api, mirror, review, &both);
        assert_eq!(kind_of(&pulled, "Plan.md"), Kind::Pull);
        assert_eq!(
            read(&paths, "Plan.md"),
            bound(
                "plan",
                "See [[Notes|the notes]], [[Notes#Next steps|the steps]] and [[Missing]].\n\nAn image: ![[chart.png]]\nMore in [[Notes#Next steps|Notes]] and [the web](https://example.org).\n"
            ),
            "untouched links come back exactly as written, changed ones as vault links"
        );
        let settled = translated(&paths, &api, mirror, review, &both);
        assert_eq!(kinds(&settled), [Kind::Unchanged, Kind::Unchanged]);
    }

    #[test]
    fn a_translating_pull_writes_vault_links_and_a_switch_renders_once() {
        use HedgeDocActionKind as Kind;
        let (_dir, paths) = vault();
        let api = MemoryHedgeDoc::default();
        api.add("plan", &format!("Read [Notes]({SERVER}/notes#Next-steps) and [the plan]({SERVER}/plan#Goals).\n\n# Goals\n"));
        api.add("notes", "# Notes\n\n## Next steps\n");
        write(&paths, "Plan.md", &bound("plan", ""));
        write(
            &paths,
            "Notes.md",
            &bound("notes", "# Notes\n\n## Next steps\n"),
        );
        let both = ["Plan.md", "Notes.md"];
        let report = translated(
            &paths,
            &api,
            HedgeDocDirection::Pull,
            HedgeDocAuthority::Remote,
            &both,
        );
        assert_eq!(kind_of(&report, "Plan.md"), Kind::Pull);
        assert_eq!(
            read(&paths, "Plan.md"),
            bound(
                "plan",
                "Read [[Notes#Next steps|Notes]] and [[#Goals|the plan]].\n\n# Goals\n"
            )
        );

        // A route that synced verbatim starts translating: one push renders
        // the links, and the vault does not change.
        let (_dir, paths) = vault();
        let api = MemoryHedgeDoc::default();
        api.add("plan", "");
        api.add("notes", "");
        write(&paths, "Plan.md", &bound("plan", "See [[Notes]].\n"));
        write(&paths, "Notes.md", &bound("notes", "Notes.\n"));
        run(
            &paths,
            &api,
            HedgeDocDirection::Mirror,
            HedgeDocAuthority::Review,
            &both,
        );
        assert_eq!(api.text("plan"), "See [[Notes]].\n");
        let switched = translated(
            &paths,
            &api,
            HedgeDocDirection::Mirror,
            HedgeDocAuthority::Review,
            &both,
        );
        assert_eq!(kind_of(&switched, "Plan.md"), Kind::Push);
        assert_eq!(api.text("plan"), format!("See [Notes]({SERVER}/notes).\n"));
        assert_eq!(read(&paths, "Plan.md"), bound("plan", "See [[Notes]].\n"));
        let settled = translated(
            &paths,
            &api,
            HedgeDocDirection::Mirror,
            HedgeDocAuthority::Review,
            &both,
        );
        assert_eq!(kinds(&settled), [Kind::Unchanged, Kind::Unchanged]);
    }

    #[test]
    fn every_edit_beside_links_comes_back_as_exactly_that_edit() {
        use HedgeDocActionKind as Kind;
        let body = "# Plan\n\nSee [[Notes]], [[Notes#Next steps|steps]], [[Notes#^block]], ![[Notes]].\nPlain line ü.\n[Notes](Notes.md) and [[#Plan|top]] and [[Nowhere]].\n![[chart.png|200]] and [web](https://example.org)\n`[[Notes]]` in code\nLast line.\n";
        // Every line, links or not: links an edit does not touch come back
        // exactly as written.
        for index in 0..body.lines().count() {
            let (_dir, paths) = vault();
            let api = MemoryHedgeDoc::default();
            api.add("plan", "");
            api.add("notes", "");
            write(&paths, "Plan.md", &bound("plan", body));
            write(&paths, "Notes.md", &bound("notes", "## Next steps\n"));
            let both = ["Plan.md", "Notes.md"];
            let mirror = HedgeDocDirection::Mirror;
            let review = HedgeDocAuthority::Review;
            translated(&paths, &api, mirror, review, &both);
            let rendered = api.text("plan");
            assert_eq!(read(&paths, "Plan.md"), bound("plan", body));

            let edit = |text: &str| {
                text.lines()
                    .enumerate()
                    .map(|(at, text)| {
                        if at == index {
                            format!("{text} (edited)\n")
                        } else {
                            format!("{text}\n")
                        }
                    })
                    .collect::<String>()
            };
            api.set("plan", &edit(&rendered));
            let report = translated(&paths, &api, mirror, review, &both);
            assert_eq!(kind_of(&report, "Plan.md"), Kind::Pull, "line {index}");
            assert_eq!(
                read(&paths, "Plan.md"),
                bound("plan", &edit(body)),
                "an edit of line {index} in HedgeDoc"
            );
        }
    }

    #[test]
    fn unbound_notes_get_hedgedoc_notes_and_links_to_them_render_at_once() {
        use HedgeDocActionKind as Kind;
        let (_dir, paths) = vault();
        let api = MemoryHedgeDoc::default();
        api.add("plan", "");
        write(&paths, "Shared/Plan.md", &bound("plan", "See [[Notes]].\n"));
        write(&paths, "Shared/Notes.md", "# Notes\n\nBack to [[Plan]].\n");
        write(
            &paths,
            "Shared/Ideas.md",
            "---\ntitle: Ideas\n---\nLike [[Notes]].\n",
        );
        let all = ["Shared/Plan.md", "Shared/Notes.md", "Shared/Ideas.md"];
        let mirror = HedgeDocDirection::Mirror;
        let review = HedgeDocAuthority::Review;

        let planned = translated_with(&paths, &api, mirror, review, &all, true, true);
        assert_eq!(kind_of(&planned, "Shared/Notes.md"), Kind::Create);
        assert_eq!(kind_of(&planned, "Shared/Ideas.md"), Kind::Create);
        assert_eq!(planned.created, 2);
        assert!(planned.changed_paths().is_empty());
        assert!(api.created.borrow().is_empty(), "a dry run creates nothing");
        assert_eq!(
            read(&paths, "Shared/Notes.md"),
            "# Notes\n\nBack to [[Plan]].\n"
        );

        let report = translated_with(&paths, &api, mirror, review, &all, true, false);
        assert!(report.applied, "{:?}", report.actions);
        assert_eq!(report.created, 2, "{:?}", report.actions);
        let created = api.created.borrow().clone();
        assert_eq!(created.len(), 2);
        assert!(created
            .iter()
            .all(|(_, permission)| permission.as_deref() == Some("private")));
        let url_of = |path: &str| {
            let text = read(&paths, path);
            let line = text
                .lines()
                .find(|line| line.starts_with("hedgedoc: "))
                .unwrap_or_else(|| panic!("`{path}` is bound: {text}"));
            line["hedgedoc: ".len()..]
                .trim_matches(['"', '\''])
                .to_string()
        };
        let notes_url = url_of("Shared/Notes.md");
        let ideas_url = url_of("Shared/Ideas.md");
        assert_eq!(
            read(&paths, "Shared/Ideas.md"),
            format!("---\ntitle: Ideas\nhedgedoc: {ideas_url}\n---\nLike [[Notes]].\n"),
            "the binding joins the frontmatter and the body stays"
        );
        let id_of = |url: &str| url.rsplit('/').next().unwrap().to_string();
        assert_eq!(
            api.text("plan"),
            format!("See [Notes]({notes_url}).\n"),
            "a link to a note created in the same run renders at once"
        );
        assert_eq!(
            api.text(&id_of(&notes_url)),
            format!("# Notes\n\nBack to [Plan]({SERVER}/plan).\n")
        );
        assert_eq!(
            api.text(&id_of(&ideas_url)),
            format!("Like [Notes]({notes_url}).\n")
        );
        let mut changed = report.changed_paths();
        changed.sort();
        assert_eq!(
            changed,
            ["Shared/Ideas.md", "Shared/Notes.md"],
            "{:?}",
            report.actions
        );
        let creation = report
            .actions
            .iter()
            .find(|action| action.kind == Kind::Create && action.path == "Shared/Notes.md")
            .unwrap();
        assert_eq!(creation.note_url.as_deref(), Some(notes_url.as_str()));

        let again = translated_with(&paths, &api, mirror, review, &all, true, false);
        assert!(
            again
                .actions
                .iter()
                .all(|action| action.kind == Kind::Unchanged),
            "{:?}",
            again.actions
        );
        assert_eq!(api.created.borrow().len(), 2);
    }

    #[test]
    fn a_created_note_whose_binding_was_lost_is_bound_again_not_created_twice() {
        use HedgeDocActionKind as Kind;
        let (_dir, paths) = vault();
        let api = MemoryHedgeDoc::default();
        write(&paths, "Shared/Notes.md", "# Notes\n");
        let notes = ["Shared/Notes.md"];
        let push = HedgeDocDirection::Push;
        let local = HedgeDocAuthority::Local;
        translated_with(&paths, &api, push, local, &notes, true, false);
        let bound_file = read(&paths, "Shared/Notes.md");
        assert_ne!(bound_file, "# Notes\n");

        // As if the run stopped after the state recorded the new note but
        // before the binding was written.
        write(&paths, "Shared/Notes.md", "# Notes\n");
        let report = translated_with(&paths, &api, push, local, &notes, true, false);
        assert_eq!(kinds(&report), [Kind::Create], "{:?}", report.actions);
        assert_eq!(api.created.borrow().len(), 1, "nothing is created twice");
        assert_eq!(read(&paths, "Shared/Notes.md"), bound_file);
    }

    #[test]
    fn pulling_routes_and_routes_without_create_leave_unbound_notes_alone() {
        let (_dir, paths) = vault();
        let api = MemoryHedgeDoc::default();
        write(&paths, "Shared/Notes.md", "# Notes\n");
        let notes = ["Shared/Notes.md"];
        let review = HedgeDocAuthority::Review;
        let pull = translated_with(
            &paths,
            &api,
            HedgeDocDirection::Pull,
            review,
            &notes,
            true,
            false,
        );
        let off = translated_with(
            &paths,
            &api,
            HedgeDocDirection::Mirror,
            review,
            &notes,
            false,
            false,
        );
        assert!(pull.actions.is_empty() && off.actions.is_empty());
        assert!(api.created.borrow().is_empty());
        assert_eq!(read(&paths, "Shared/Notes.md"), "# Notes\n");
    }

    /// A run with managed metadata and no link translation.
    fn managed_run(
        paths: &VaultPaths,
        api: &MemoryHedgeDoc,
        direction: HedgeDocDirection,
        candidates: &[&str],
        dry_run: bool,
    ) -> HedgeDocRouteReport {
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
                authority: HedgeDocAuthority::Review,
                candidates: &candidates,
                max_notes: 100,
                max_content_bytes: 1_000_000,
                max_changes: None,
                import: None,
                links: None,
                create: None,
                managed_metadata: true,
                dry_run,
            },
            &|_| Ok(()),
        )
        .expect("managed run")
    }

    #[test]
    fn managed_metadata_generates_hedgedocs_block_and_merges_tags() {
        use HedgeDocActionKind as Kind;
        let (_dir, paths) = vault();
        let api = MemoryHedgeDoc::default();
        api.add(
            "plan",
            "---\ntitle: Old\ntags: [b]\ntype: slide\n---\nText\n",
        );
        let head = |tags: &str| format!("---\nhedgedoc: {SERVER}/plan\ntags: {tags}\n---\n");
        write(&paths, "Shared/Plan.md", &format!("{}Text\n", head("[a]")));
        let plan = ["Shared/Plan.md"];
        let mirror = HedgeDocDirection::Mirror;

        // The bodies agree; the tags of both sides are kept, and HedgeDoc
        // gets the note's name as its title and keeps `type: slide`.
        let report = managed_run(&paths, &api, mirror, &plan, false);
        assert_eq!(kinds(&report), [Kind::Merge], "{:?}", report.actions);
        assert_eq!(
            api.text("plan"),
            "---\ntitle: Plan\ntags:\n  - a\n  - b\ntype: slide\n---\nText\n"
        );
        assert_eq!(
            metadata::vault_tags(&read(&paths, "Shared/Plan.md")),
            ["a", "b"]
        );
        assert!(read(&paths, "Shared/Plan.md").ends_with("---\nText\n"));
        let again = managed_run(&paths, &api, mirror, &plan, false);
        assert_eq!(kinds(&again), [Kind::Unchanged], "{:?}", again.actions);

        // HedgeDoc drops a tag, renames the note, and edits the body.
        api.set(
            "plan",
            "---\ntitle: New\ntags:\n- b\ntype: slide\n---\nText, edited\n",
        );
        let report = managed_run(&paths, &api, mirror, &plan, false);
        assert_eq!(kinds(&report), [Kind::Merge], "{:?}", report.actions);
        let message = report.actions[0].message.clone().unwrap_or_default();
        assert!(message.contains("title changed to \"New\""), "{message}");
        let file = read(&paths, "Shared/Plan.md");
        assert_eq!(metadata::vault_tags(&file), ["b"]);
        assert!(file.ends_with("---\nText, edited\n"), "{file}");
        assert_eq!(
            api.text("plan"),
            "---\ntitle: Plan\ntags:\n  - b\ntype: slide\n---\nText, edited\n",
            "the title follows the note's name"
        );

        // A vault edit to the body leaves HedgeDoc's keys alone.
        write(
            &paths,
            "Shared/Plan.md",
            &format!("{}Text, edited again\n", head("[b]")),
        );
        let report = managed_run(&paths, &api, mirror, &plan, false);
        assert_eq!(kinds(&report), [Kind::Push], "{:?}", report.actions);
        assert_eq!(
            api.text("plan"),
            "---\ntitle: Plan\ntags:\n  - b\ntype: slide\n---\nText, edited again\n"
        );
        let again = managed_run(&paths, &api, mirror, &plan, false);
        assert_eq!(kinds(&again), [Kind::Unchanged], "{:?}", again.actions);
    }

    #[test]
    fn switching_to_managed_moves_the_block_out_of_the_vault_body() {
        use HedgeDocActionKind as Kind;
        let (_dir, paths) = vault();
        let api = MemoryHedgeDoc::default();
        let text = "---\ntype: slide\n---\n# Slides\n";
        api.add("plan", text);
        write(&paths, "Plan.md", &bound("plan", text));
        let mirror = HedgeDocDirection::Mirror;
        let review = HedgeDocAuthority::Review;
        run(&paths, &api, mirror, review, &["Plan.md"]);

        let planned = managed_run(&paths, &api, mirror, &["Plan.md"], true);
        assert_eq!(kinds(&planned), [Kind::Pull], "{:?}", planned.actions);
        assert!(planned.actions[0]
            .message
            .as_deref()
            .is_some_and(|message| message.contains("moves HedgeDoc's metadata block")));
        assert_eq!(read(&paths, "Plan.md"), bound("plan", text), "a dry run");

        let report = managed_run(&paths, &api, mirror, &["Plan.md"], false);
        assert_eq!(kinds(&report), [Kind::Pull], "{:?}", report.actions);
        assert_eq!(read(&paths, "Plan.md"), bound("plan", "# Slides\n"));
        assert_eq!(api.text("plan"), text, "a leading heading is the title");
        let again = managed_run(&paths, &api, mirror, &["Plan.md"], false);
        assert_eq!(kinds(&again), [Kind::Unchanged], "{:?}", again.actions);
    }

    #[test]
    fn imports_and_creations_keep_hedgedocs_block_out_of_the_vault() {
        use HedgeDocActionKind as Kind;
        let (_dir, paths) = vault();
        let mut api = MemoryHedgeDoc::default();
        api.add(
            "talk",
            "---\ntitle: Talk\ntags: [share]\ntype: slide\n---\nSlides\n",
        );
        api.history = vec![visited("talk", "Talk", &["share"])];
        write(
            &paths,
            "Shared/Draft.md",
            "---\ntags: [share]\n---\nDraft\n",
        );
        let candidates = vec!["Shared/Draft.md".to_string()];
        let report = run_route(
            &paths,
            &api,
            &HedgeDocRouteRequest {
                route: "pad",
                server_url: SERVER,
                property: DEFAULT_PROPERTY,
                direction: HedgeDocDirection::Mirror,
                authority: HedgeDocAuthority::Review,
                candidates: &candidates,
                max_notes: 100,
                max_content_bytes: 1_000_000,
                max_changes: None,
                import: Some(HedgeDocImport {
                    local_root: "Shared",
                    tags: &[],
                }),
                links: None,
                create: Some(HedgeDocCreate { permission: None }),
                managed_metadata: true,
                dry_run: false,
            },
            &|_| Ok(()),
        )
        .expect("run");
        assert_eq!(report.imported, 1, "{:?}", report.actions);
        assert_eq!(report.created, 1, "{:?}", report.actions);
        assert!(
            report
                .actions
                .iter()
                .all(|action| matches!(action.kind, Kind::Import | Kind::Create)),
            "nothing to do once both exist: {:?}",
            report.actions
        );
        let talk = read(&paths, "Shared/Talk.md");
        assert_eq!(metadata::vault_tags(&talk), ["share"]);
        assert!(talk.ends_with("---\nSlides\n"), "{talk}");
        let created = api.created.borrow()[0].0.clone();
        assert_eq!(
            api.text(&created),
            "---\ntitle: Draft\ntags:\n  - share\n---\nDraft\n"
        );
        assert_eq!(
            api.text("talk"),
            "---\ntitle: Talk\ntags: [share]\ntype: slide\n---\nSlides\n",
            "an imported note's block is left as HedgeDoc has it until something changes"
        );
    }
}
