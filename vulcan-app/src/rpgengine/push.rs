//! Publishing vault notes into an rpg-engine wiki as pages the vault leads
//! (roadmap 15.8, rpg-engine's step 13d writes).
//!
//! A push route selects the notes under its `local_root` (or its profile's
//! query) as its 9.41 audience, and refuses the whole run unless every note
//! says who reads it: `audience/players` makes an `inherit` page,
//! `audience/gm` a `restricted` one, and a note with neither, with
//! `rating/explicit`, or a GMs' note on a players' token stops the run before
//! anything is sent. Folder notes become parent pages; the rest sit under the
//! route's shelf.
//!
//! Each note's page gets a `UUIDv7` the route chooses and saves before the
//! create is sent, so a run cut short replays instead of duplicating. Links
//! between pushed notes become links by id; a link to a page made later in
//! the run is cut by the server (`link.forward`, allowed) and sent again in
//! a second pass once its target exists. Updates name the revision last
//! agreed (`If-Match`): a page edited in the app answers 412 and becomes a
//! conflict, never an overwrite. A change that would show a page to more
//! readers is refused in place and done by replacing the page with a new
//! id, which the server redirects the old one to. Files go up by BLAKE3
//! after their page names them.
//!
//! The route follows the feed from where it stopped, so it re-baselines on
//! updates the server made with no one editing (any event with a `cause`),
//! recognises its own echoes, and learns of app edits, "Keep mine" and "Use
//! the vault's", App leads, detaching, and pages trashed in the app.

use super::inbound::restore_withheld;
use super::outbound::{opens_with_rule, project, LinkTarget, Projection, ProjectionContext};
use super::state::{load_state, local_hash, save_state, PushMapping, RouteState};
use super::{
    check_push_capabilities, new_page_id, CreatePage, FeedResult, PageFile, PageResult, Refusal,
    RpgEngineApi, RpgError, Shelf, UpdatePage, WriteResult, Written, PUSH_ALLOWED_CODES,
};
use crate::integrations::contract::{PlanAction, PlanVerb};
use crate::publication::{
    gate_publication_selection, GateOptions, PublicationAudience, PublicationAudienceSummary,
    PublicationGateReport, PublicationSource,
};
use crate::AppError;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use vulcan_core::interchange_props::{
    frontmatter_to_props, props_hash, InterchangeContext, PropObject, PropValue,
};
use vulcan_core::paths::secure_read;
use vulcan_core::VaultPaths;

/// The most feed or listing requests one run makes before it gives up.
const MAX_PAGES_OF_RESULTS: usize = 10_000;

/// One push of one route.
#[derive(Debug, Clone)]
pub struct RpgPushRequest<'a> {
    pub route: &'a str,
    /// The normalized base URL the state is bound to.
    pub base_url: &'a str,
    pub wiki: &'a str,
    /// The vault folder whose notes are pushed and whose folder notes are
    /// parent pages.
    pub local_root: &'a str,
    /// The shelf top-level notes go under: its id or its role.
    pub shelf: &'a str,
    /// The profile's query; every note under `local_root` when `None`.
    pub query: Option<&'a str>,
    /// The permission profile the route or its profile binds.
    pub bound_permissions: Option<&'a str>,
    /// The permission profile the caller selected (`--permissions`).
    pub selected_permissions: Option<&'a str>,
    /// Notes pull routes map: a page the app leads is handed to the vault
    /// only by adopting it, so these are never pushed.
    pub pulled: &'a BTreeSet<String>,
    /// Trash the pages of notes that left the selection (`missing_policy =
    /// "archive"`; rpg-engine's trash keeps them restorable). Otherwise they
    /// stay and are forgotten.
    pub delete_missing: bool,
    pub max_pages: usize,
    /// The most Markdown bytes one run sends.
    pub max_content_bytes: u64,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RpgPushActionKind {
    /// A new page.
    Create,
    /// A page's body, title, type, files, place, or a narrowing.
    Update,
    /// A widening: a new page under a new id replaces the old one.
    Replace,
    /// The second pass: links to pages made later in the run.
    Link,
    /// A child made GMs-only so its parent's replace can go ahead; its own
    /// replace follows.
    Tighten,
    /// The note left the selection; its page went to the trash.
    Delete,
    /// The note left the selection; its page stays and is forgotten.
    Retain,
    /// The page was replaced elsewhere; the note now maps to its successor.
    Rebind,
    /// The page was edited in the app; nothing was overwritten.
    Conflict,
    /// rpg-engine refused the write.
    Refused,
    /// The note is not pushed this run (App leads, declined, trashed in the
    /// app, detached).
    Skip,
}

/// One planned or applied change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RpgPushAction {
    pub kind: RpgPushActionKind,
    pub local_path: String,
    /// The page's id (the new one, for a replace).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub page: String,
    /// The id a replace retired.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replaced: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The server's diagnostics, for a refused strict write.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
}

impl PlanAction for RpgPushAction {
    fn verb(&self) -> PlanVerb {
        match self.kind {
            RpgPushActionKind::Create => PlanVerb::Create,
            RpgPushActionKind::Update
            | RpgPushActionKind::Replace
            | RpgPushActionKind::Link
            | RpgPushActionKind::Tighten => PlanVerb::Update,
            RpgPushActionKind::Delete => PlanVerb::Delete,
            RpgPushActionKind::Retain => PlanVerb::Retain,
            RpgPushActionKind::Rebind => PlanVerb::Adopt,
            RpgPushActionKind::Conflict => PlanVerb::Conflict,
            RpgPushActionKind::Refused => PlanVerb::Refused,
            RpgPushActionKind::Skip => PlanVerb::Skip,
        }
    }

    fn local_path(&self) -> Option<&str> {
        Some(&self.local_path)
    }
}

/// Something a push converted or left out, by vault path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RpgPushDiagnostic {
    pub path: String,
    /// `link-redacted`, `link-dropped`, `link-unresolved`, `embed-linked`,
    /// `file-name-taken`, `file-link-dropped`, `pulled-note`,
    /// `outside-local-root`, `remote-edited`, `link-forward`,
    /// `files-pending`, `private-body-tag`, …
    pub kind: String,
    pub message: String,
}

/// What a push planned or did.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RpgPushReport {
    pub route: String,
    pub base_url: String,
    pub wiki: String,
    pub integration: String,
    pub dry_run: bool,
    /// Whether rpg-engine and the route state were changed.
    pub applied: bool,
    /// Whether the feed was too old and the wiki was listed instead.
    pub relisted: bool,
    pub events: usize,
    /// Of those, events the route's own integration caused.
    pub echoes: usize,
    /// Updates the server made with no one editing, taken as agreed.
    pub rebased: usize,
    pub selected: usize,
    pub unchanged: usize,
    pub created: usize,
    pub updated: usize,
    pub replaced: usize,
    pub linked: usize,
    pub deleted: usize,
    pub retained: usize,
    pub conflicts: usize,
    pub refused: usize,
    pub skipped: usize,
    /// Files whose bytes went up.
    pub uploaded: usize,
    pub actions: Vec<RpgPushAction>,
    pub diagnostics: Vec<RpgPushDiagnostic>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permissions: Option<PublicationAudienceSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate: Option<PublicationGateReport>,
}

impl RpgPushReport {
    /// How many writes the run makes (or would make) that change pages.
    #[must_use]
    pub fn changes(&self) -> usize {
        self.created + self.updated + self.replaced + self.deleted
    }

    fn action(&mut self, kind: RpgPushActionKind, path: &str, page: &str, reason: Option<String>) {
        match kind {
            RpgPushActionKind::Create => self.created += 1,
            RpgPushActionKind::Update => self.updated += 1,
            RpgPushActionKind::Replace => self.replaced += 1,
            RpgPushActionKind::Link => self.linked += 1,
            RpgPushActionKind::Delete => self.deleted += 1,
            RpgPushActionKind::Retain => self.retained += 1,
            RpgPushActionKind::Conflict => self.conflicts += 1,
            RpgPushActionKind::Refused => self.refused += 1,
            RpgPushActionKind::Skip => self.skipped += 1,
            RpgPushActionKind::Tighten | RpgPushActionKind::Rebind => {}
        }
        self.actions.push(RpgPushAction {
            kind,
            local_path: path.to_string(),
            page: page.to_string(),
            replaced: None,
            reason,
            diagnostics: Vec::new(),
        });
    }

    fn diagnostic(&mut self, path: &str, kind: &str, message: impl Into<String>) {
        self.diagnostics.push(RpgPushDiagnostic {
            path: path.to_string(),
            kind: kind.to_string(),
            message: message.into(),
        });
    }
}

/// A selected note and what its page should be.
struct Target {
    path: String,
    title: String,
    page_type: Option<String>,
    /// `inherit` or `restricted`.
    audience: String,
    /// The folder note above it, if the route pushes one.
    parent_path: Option<String>,
    depth: usize,
    content: String,
    links: Vec<crate::export::ExportLinkRecord>,
    // Resolved below.
    id: String,
    parent: String,
    readers: String,
    projection: Option<Projection>,
    projection_hash: String,
    /// v2 `properties`, typed notes only: the frontmatter as `props`
    /// (`JSON.stringify` form), its hash, the note's name, and the entity
    /// id it carries.
    props: Option<String>,
    props_hash: Option<String>,
    note_name: Option<String>,
    entity_id: Option<String>,
    /// References a pull left out of the note, put back into its props.
    withheld: BTreeMap<String, String>,
    /// v2 `properties`: the body's tags may stay as literal text
    /// (`allow: ["literal.tag"]`, RFC 0001 §4.5).
    literal_tags: bool,
    /// Why the note is not pushed this run, found while building its props.
    skip: Option<(&'static str, &'static str)>,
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

fn parent_folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn file_stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".md").unwrap_or(name)
}

/// The page type a note's `kind` asks for, among those a token may give.
fn page_type_of(properties: &serde_json::Value) -> Option<String> {
    match properties.get("kind").and_then(serde_json::Value::as_str) {
        Some(kind @ ("article" | "recap" | "notes" | "links")) => Some(kind.to_string()),
        Some("log") => Some("recap".to_string()),
        _ => None,
    }
}

/// Takes the type out of a write the server refused for it (one it does not
/// know yet, or does not let a token give), so the write can go without.
fn refused_type(answer: &WriteResult, page_type: &mut Option<String>) -> Option<String> {
    match answer {
        WriteResult::Refused(refusal) if refusal.refuses_type() => page_type.take(),
        _ => None,
    }
}

/// The readers word a shelf or page means here: `all` or `restricted`.
fn readers_word(readers: &str) -> &'static str {
    if readers == "all" || readers.is_empty() {
        "all"
    } else {
        "restricted"
    }
}

/// The selected notes as the route's audience, gated, with their audience
/// tags checked; anything that does not say who reads it refuses the run.
#[allow(clippy::too_many_lines)]
fn collect_targets(
    paths: &VaultPaths,
    request: &RpgPushRequest<'_>,
    restricted_allowed: bool,
    report: &mut RpgPushReport,
) -> Result<(Vec<Target>, Option<PublicationAudience>), AppError> {
    let root = request.local_root.trim_matches('/');
    let default_query = if root.is_empty() {
        "from notes".to_string()
    } else {
        format!(
            "from notes where file.path starts_with \"{}/\"",
            root.replace('"', "\\\"")
        )
    };
    let query = request.query.unwrap_or(&default_query);
    let audience = PublicationAudience::resolve(
        paths,
        request.bound_permissions,
        request.selected_permissions,
    )?;
    let selection = if let Some(audience) = &audience {
        let gated = gate_publication_selection(
            paths,
            audience,
            PublicationSource {
                query: Some(query),
                ..PublicationSource::default()
            },
            GateOptions {
                target: "rpgengine",
                profile: request.route,
                remote_base_url: Some(request.base_url),
                skip_violations: false,
                dry_run: request.dry_run,
            },
        )?;
        report.permissions = Some(audience.summary());
        report.gate = Some(gated.gate);
        gated.report
    } else {
        vulcan_core::scan_vault(paths, vulcan_core::ScanMode::Incremental)
            .map_err(AppError::operation)?;
        crate::export::execute_export_selection(paths, Some(query), None, None, None)?
    };
    let notes = crate::export::load_exported_notes(paths, &selection)?;
    let links = crate::export::load_export_links(paths, &notes)?;
    let grouped = crate::publication::links_by_source(&links);
    let mut targets = Vec::new();
    let mut violations = Vec::new();
    for note in &notes {
        let path = note.note.document_path.clone();
        if under_root(&path, root).is_none() {
            report.diagnostic(
                &path,
                "outside-local-root",
                "selected, but outside the route's `local_root`; not pushed",
            );
            continue;
        }
        if request.pulled.contains(&path) {
            report.diagnostic(
                &path,
                "pulled-note",
                "a pull route maps this note: its page is the app's; adopt it to push it",
            );
            continue;
        }
        let tags = note
            .note
            .tags
            .iter()
            .map(|tag| tag.trim_start_matches('#').to_ascii_lowercase())
            .collect::<BTreeSet<_>>();
        let audience_word = if tags.contains("rating/explicit") {
            violations.push(format!(
                "{path}: carries `rating/explicit`, which is never published"
            ));
            continue;
        } else if tags.contains("audience/gm") {
            if !restricted_allowed {
                violations.push(format!(
                    "{path}: a GMs' note (`audience/gm`), but the route's token is a players' token"
                ));
                continue;
            }
            "restricted"
        } else if tags.contains("audience/players") {
            "inherit"
        } else {
            violations.push(format!(
                "{path}: carries neither `audience/players` nor `audience/gm`"
            ));
            continue;
        };
        let title = note
            .note
            .properties
            .get("title")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .map_or_else(|| file_stem(&path).to_string(), ToString::to_string);
        targets.push(Target {
            title,
            page_type: page_type_of(&note.note.properties),
            audience: audience_word.to_string(),
            parent_path: None,
            depth: 0,
            content: note.content.clone(),
            links: grouped.get(&path).map_or_else(Vec::new, |links| {
                links.iter().map(|link| (*link).clone()).collect()
            }),
            id: String::new(),
            parent: String::new(),
            readers: String::new(),
            projection: None,
            projection_hash: String::new(),
            props: None,
            props_hash: None,
            note_name: None,
            entity_id: None,
            withheld: BTreeMap::new(),
            literal_tags: false,
            skip: None,
            path,
        });
    }
    if !violations.is_empty() {
        return Err(AppError::operation_with_code(
            "publication_refused",
            format!(
                "rpg-engine push route `{}` refused {} note(s); nothing was pushed:\n  {}\nEvery pushed note must carry `audience/players` or `audience/gm`.",
                request.route,
                violations.len(),
                violations.join("\n  ")
            ),
        ));
    }
    targets.sort_by(|left, right| left.path.cmp(&right.path));
    Ok((targets, audience))
}

/// Folder notes as parents: a note's parent is the nearest folder note
/// above it that the route pushes; notes with none sit under the shelf.
fn assign_parents(
    targets: &mut [Target],
    local_root: &str,
    folder_notes: &vulcan_core::folder_notes::FolderNotesConfig,
) {
    let root = local_root.trim_matches('/');
    let selected = targets
        .iter()
        .map(|target| target.path.clone())
        .collect::<BTreeSet<_>>();
    let mut parents = BTreeMap::new();
    for target in targets.iter() {
        let mut folder = folder_notes.folder_for_note_path(&target.path).map_or_else(
            || parent_folder(&target.path).to_string(),
            |own| parent_folder(&own).to_string(),
        );
        let mut parent = None;
        loop {
            let inside =
                root.is_empty() || folder == root || folder.starts_with(&format!("{root}/"));
            if !inside || folder.is_empty() && !root.is_empty() {
                break;
            }
            if let Some(note) = folder_notes.note_path_for_folder(&folder) {
                if note != target.path && selected.contains(&note) {
                    parent = Some(note);
                    break;
                }
            }
            if folder.is_empty() || folder == root {
                break;
            }
            folder = parent_folder(&folder).to_string();
        }
        parents.insert(target.path.clone(), parent);
    }
    for target in targets.iter_mut() {
        target.parent_path = parents.get(&target.path).cloned().flatten();
    }
    let depths = targets
        .iter()
        .map(|target| {
            let mut depth = 0;
            let mut current = target.parent_path.clone();
            while let Some(path) = current {
                depth += 1;
                if depth > 64 {
                    break;
                }
                current = parents.get(&path).cloned().flatten();
            }
            (target.path.clone(), depth)
        })
        .collect::<BTreeMap<_, _>>();
    for target in targets.iter_mut() {
        target.depth = depths[&target.path];
    }
}

/// The feed since the route's cursor, applied to the pushed pages.
#[derive(Default)]
struct FeedSummary {
    events: usize,
    echoes: usize,
    rebased: usize,
    relisted: bool,
    cursor: String,
    /// Mappings whose page moved to another id, by path, with the new id.
    rebind: Vec<(String, String)>,
    /// Mappings whose page must be read again (after "Keep mine").
    refresh: Vec<String>,
}

#[allow(clippy::too_many_lines)]
fn follow_feed(
    api: &dyn RpgEngineApi,
    wiki: &str,
    state: &mut RouteState,
    integration: &str,
    start: &str,
    relist: bool,
    (list_limit, feed_limit): (u32, u32),
) -> Result<FeedSummary, AppError> {
    let mut summary = FeedSummary::default();
    let by_id = state
        .pushed
        .iter()
        .map(|(path, mapping)| (mapping.id.clone(), path.clone()))
        .collect::<BTreeMap<_, _>>();
    let Some(mut cursor) = state.cursor.clone() else {
        summary.cursor = start.to_string();
        return Ok(summary);
    };
    let mut followed = false;
    for _ in 0..if relist { 0 } else { MAX_PAGES_OF_RESULTS } {
        let page = match api.changes(wiki, &cursor, feed_limit)? {
            FeedResult::Resync => break,
            FeedResult::Events(page) => page,
        };
        for event in &page.events {
            summary.events += 1;
            let ours =
                event.by.as_ref().and_then(|by| by.integration.as_deref()) == Some(integration);
            if ours {
                summary.echoes += 1;
            }
            let Some(path) = by_id.get(&event.page) else {
                continue;
            };
            let Some(mapping) = state.pushed.get_mut(path) else {
                continue;
            };
            let set_rev = |mapping: &mut PushMapping| {
                if !mapping.remote_edited {
                    if let Some(rev) = &event.rev {
                        mapping.rev.clone_from(rev);
                    }
                }
            };
            match event.kind.as_str() {
                // The server changed the page with no one editing (a link
                // shown or cut, a replace's redirect, a re-render): the new
                // text is agreed, unless an app edit is still unsettled.
                "update" if event.cause.is_some() => {
                    summary.rebased += 1;
                    if !mapping.remote_edited {
                        set_rev(mapping);
                        if let Some(hash) = &event.hash {
                            mapping.hash.clone_from(hash);
                        }
                    }
                }
                // The route's own writes: their answers were recorded
                // already, and a later echo must not roll the revision
                // back to an earlier write's.
                "update" | "move" | "audience" | "mode" if ours => {}
                // Another page type alone (a server's start step, or a GM's
                // choice) leaves the agreed text as it is: no conflict.
                "update"
                    if !event.parts.is_empty() && event.parts.iter().all(|part| part == "type") =>
                {
                    set_rev(mapping);
                }
                "update" => mapping.remote_edited = true,
                "move" | "audience" => {
                    set_rev(mapping);
                    if let Some(readers) = &event.readers {
                        mapping.readers = readers_word(readers).to_string();
                    }
                }
                "mode" => {
                    mapping.app_leads = event.mode.as_deref() == Some("app");
                    if mapping.app_leads {
                        // Handing the page to the app clears its conflict
                        // without a `settled` event.
                        mapping.refused = None;
                    }
                    set_rev(mapping);
                }
                "detach" => {
                    let path = path.clone();
                    state.pushed.remove(&path);
                    state.push_detached.insert(path);
                }
                "delete" | "removed" => match &event.replaced_by {
                    Some(new) => summary.rebind.push((path.clone(), new.clone())),
                    None => mapping.deleted = true,
                },
                "settled" => {
                    if let Some(rev) = &event.rev {
                        mapping.rev.clone_from(rev);
                    }
                    // The page's body as it is now is agreed: "Use the
                    // vault's" lets the next push replace it, and that push
                    // names it as its base.
                    if let Some(hash) = &event.hash {
                        mapping.hash.clone_from(hash);
                    }
                    mapping.remote_edited = false;
                    if event.resolution.as_deref() == Some("app") {
                        // "Keep mine". The event's `declined` is the server's
                        // sha256 of the refused push; the route compares its
                        // own blake3 of what it sent, recorded at the 412.
                        mapping.declined = mapping.refused.take();
                        summary.refresh.push(path.clone());
                    } else {
                        mapping.refused = None;
                    }
                }
                _ => {}
            }
        }
        cursor = page.cursor;
        if !page.more {
            followed = true;
            break;
        }
    }
    if followed {
        summary.cursor = cursor;
        return Ok(summary);
    }
    // 410: list the wiki again and compare the pushed pages with it.
    summary.relisted = true;
    let mut listed = BTreeMap::new();
    let mut first_cursor = None;
    let mut after: Option<String> = None;
    for _ in 0..MAX_PAGES_OF_RESULTS {
        let listing = api.list_pages(wiki, after.as_deref(), list_limit)?;
        first_cursor.get_or_insert(listing.cursor);
        for entry in listing.pages {
            listed.insert(entry.id.clone(), entry);
        }
        match listing.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    for (path, mapping) in &mut state.pushed {
        if !mapping.created {
            continue;
        }
        match listed.get(&mapping.id) {
            Some(entry) => {
                if entry.hash == mapping.hash {
                    if !mapping.remote_edited {
                        mapping.rev.clone_from(&entry.rev);
                    }
                } else {
                    mapping.remote_edited = true;
                }
                mapping.app_leads = entry.mode.as_deref() == Some("app");
                mapping.readers = readers_word(&entry.readers).to_string();
            }
            None => match api.page(wiki, &mapping.id)? {
                PageResult::Replaced { replaced_by } if !replaced_by.is_empty() => {
                    summary.rebind.push((path.clone(), replaced_by));
                }
                PageResult::Found(page) => {
                    mapping.rev.clone_from(&page.entry.rev);
                }
                _ => mapping.deleted = true,
            },
        }
    }
    summary.cursor = first_cursor.unwrap_or_default();
    Ok(summary)
}

/// Points a mapping at the page that replaced its own, as it is now.
fn rebind(
    api: &dyn RpgEngineApi,
    wiki: &str,
    mapping: &mut PushMapping,
    new: &str,
) -> Result<bool, AppError> {
    if let PageResult::Found(page) = api.page(wiki, new)? {
        mapping.id.clone_from(&page.entry.id);
        mapping.rev.clone_from(&page.entry.rev);
        mapping.hash.clone_from(&page.entry.hash);
        mapping.readers = readers_word(&page.entry.readers).to_string();
        mapping.created = true;
        mapping.replaces = None;
        mapping.deleted = false;
        Ok(true)
    } else {
        mapping.deleted = true;
        Ok(false)
    }
}

/// What the route does with one note now.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Decision {
    Create,
    Replace,
    Update(Box<UpdatePage>),
    Unchanged,
    Skip(&'static str, &'static str),
    /// A conflict still waiting to be settled in the app.
    Pending,
}

fn page_files(target: &Target) -> Vec<PageFile> {
    target
        .projection
        .as_ref()
        .map_or_else(Vec::new, |projection| {
            projection
                .files
                .iter()
                .map(|(file, _)| file.clone())
                .collect()
        })
}

fn decide(mapping: Option<&PushMapping>, target: &Target) -> Decision {
    if let Some((kind, reason)) = target.skip {
        return Decision::Skip(kind, reason);
    }
    let Some(mapping) = mapping else {
        return Decision::Create;
    };
    if !mapping.created {
        return if mapping.replaces.is_some() {
            Decision::Replace
        } else {
            Decision::Create
        };
    }
    if mapping.app_leads {
        return Decision::Skip(
            "app-leads",
            "a GM made the page App leads in rpg-engine; the vault no longer pushes it",
        );
    }
    if mapping.deleted {
        return Decision::Skip(
            "remote-deleted",
            "the page went to the trash in rpg-engine; restore it there or remove the note's state",
        );
    }
    if mapping.readers == "restricted" && target.readers == "all" {
        return Decision::Replace;
    }
    let files = page_files(target);
    let file_hashes = files
        .iter()
        .map(|file| file.hash.clone())
        .collect::<Vec<_>>();
    let body_changed = mapping.sent != target.projection_hash || mapping.files != file_hashes;
    let mut update = UpdatePage {
        strict: true,
        allow: allowed_codes(target),
        ..UpdatePage::default()
    };
    if body_changed {
        if mapping.declined.as_deref() == Some(target.projection_hash.as_str()) {
            return Decision::Skip(
                "declined",
                "a GM kept the app's version (\"Keep mine\"); pushed again once the note changes",
            );
        }
        if mapping.remote_edited
            && mapping.refused.as_deref() == Some(target.projection_hash.as_str())
        {
            return Decision::Pending;
        }
        update.markdown = target
            .projection
            .as_ref()
            .map(|projection| projection.markdown.clone());
        update.files = Some(files);
    }
    if mapping.title != target.title {
        update.title = Some(target.title.clone());
    }
    if mapping.page_type != target.page_type {
        update.page_type.clone_from(&target.page_type);
    }
    if mapping.parent != target.parent {
        update.parent = Some(target.parent.clone());
    }
    if mapping.audience != target.audience {
        update.audience = Some(target.audience.clone());
    }
    if target.props.is_some() && mapping.props_sent != target.props_hash {
        update.props.clone_from(&target.props);
        update.base_props_hash.clone_from(&mapping.props_hash);
    }
    if update.is_empty() {
        Decision::Unchanged
    } else {
        Decision::Update(Box::new(update))
    }
}

/// The mapping after a write the server accepted: what the vault sent and
/// the revision, hash, and readers the server answered.
fn agree(mapping: &mut PushMapping, target: &Target, written: &Written) {
    mapping.id.clone_from(&written.page.id);
    mapping.created = true;
    mapping.replaces = None;
    mapping.rev.clone_from(&written.page.rev);
    mapping.hash.clone_from(&written.page.hash);
    mapping.parent.clone_from(&target.parent);
    mapping.audience.clone_from(&target.audience);
    mapping.readers = readers_word(&written.page.readers).to_string();
    mapping.title.clone_from(&target.title);
    mapping.page_type.clone_from(&target.page_type);
    mapping.sent.clone_from(&target.projection_hash);
    mapping.files = page_files(target)
        .into_iter()
        .map(|file| file.hash)
        .collect();
    mapping.remote_edited = false;
    mapping.refused = None;
    mapping.declined = None;
    mapping.deleted = false;
    mapping.app_leads = false;
    if target.props.is_some() {
        mapping.props_sent.clone_from(&target.props_hash);
        // An id the server minted in place of the note's: what the note
        // holds once it has adopted it.
        if let Some(minted) = target
            .entity_id
            .as_ref()
            .and_then(|sent| written.minted.get(sent))
        {
            mapping.props_sent = target
                .props
                .as_deref()
                .and_then(|props| with_entity_id(props, minted))
                .map(|(_, hash)| hash);
        }
        mapping.props_hash.clone_from(&written.page.props_hash);
    }
    if written.page.note_name.is_some() {
        mapping.note_name.clone_from(&written.page.note_name);
    }
    if written.page.entity_id.is_some() {
        mapping.entity_id.clone_from(&written.page.entity_id);
    }
}

/// `props` (`JSON.stringify` form) with `id` set to `entity_id`, and the
/// result's hash.
fn with_entity_id(props: &str, entity_id: &str) -> Option<(String, String)> {
    let mut object = serde_json::from_str::<PropObject>(props).ok()?;
    object.insert("id", PropValue::String(entity_id.to_string()));
    Some((object.to_json(), props_hash(&object)))
}

/// `props` with its audience tags replaced by `tag` (in the first one's
/// place), and the result's hash.
fn with_audience_tag(props: &str, tag: &str) -> Option<(String, String)> {
    let object = serde_json::from_str::<PropObject>(props).ok()?;
    let mut out = PropObject::new();
    let mut placed = false;
    for (key, value) in object.iter() {
        match (key, value) {
            ("tags", PropValue::Array(items)) => {
                let mut tags = Vec::new();
                for item in items {
                    match item {
                        PropValue::String(existing) if existing.starts_with("audience/") => {
                            if !placed {
                                tags.push(PropValue::String(tag.to_string()));
                                placed = true;
                            }
                        }
                        other => tags.push(other.clone()),
                    }
                }
                if !placed {
                    tags.push(PropValue::String(tag.to_string()));
                    placed = true;
                }
                out.insert(key, PropValue::Array(tags));
            }
            _ => out.insert(key, value.clone()),
        }
    }
    if !placed {
        out.insert(
            "tags",
            PropValue::Array(vec![PropValue::String(tag.to_string())]),
        );
    }
    Some((out.to_json(), props_hash(&out)))
}

/// `props` with `tag` added to its tags when they hold no audience tag (the
/// note's tag was written in its body): rpg-engine reads the page's
/// audience from there.
fn with_audience_tag_kept(props: &PropObject, tag: &str) -> PropObject {
    let is_audience = |value: &PropValue| matches!(value, PropValue::String(existing) if existing.starts_with("audience/"));
    let mut out = PropObject::new();
    let mut placed = false;
    for (key, value) in props.iter() {
        if key != "tags" {
            out.insert(key, value.clone());
            continue;
        }
        placed = true;
        let mut items = match value {
            PropValue::Array(items) => items.clone(),
            PropValue::Null => Vec::new(),
            other => vec![other.clone()],
        };
        if !items.iter().any(is_audience) {
            items.push(PropValue::String(tag.to_string()));
        }
        out.insert(key, PropValue::Array(items));
    }
    if !placed {
        out.insert(
            "tags",
            PropValue::Array(vec![PropValue::String(tag.to_string())]),
        );
    }
    out
}

/// The YAML between a note's frontmatter fences, if it has a block.
fn frontmatter_text(content: &str) -> Option<&str> {
    let rest = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("---\r\n"))?;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\n', '\r']);
        if trimmed == "---" || trimmed == "..." {
            return Some(&rest[..offset]);
        }
        offset += line.len();
    }
    None
}

/// Keeps only the tags readers may see: on a page every reader opens, the
/// pack's public prefixes (`audience/`); the rest stay in the vault (RFC
/// 0001 §4.5).
fn public_tags_only(props: &PropObject, public: &[String]) -> PropObject {
    let is_public = |tag: &str| public.iter().any(|prefix| tag.starts_with(prefix.as_str()));
    let mut out = PropObject::new();
    for (key, value) in props.iter() {
        if key != "tags" {
            out.insert(key, value.clone());
            continue;
        }
        match value {
            PropValue::Array(items) => out.insert(
                key,
                PropValue::Array(
                    items
                        .iter()
                        .filter(|item| matches!(item, PropValue::String(tag) if is_public(tag)))
                        .cloned()
                        .collect(),
                ),
            ),
            PropValue::String(tag) if is_public(tag) => out.insert(key, value.clone()),
            PropValue::String(_) => {}
            _ => out.insert(key, value.clone()),
        }
    }
    out
}

/// v2 `properties`: every page's `props` (RFC 0003 §7.1). A Vault-leads
/// page needs its audience tag there, so an untyped note sends that tag
/// alone and keeps the rest of its frontmatter. With `typed`, a typed
/// note's whole frontmatter travels (RFC 0001 §4.3), references resolved
/// against the collection's typed notes and the route's untyped pages, and
/// on pages every reader opens only the public tags. A note whose
/// frontmatter cannot travel, or a typed note without an `id`, is not
/// pushed this run.
#[allow(clippy::too_many_lines)]
fn attach_props(
    paths: &VaultPaths,
    targets: &mut [Target],
    typed: bool,
    report: &mut RpgPushReport,
) -> Result<(), AppError> {
    let mut context = InterchangeContext::new();
    let mut typed_paths = BTreeSet::new();
    // `audience/*` and the prefixes the pack declares public travel on
    // pages players read (RFC 0001 §4.5).
    let mut public = vec!["audience/".to_string()];
    if crate::worldbuilding::is_worldbuilding_vault(paths) {
        if let Ok(pack) = vulcan_core::worldbuilding::check::WbPack::load(paths.vault_root()) {
            for prefix in pack.public_tags {
                if !public.contains(&prefix) {
                    public.push(prefix);
                }
            }
        }
    }
    if typed {
        let (_, _, records, _) = crate::mdbase::load_worldbuilding_inputs(paths, None)?;
        for record in &records.records {
            let field = |key: &str| {
                record
                    .frontmatter
                    .get(key)
                    .and_then(serde_json::Value::as_str)
            };
            if field("type").is_some() {
                typed_paths.insert(record.path.clone());
                if let Some(id) = field("id") {
                    context.add_note(file_stem(&record.path), id);
                }
            }
        }
    }
    for target in targets.iter() {
        if !typed_paths.contains(&target.path) {
            context.add_page(file_stem(&target.path), target.id.clone());
        }
    }
    for target in targets.iter_mut() {
        // Body tags stay in the body as literal text (RFC 0001 §4.5,
        // worldbuilding-model 24d7030): allowed on a GMs' page or when all
        // are public; a players' page with a private body tag is held back,
        // since only frontmatter tags are kept from players [SEC-12].
        let private = body_tags(&target.content)
            .into_iter()
            .filter(|tag| !public.iter().any(|prefix| tag.starts_with(prefix.as_str())))
            .collect::<Vec<_>>();
        if target.readers == "all" && !private.is_empty() {
            report.diagnostic(
                &target.path,
                "private-body-tag",
                format!(
                    "players read this page, but its body carries tags they may not see ({}); move them into frontmatter, where the push keeps them back",
                    private
                        .iter()
                        .map(|tag| format!("#{tag}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            );
            target.skip = Some((
                "private-body-tag",
                "its body carries tags players may not see (see the diagnostics)",
            ));
            continue;
        }
        target.literal_tags = true;
        let tag = if target.audience == "restricted" {
            "audience/gm"
        } else {
            "audience/players"
        };
        if !typed_paths.contains(&target.path) {
            // An untyped page carries its frontmatter verbatim, unvalidated
            // (RFC 0001 §3.2, Q-D2).
            let source = frontmatter_text(&target.content).unwrap_or("");
            let mut props = match frontmatter_to_props(source, &context) {
                Ok(props) => props,
                Err(error) => {
                    report.diagnostic(&target.path, "props-refused", error.to_string());
                    target.skip = Some((
                        "props-refused",
                        "its frontmatter cannot travel as props (see the diagnostics)",
                    ));
                    continue;
                }
            };
            if matches!(props.get("type"), Some(PropValue::String(_))) {
                // A typed note where typed props cannot go (no world, or
                // not a worldbuilding collection): its audience tag alone.
                props = PropObject::new();
            } else if target.readers == "all" {
                props = public_tags_only(&props, &public);
            }
            let props = restore_withheld(&with_audience_tag_kept(&props, tag), &target.withheld);
            target.props_hash = Some(props_hash(&props));
            target.props = Some(props.to_json());
            // Its file name travels too, so a GM's pull names the note as
            // the vault does (RFC 0001 §4.3); readers are never served it.
            target.note_name = Some(file_stem(&target.path).to_string());
            continue;
        }
        let source = frontmatter_text(&target.content).unwrap_or("");
        let props = match frontmatter_to_props(source, &context) {
            Ok(props) => props,
            Err(error) => {
                report.diagnostic(&target.path, "props-refused", error.to_string());
                target.skip = Some((
                    "props-refused",
                    "its frontmatter cannot travel as props (see the diagnostics)",
                ));
                continue;
            }
        };
        let Some(PropValue::String(entity_id)) = props.get("id").cloned() else {
            report.diagnostic(
                &target.path,
                "entity-id-missing",
                "a typed note without an `id`; give it one (worldbuilding spec 2.4) to push it",
            );
            target.skip = Some(("entity-id-missing", "a typed note without an `id`"));
            continue;
        };
        let props = if target.readers == "all" {
            public_tags_only(&props, &public)
        } else {
            props
        };
        let props = restore_withheld(&props, &target.withheld);
        // An entity page's title is its `name` (RFC 0003 §6.1): a title
        // that differs is refused (`props.titleDerived`).
        if let Some(PropValue::String(name)) = props.get("name") {
            if !name.trim().is_empty() {
                target.title.clone_from(name);
            }
        }
        target.props_hash = Some(props_hash(&props));
        target.props = Some(props.to_json());
        target.note_name = Some(file_stem(&target.path).to_string());
        target.entity_id = Some(entity_id);
    }
    Ok(())
}

/// The codes a write of `target` lets through.
fn allowed_codes(target: &Target) -> Vec<String> {
    let mut codes = PUSH_ALLOWED_CODES
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    if target.literal_tags {
        codes.push("literal.tag".to_string());
    }
    codes
}

/// The tags written in a note's body, outside code.
fn body_tags(content: &str) -> Vec<String> {
    let body = frontmatter_text(content).map_or(content, |frontmatter| {
        // The frontmatter is a slice of the note: the body starts after
        // its closing line.
        let end = frontmatter.as_ptr() as usize - content.as_ptr() as usize + frontmatter.len();
        content[end..].split_once('\n').map_or("", |(_, body)| body)
    });
    super::transform::literal_tags(body)
        .into_iter()
        .map(|(_, tag)| tag)
        .collect()
}

fn has_forward_links(written: &Written) -> bool {
    written
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.code == "link.forward")
}

fn refusal_reason(refusal: &Refusal) -> String {
    if refusal.message.is_empty() {
        format!(
            "rpg-engine refused the write ({} {})",
            refusal.status, refusal.code
        )
    } else {
        format!(
            "rpg-engine refused the write ({} {}): {}",
            refusal.status, refusal.code, refusal.message
        )
    }
}

fn diagnostic_lines(refusal: &Refusal) -> Vec<String> {
    refusal
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.fatal)
        .map(|diagnostic| match diagnostic.line {
            Some(line) => format!("line {line}: {} {}", diagnostic.code, diagnostic.text),
            None if diagnostic.text.is_empty() && !diagnostic.path.is_empty() => {
                format!("{} at {}", diagnostic.code, diagnostic.props_path())
            }
            None => format!("{} {}", diagnostic.code, diagnostic.text),
        })
        .collect()
}

/// The run's working set: the state, the targets, the report.
struct Run<'a> {
    paths: &'a VaultPaths,
    api: &'a dyn RpgEngineApi,
    request: &'a RpgPushRequest<'a>,
    integration: String,
    state: RouteState,
    report: RpgPushReport,
    /// Paths whose pages carried links to pages not made yet.
    second_pass: Vec<String>,
    /// Whether file bytes go up before the page that names them (v2, whose
    /// uploads are per wiki: the order RFC 0003 recommends) instead of after
    /// it (v1, whose uploads are per page).
    uploads_first: bool,
    /// v2 `properties`: each target's props by path, for tightening a
    /// child, whose audience tag must move with its audience.
    props: BTreeMap<String, String>,
}

impl Run<'_> {
    fn wiki(&self) -> &str {
        self.request.wiki
    }

    #[allow(clippy::too_many_lines)]
    fn create(&mut self, target: &Target) -> Result<(), AppError> {
        let mapping = self
            .state
            .pushed
            .get(&target.path)
            .cloned()
            .unwrap_or_default();
        let replaces = mapping.replaces.clone();
        let page_type = match &replaces {
            Some(old) => self.type_to_keep(old, &mapping, target)?,
            None => target.page_type.clone(),
        };
        let mut page = CreatePage {
            id: target.id.clone(),
            parent: target.parent.clone(),
            title: target.title.clone(),
            page_type,
            audience: target.audience.clone(),
            mode: "vault".to_string(),
            markdown: target
                .projection
                .as_ref()
                .map_or_else(String::new, |projection| projection.markdown.clone()),
            files: page_files(target),
            strict: true,
            allow: allowed_codes(target),
            replaces: replaces.clone(),
            props: target.props.clone(),
            note_name: target.note_name.clone(),
        };
        if self.uploads_first {
            self.upload(target, true)?;
        }
        let mut answer = self.api.create_page(self.wiki(), &page, false)?;
        if let Some(refused) = refused_type(&answer, &mut page.page_type) {
            self.type_refused(&target.path, &refused);
            answer = self.api.create_page(self.wiki(), &page, false)?;
        }
        // A replace refused for its children: make each child the route
        // maps GMs-only (a narrowing), then try once more; the children's
        // own replaces follow in this run.
        if let WriteResult::Refused(refusal) = &answer {
            if refusal.code == "sync.widen.children" && replaces.is_some() {
                let mut tightened = true;
                for child in refusal.pages.clone() {
                    tightened &= self.tighten(&child)?;
                }
                if tightened {
                    answer = self.api.create_page(self.wiki(), &page, false)?;
                }
            }
        }
        let kind = if replaces.is_some() {
            RpgPushActionKind::Replace
        } else {
            RpgPushActionKind::Create
        };
        match answer {
            WriteResult::Written(written) => {
                let entry = self.state.pushed.entry(target.path.clone()).or_default();
                agree(entry, target, &written);
                if has_forward_links(&written) {
                    self.second_pass.push(target.path.clone());
                }
                self.report
                    .action(kind, &target.path, &written.page.id, None);
                if let Some(minted) = target
                    .entity_id
                    .as_ref()
                    .and_then(|sent| written.minted.get(sent))
                {
                    self.adopt_entity_id(&target.path, target.entity_id.as_deref(), minted)?;
                }
                if written.replayed {
                    self.settle_replay(target, &written)?;
                }
                if let Some(old) = replaces {
                    // The server moved the old page's children under the
                    // new one.
                    for mapping in self.state.pushed.values_mut() {
                        if mapping.parent == old {
                            mapping.parent.clone_from(&written.page.id);
                        }
                    }
                    if let Some(action) = self.report.actions.last_mut() {
                        action.replaced = Some(old);
                    }
                }
                if !self.uploads_first {
                    self.upload(target, true)?;
                }
            }
            WriteResult::Refused(refusal)
                if refusal.code == "sync.replaced"
                    && refusal.replaced_by.as_deref() == Some(target.id.as_str()) =>
            {
                // The replace went through in an earlier run; take its page.
                let mut mapping = mapping;
                if rebind(self.api, self.wiki(), &mut mapping, &target.id)? {
                    self.state.pushed.insert(target.path.clone(), mapping);
                    self.report
                        .action(RpgPushActionKind::Rebind, &target.path, &target.id, None);
                }
            }
            WriteResult::Refused(refusal) => {
                let mut restored = mapping;
                if let Some(old) = &restored.replaces {
                    // The old page stays the note's.
                    restored.id.clone_from(old);
                    restored.replaces = None;
                    restored.created = true;
                    self.state.pushed.insert(target.path.clone(), restored);
                } else {
                    self.state.pushed.remove(&target.path);
                }
                self.refused(&target.path, &target.id, &refusal);
            }
            WriteResult::Stale { .. } => {
                return Err(RpgError::Protocol(
                    "rpg-engine answered a create with 412".to_string(),
                )
                .into());
            }
        }
        Ok(())
    }

    /// The type a page replacing `old` is made with: the one rpg-engine
    /// holds for `old`, which it may have changed since the last push,
    /// unless the note now asks for another.
    fn type_to_keep(
        &self,
        old: &str,
        mapping: &PushMapping,
        target: &Target,
    ) -> Result<Option<String>, AppError> {
        if mapping.page_type == target.page_type {
            if let PageResult::Found(page) = self.api.page(self.wiki(), old)? {
                if !page.entry.page_type.is_empty() {
                    return Ok(Some(page.entry.page_type));
                }
            }
        }
        Ok(target.page_type.clone())
    }

    fn type_refused(&mut self, path: &str, page_type: &str) {
        self.report.diagnostic(
            path,
            "type-refused",
            format!("rpg-engine does not take the page type `{page_type}`; the page was pushed without it"),
        );
    }

    /// Writes the entity id rpg-engine holds into the note at `path`, in
    /// place of `provisional` (RFC 0003 §9.5): references in the vault go
    /// by name, so the note's own `id` is all that changes. A note whose id
    /// changed meanwhile is left alone and reported.
    fn adopt_entity_id(
        &mut self,
        path: &str,
        provisional: Option<&str>,
        entity_id: &str,
    ) -> Result<(), AppError> {
        let source = String::from_utf8(
            secure_read(self.paths.vault_root(), Path::new(path)).map_err(|error| {
                AppError::operation(format!("could not read `{path}`: {error}"))
            })?,
        )
        .map_err(|_| AppError::operation(format!("`{path}` is not UTF-8")))?;
        let held = frontmatter_text(&source)
            .and_then(|yaml| yaml_serde::from_str::<yaml_serde::Value>(yaml).ok())
            .and_then(|yaml| {
                yaml.get("id")
                    .and_then(|id| id.as_str())
                    .map(str::to_string)
            });
        if held.as_deref() == Some(entity_id) {
            return Ok(());
        }
        if held.as_deref() != provisional {
            self.report.diagnostic(
                path,
                "entity-id-not-adopted",
                format!("rpg-engine holds the entity as `{entity_id}`, but the note's `id` changed during the run; set it to that id"),
            );
            return Ok(());
        }
        let value = yaml_serde::Value::String(entity_id.to_string());
        let Some(after) = vulcan_core::refactor::set_frontmatter_property_in_source(
            &source,
            path,
            "id",
            Some(&value),
        )
        .map_err(AppError::operation)?
        else {
            return Ok(());
        };
        crate::notes::write_note_content(
            self.paths,
            path,
            Some(&source),
            &after,
            "rpgengine.entity_id",
            self.request
                .selected_permissions
                .or(self.request.bound_permissions),
            vulcan_core::Verbosity::Quiet,
        )?;
        self.report.diagnostic(
            path,
            "entity-id-minted",
            format!(
                "rpg-engine minted the entity id `{entity_id}` in place of `{}`; the note now carries it",
                provisional.unwrap_or("")
            ),
        );
        Ok(())
    }

    /// Renames the note a page stands for, when the vault's name moved on
    /// from the one rpg-engine holds.
    fn rename(&mut self, target: &Target) -> Result<(), AppError> {
        let Some(note_name) = target.note_name.as_deref() else {
            return Ok(());
        };
        let Some(mapping) = self.state.pushed.get(&target.path).cloned() else {
            return Ok(());
        };
        if !mapping.created || mapping.note_name.as_deref() == Some(note_name) {
            return Ok(());
        }
        let answer = self.api.set_note_name(
            self.wiki(),
            &mapping.id,
            note_name,
            mapping.note_name.as_deref(),
            &mapping.rev,
        )?;
        match answer {
            WriteResult::Written(written) => {
                if let Some(entry) = self.state.pushed.get_mut(&target.path) {
                    entry.rev.clone_from(&written.page.rev);
                    entry.hash.clone_from(&written.page.hash);
                    entry.note_name = Some(note_name.to_string());
                    if written.page.props_hash.is_some() {
                        entry.props_hash.clone_from(&written.page.props_hash);
                    }
                }
            }
            WriteResult::Stale { .. } => self.report.diagnostic(
                &target.path,
                "note-name-moved",
                "rpg-engine holds another note name than the one last agreed; the page keeps it",
            ),
            WriteResult::Refused(refusal) => self.refused(&target.path, &mapping.id, &refusal),
        }
        Ok(())
    }

    fn refused(&mut self, path: &str, page: &str, refusal: &Refusal) {
        self.report.action(
            RpgPushActionKind::Refused,
            path,
            page,
            Some(refusal_reason(refusal)),
        );
        if let Some(action) = self.report.actions.last_mut() {
            action.diagnostics = diagnostic_lines(refusal);
        }
    }

    /// Makes the page `id` GMs-only, if the route maps it.
    fn tighten(&mut self, id: &str) -> Result<bool, AppError> {
        let Some((path, mapping)) = self
            .state
            .pushed
            .iter()
            .find(|(_, mapping)| mapping.id == id || mapping.replaces.as_deref() == Some(id))
            .map(|(path, mapping)| (path.clone(), mapping.clone()))
        else {
            self.report.diagnostic(
                id,
                "widen-children",
                format!("page {id} would be shown to more readers under its parent's replacement, and the route does not push it; make it GMs-only in rpg-engine"),
            );
            return Ok(false);
        };
        let tightened = self
            .props
            .get(&path)
            .and_then(|props| with_audience_tag(props, "audience/gm"));
        let update = UpdatePage {
            audience: Some("restricted".to_string()),
            props: tightened.as_ref().map(|(props, _)| props.clone()),
            base_props_hash: mapping.props_hash.clone(),
            ..UpdatePage::default()
        };
        match self
            .api
            .update_page(self.wiki(), id, &mapping.rev, &update, false)?
        {
            WriteResult::Written(written) => {
                let entry = self.state.pushed.entry(path.clone()).or_default();
                entry.rev.clone_from(&written.page.rev);
                entry.hash.clone_from(&written.page.hash);
                entry.audience = "restricted".to_string();
                entry.readers = "restricted".to_string();
                if let Some((_, hash)) = tightened {
                    entry.props_sent = Some(hash);
                    entry.props_hash.clone_from(&written.page.props_hash);
                }
                self.report.action(
                    RpgPushActionKind::Tighten,
                    &path,
                    id,
                    Some(
                        "made GMs-only so its parent can be replaced; replaced itself next"
                            .to_string(),
                    ),
                );
                Ok(true)
            }
            WriteResult::Stale { .. } => {
                self.report.action(
                    RpgPushActionKind::Conflict,
                    &path,
                    id,
                    Some("edited in rpg-engine, so it could not be made GMs-only for its parent's replace".to_string()),
                );
                Ok(false)
            }
            WriteResult::Refused(refusal) => {
                self.refused(&path, id, &refusal);
                Ok(false)
            }
        }
    }

    /// A create the server answered `replayed`: it kept the page an earlier
    /// run made and did not compare bodies (sync-v1 evaluation, 2.9 item 4).
    /// When the body it holds is not the one sent, an earlier body of this
    /// route's is pushed again as an update; a body someone else wrote
    /// since stands, as an edit in the app does.
    fn settle_replay(&mut self, target: &Target, written: &Written) -> Result<(), AppError> {
        let sent = target
            .projection
            .as_ref()
            .map_or("", |projection| projection.markdown.as_str());
        if written.markdown == sent {
            return Ok(());
        }
        let ours = written
            .page
            .by
            .as_ref()
            .and_then(|by| by.integration.as_deref())
            == Some(self.integration.as_str());
        if !ours {
            if let Some(entry) = self.state.pushed.get_mut(&target.path) {
                entry.remote_edited = true;
            }
            self.report.action(
                RpgPushActionKind::Conflict,
                &target.path,
                &written.page.id,
                Some("the page existed from an earlier run and was edited in rpg-engine since; the app's version stands until the note changes".to_string()),
            );
            return Ok(());
        }
        self.report.diagnostic(
            &target.path,
            "create-replayed",
            "the page existed from an earlier run with an older body; the note's body is pushed again",
        );
        if let Some(entry) = self.state.pushed.get_mut(&target.path) {
            entry.sent.clear();
        }
        let mapping = self.state.pushed.get(&target.path).cloned();
        if let Decision::Update(update) = decide(mapping.as_ref(), target) {
            self.update(target, &update, RpgPushActionKind::Update)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn update(
        &mut self,
        target: &Target,
        update: &UpdatePage,
        pass: RpgPushActionKind,
    ) -> Result<(), AppError> {
        let mut retried = false;
        let mut update = update.clone();
        loop {
            let Some(mapping) = self.state.pushed.get(&target.path).cloned() else {
                return Ok(());
            };
            let names_files = update.files.is_some() || mapping.files_pending;
            if self.uploads_first && names_files && !retried {
                self.upload(target, !mapping.files_pending)?;
            }
            // Name the body last agreed beside the revision, so a stale body
            // is a conflict rpg-engine records (v2's `base.hash`).
            update.base_hash = update.markdown.is_some().then(|| mapping.hash.clone());
            let answer =
                self.api
                    .update_page(self.wiki(), &mapping.id, &mapping.rev, &update, false)?;
            if let Some(refused) = refused_type(&answer, &mut update.page_type) {
                self.type_refused(&target.path, &refused);
                if update.is_empty() {
                    // Nothing else to say; not asked again until `kind`
                    // changes.
                    if let Some(entry) = self.state.pushed.get_mut(&target.path) {
                        entry.page_type.clone_from(&target.page_type);
                    }
                    self.report.unchanged += 1;
                    return Ok(());
                }
                continue;
            }
            match answer {
                WriteResult::Written(written) => {
                    let entry = self.state.pushed.entry(target.path.clone()).or_default();
                    agree(entry, target, &written);
                    if has_forward_links(&written) {
                        if pass == RpgPushActionKind::Link {
                            self.report.diagnostic(
                                &target.path,
                                "link-forward",
                                "a link names a page that could not be made; it stays cut",
                            );
                        } else {
                            self.second_pass.push(target.path.clone());
                        }
                    }
                    if !written.replayed || pass != RpgPushActionKind::Link {
                        self.report.action(pass, &target.path, &mapping.id, None);
                    }
                    if names_files && !self.uploads_first {
                        self.upload(target, true)?;
                    }
                    return Ok(());
                }
                WriteResult::Stale { rev, hash, by, .. } => {
                    let own = by.as_ref().and_then(|by| by.integration.as_deref())
                        == Some(self.integration.as_str());
                    if !retried && !mapping.remote_edited && (hash == mapping.hash || own) {
                        // Only metadata moved (a GM's move or rename), or
                        // the route's own write a run cut short did not
                        // record: the body agreed stands, so go on from
                        // the revision now.
                        if let Some(entry) = self.state.pushed.get_mut(&target.path) {
                            entry.rev = rev;
                        }
                        retried = true;
                        continue;
                    }
                    if let Some(entry) = self.state.pushed.get_mut(&target.path) {
                        entry.remote_edited = true;
                        entry.refused = Some(target.projection_hash.clone());
                    }
                    self.report.action(
                        RpgPushActionKind::Conflict,
                        &target.path,
                        &mapping.id,
                        Some("edited in rpg-engine since it was agreed; nothing was overwritten. Settle it in the app (\"Use the vault's\" or \"Keep mine\")".to_string()),
                    );
                    return Ok(());
                }
                WriteResult::Refused(refusal) => {
                    if let Some(partial) = &refusal.partial {
                        // Tightening goes first: a narrowing landed and the
                        // rest did not. Take the page as it is now.
                        if let Some(entry) = self.state.pushed.get_mut(&target.path) {
                            entry.rev.clone_from(&partial.page.rev);
                            entry.hash.clone_from(&partial.page.hash);
                            entry.readers = readers_word(&partial.page.readers).to_string();
                            entry.parent.clone_from(&partial.page.parent);
                            entry.audience.clone_from(&partial.page.audience);
                        }
                        self.report.diagnostic(
                            &target.path,
                            "partial",
                            format!(
                                "rpg-engine applied part of the write and refused the rest ({})",
                                refusal.code
                            ),
                        );
                    }
                    match refusal.code.as_str() {
                        "sync.widen" => {
                            // The server judges readers: replace instead.
                            let mut entry = mapping.clone();
                            entry.replaces = Some(mapping.id.clone());
                            entry.id = new_page_id();
                            entry.created = false;
                            self.state.pushed.insert(target.path.clone(), entry.clone());
                            let replacing = Target {
                                id: entry.id.clone(),
                                ..target.shallow_clone()
                            };
                            return self.create(&replacing);
                        }
                        "sync.replaced" if !retried => {
                            if let Some(new) = refusal.replaced_by.clone() {
                                let mut entry = mapping.clone();
                                if rebind(self.api, self.wiki(), &mut entry, &new)? {
                                    self.state.pushed.insert(target.path.clone(), entry);
                                    self.report.action(
                                        RpgPushActionKind::Rebind,
                                        &target.path,
                                        &new,
                                        Some(format!("{} was replaced by {new}", mapping.id)),
                                    );
                                    retried = true;
                                    continue;
                                }
                            }
                            self.refused(&target.path, &mapping.id, &refusal);
                        }
                        "sync.declined" => {
                            if let Some(entry) = self.state.pushed.get_mut(&target.path) {
                                entry.declined = Some(target.projection_hash.clone());
                            }
                            self.report.action(
                                RpgPushActionKind::Skip,
                                &target.path,
                                &mapping.id,
                                Some("a GM kept the app's version (\"Keep mine\"); pushed again once the note changes".to_string()),
                            );
                        }
                        "sync.appLeads" => {
                            if let Some(entry) = self.state.pushed.get_mut(&target.path) {
                                entry.app_leads = true;
                            }
                            self.report.action(
                                RpgPushActionKind::Skip,
                                &target.path,
                                &mapping.id,
                                Some("a GM made the page App leads in rpg-engine; the vault no longer pushes it".to_string()),
                            );
                        }
                        "sync.detached" | "sync.otherIntegration" => {
                            self.state.pushed.remove(&target.path);
                            self.state.push_detached.insert(target.path.clone());
                            self.refused(&target.path, &mapping.id, &refusal);
                        }
                        "notFound" => {
                            if let Some(entry) = self.state.pushed.get_mut(&target.path) {
                                entry.deleted = true;
                            }
                            self.refused(&target.path, &mapping.id, &refusal);
                        }
                        _ => {
                            self.refused(&target.path, &mapping.id, &refusal);
                        }
                    }
                    return Ok(());
                }
            }
        }
    }

    /// Uploads the bytes of the files a page names and lacks.
    /// Uploads the bytes of the files `target` names: those `files/missing`
    /// reports, or with `check` false all of them (a v2 retry of a failed
    /// upload, whose page already names the hashes; bytes already there are
    /// answered as a replay).
    fn upload(&mut self, target: &Target, check: bool) -> Result<(), AppError> {
        let Some(projection) = &target.projection else {
            return Ok(());
        };
        if projection.files.is_empty() {
            return Ok(());
        }
        let Some(id) = self
            .state
            .pushed
            .get(&target.path)
            .map(|mapping| mapping.id.clone())
        else {
            return Ok(());
        };
        let hashes = projection
            .files
            .iter()
            .map(|(file, _)| file.hash.clone())
            .collect::<Vec<_>>();
        let mut pending = false;
        let missing = if check {
            self.api.files_missing(self.wiki(), &id, &hashes)?
        } else {
            hashes
        };
        for hash in missing {
            let Some((_, source)) = projection.files.iter().find(|(file, _)| file.hash == hash)
            else {
                continue;
            };
            let bytes =
                secure_read(self.paths.vault_root(), Path::new(source)).map_err(|error| {
                    AppError::operation(format!("failed to read `{source}`: {error}"))
                })?;
            match self.api.put_file(self.wiki(), &id, &hash, &bytes) {
                Ok(()) => self.report.uploaded += 1,
                Err(error) => {
                    pending = true;
                    self.report.diagnostic(
                        source,
                        "files-pending",
                        format!("the upload failed and is retried next run: {error}"),
                    );
                }
            }
        }
        if let Some(entry) = self.state.pushed.get_mut(&target.path) {
            entry.files_pending = pending;
        }
        Ok(())
    }

    fn remove(&mut self, path: &str) -> Result<(), AppError> {
        let Some(mapping) = self.state.pushed.get(path).cloned() else {
            return Ok(());
        };
        if !mapping.created || mapping.deleted || mapping.app_leads || !self.request.delete_missing
        {
            self.state.pushed.remove(path);
            self.report.action(
                RpgPushActionKind::Retain,
                path,
                &mapping.id,
                Some(
                    "the note left the selection; the page stays in rpg-engine and is forgotten"
                        .to_string(),
                ),
            );
            return Ok(());
        }
        let mut rev = mapping.rev.clone();
        for _ in 0..2 {
            match self.api.delete_page(self.wiki(), &mapping.id, &rev)? {
                None => {
                    self.state.pushed.remove(path);
                    self.report.action(
                        RpgPushActionKind::Delete,
                        path,
                        &mapping.id,
                        Some(
                            "the note left the selection; the page went to rpg-engine's trash"
                                .to_string(),
                        ),
                    );
                    return Ok(());
                }
                Some(WriteResult::Stale { rev: now, hash, .. })
                    if hash == mapping.hash && !mapping.remote_edited && rev == mapping.rev =>
                {
                    rev = now;
                }
                Some(WriteResult::Stale { .. }) => {
                    self.report.action(
                        RpgPushActionKind::Conflict,
                        path,
                        &mapping.id,
                        Some("the note left the selection, but its page was edited in rpg-engine; it was not deleted".to_string()),
                    );
                    return Ok(());
                }
                Some(WriteResult::Refused(refusal))
                    if refusal.code == "notFound" || refusal.code == "sync.replaced" =>
                {
                    self.state.pushed.remove(path);
                    self.report.action(
                        RpgPushActionKind::Retain,
                        path,
                        &mapping.id,
                        Some(
                            "the note left the selection and its page is already gone".to_string(),
                        ),
                    );
                    return Ok(());
                }
                Some(WriteResult::Refused(refusal)) => {
                    self.refused(path, &mapping.id, &refusal);
                    return Ok(());
                }
                Some(WriteResult::Written(_)) => {
                    return Err(RpgError::Protocol(
                        "rpg-engine answered a delete with a page".to_string(),
                    )
                    .into());
                }
            }
        }
        Ok(())
    }
}

impl Target {
    /// A copy without the parsed links (enough to send a write).
    fn shallow_clone(&self) -> Self {
        Self {
            path: self.path.clone(),
            title: self.title.clone(),
            page_type: self.page_type.clone(),
            audience: self.audience.clone(),
            parent_path: self.parent_path.clone(),
            depth: self.depth,
            content: String::new(),
            links: Vec::new(),
            id: self.id.clone(),
            parent: self.parent.clone(),
            readers: self.readers.clone(),
            projection: self.projection.clone(),
            projection_hash: self.projection_hash.clone(),
            withheld: self.withheld.clone(),
            literal_tags: self.literal_tags,
            props: self.props.clone(),
            props_hash: self.props_hash.clone(),
            note_name: self.note_name.clone(),
            entity_id: self.entity_id.clone(),
            skip: self.skip,
        }
    }
}

/// Every target's computed readers, parents first.
fn assign_readers(targets: &mut [Target], shelf_readers: &str) {
    let mut readers = BTreeMap::<String, String>::new();
    let mut order = (0..targets.len()).collect::<Vec<_>>();
    order.sort_by_key(|index| targets[*index].depth);
    for index in order {
        let target = &targets[index];
        let above = target
            .parent_path
            .as_ref()
            .and_then(|parent| readers.get(parent).cloned())
            .unwrap_or_else(|| readers_word(shelf_readers).to_string());
        let own = if target.audience == "restricted" {
            "restricted".to_string()
        } else {
            above
        };
        readers.insert(target.path.clone(), own.clone());
        targets[index].readers = own;
    }
}

fn project_all(
    paths: &VaultPaths,
    targets: &mut [Target],
    audience: Option<&PublicationAudience>,
) -> Result<(), AppError> {
    let link_targets = targets
        .iter()
        .map(|target| {
            (
                target.path.clone(),
                LinkTarget {
                    id: target.id.clone(),
                    readers: target.readers.clone(),
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    let redaction = crate::export::LinkRedaction::new(None, None);
    for target in targets.iter_mut() {
        let links = target.links.iter().collect::<Vec<_>>();
        let projection = project(
            &target.content,
            &links,
            &ProjectionContext {
                paths,
                title: &target.title,
                readers: &target.readers,
                targets: &link_targets,
                audience,
                redaction: &redaction,
            },
        )?;
        target.projection_hash = local_hash(projection.markdown.as_bytes());
        target.projection = Some(projection);
    }
    Ok(())
}

/// Pushes a route's notes into its rpg-engine wiki: follows the feed, gates
/// and projects the notes, and unless the request is a dry run, creates,
/// updates, replaces, links, uploads, and deletes, then saves the route
/// state with the feed cursor it started from.
///
/// # Errors
///
/// On rpg-engine failures (an unknown API or missing write feature fails
/// closed), a note without an audience, a publication gate refusal,
/// malformed state, or budgets exceeded. Refused writes of single pages are
/// reported, not errors.
#[allow(clippy::too_many_lines)]
pub fn push_rpgengine(
    paths: &VaultPaths,
    api: &dyn RpgEngineApi,
    request: &RpgPushRequest<'_>,
) -> Result<RpgPushReport, AppError> {
    let capabilities = api.capabilities()?;
    check_push_capabilities(&capabilities, request.wiki)?;
    let token = capabilities
        .token
        .clone()
        .unwrap_or_else(|| unreachable!("checked above"));
    let restricted_allowed = token
        .read_audiences()
        .iter()
        .any(|audience| audience == "restricted");
    let mut state = load_state(paths, request.route)?
        .unwrap_or_else(|| RouteState::new(request.base_url, request.wiki));
    if (state.base_url != request.base_url || state.wiki != request.wiki)
        && !state.pushed.is_empty()
    {
        return Err(AppError::operation_with_code(
            "route_state_invalid",
            format!(
                "route `{}` pushed to wiki `{}` at {}, not wiki `{}` at {}; remove its state to bind it to the new wiki",
                request.route, state.wiki, state.base_url, request.wiki, request.base_url
            ),
        ));
    }
    // A route moving to another API version keeps its pages only through a
    // token that acts as the same integration (a v2 token minted to succeed
    // the v1 one), and lists the wiki again: the old cursor and revisions
    // mean nothing to the new version, and a page whose body hash still
    // matches takes its new revision.
    let switched = state.cursor.is_some() && state.api_version() != capabilities.version;
    if switched && !state.pushed.is_empty() {
        if let Some(old) = state
            .integration
            .as_deref()
            .filter(|old| *old != token.integration)
        {
            return Err(AppError::operation_with_code(
                "route_state_invalid",
                format!(
                    "route `{}` pushed its pages as integration `{old}` over API version {}; the new token acts as `{}`. Mint the version {} token to succeed `{old}` so the route keeps leading its pages",
                    request.route,
                    state.api_version(),
                    token.integration,
                    capabilities.version
                ),
            ));
        }
    }
    let wiki = api.wiki(request.wiki)?;
    let shelf: Shelf = wiki
        .shelves
        .iter()
        .find(|shelf| shelf.id == request.shelf || shelf.role == request.shelf)
        .cloned()
        .ok_or_else(|| {
            AppError::operation(format!(
                "the rpg-engine wiki has no shelf `{}` this token reads (shelves: {})",
                request.shelf,
                wiki.shelves
                    .iter()
                    .map(|shelf| format!("{} ({})", shelf.label(), shelf.id))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })?;
    let list_limit = capabilities.limits.list_max.unwrap_or(200).clamp(1, 500);
    let feed_limit = capabilities.limits.feed_max.unwrap_or(500).clamp(1, 1000);

    let mut report = RpgPushReport {
        route: request.route.to_string(),
        base_url: request.base_url.to_string(),
        wiki: request.wiki.to_string(),
        integration: token.integration.clone(),
        dry_run: request.dry_run,
        applied: false,
        relisted: false,
        events: 0,
        echoes: 0,
        rebased: 0,
        selected: 0,
        unchanged: 0,
        created: 0,
        updated: 0,
        replaced: 0,
        linked: 0,
        deleted: 0,
        retained: 0,
        conflicts: 0,
        refused: 0,
        skipped: 0,
        uploaded: 0,
        actions: Vec::new(),
        diagnostics: Vec::new(),
        permissions: None,
        gate: None,
    };

    // The selection first: a note that does not say who reads it stops the
    // run before anything is read or written remotely.
    let (mut targets, audience) = collect_targets(paths, request, restricted_allowed, &mut report)?;
    if targets.len() > request.max_pages {
        return Err(AppError::operation_with_code(
            "remote_too_large",
            format!(
                "the route selects {} notes, more than its limit of {}",
                targets.len(),
                request.max_pages
            ),
        ));
    }
    report.selected = targets.len();
    let detached = state.push_detached.clone();
    targets.retain(|target| {
        let keep = !detached.contains(&target.path);
        if !keep {
            report.diagnostic(
                &target.path,
                "detached",
                "its page was detached from the route and is the app's now; not pushed",
            );
        }
        keep
    });
    let config = vulcan_core::load_vault_config(paths).config;
    assign_parents(&mut targets, request.local_root, &config.folder_notes);

    let feed = follow_feed(
        api,
        request.wiki,
        &mut state,
        &token.integration,
        &wiki.cursor,
        switched,
        (list_limit, feed_limit),
    )?;
    report.events = feed.events;
    report.echoes = feed.echoes;
    report.rebased = feed.rebased;
    report.relisted = feed.relisted;
    for (path, new) in &feed.rebind {
        if let Some(mapping) = state.pushed.get_mut(path) {
            let old = mapping.id.clone();
            if rebind(api, request.wiki, mapping, new)? {
                report.action(
                    RpgPushActionKind::Rebind,
                    path,
                    new,
                    Some(format!("{old} was replaced by {new}")),
                );
            }
        }
    }
    for path in &feed.refresh {
        if let Some(mapping) = state.pushed.get_mut(path) {
            if let PageResult::Found(page) = api.page(request.wiki, &mapping.id)? {
                mapping.rev.clone_from(&page.entry.rev);
                mapping.hash.clone_from(&page.entry.hash);
            }
        }
    }

    // Ids: mapped notes keep theirs; a note renamed or moved in the vault
    // keeps its page when its body is what an orphaned mapping last sent.
    let selected_paths = targets
        .iter()
        .map(|target| target.path.clone())
        .collect::<BTreeSet<_>>();
    for target in &mut targets {
        target.id = state
            .pushed
            .get(&target.path)
            .map_or_else(new_page_id, |mapping| mapping.id.clone());
    }
    assign_readers(&mut targets, &shelf.readers);
    let orphans = state
        .pushed
        .iter()
        .filter(|(path, mapping)| !selected_paths.contains(*path) && mapping.created)
        .map(|(path, mapping)| (mapping.sent.clone(), path.clone()))
        .collect::<BTreeMap<_, _>>();
    if !orphans.is_empty() {
        project_all(paths, &mut targets, audience.as_ref())?;
        let mut claimed = BTreeSet::new();
        for target in &mut targets {
            if state.pushed.contains_key(&target.path) {
                continue;
            }
            if let Some(old_path) = orphans.get(&target.projection_hash) {
                if claimed.insert(old_path.clone()) {
                    if let Some(mapping) = state.pushed.remove(old_path) {
                        target.id.clone_from(&mapping.id);
                        report.diagnostic(
                            &target.path,
                            "renamed",
                            format!("moved or renamed from `{old_path}`; its page is kept"),
                        );
                        state.pushed.insert(target.path.clone(), mapping);
                    }
                }
            }
        }
    }
    // A page shown to more readers is replaced under a new id: choose it
    // now, so its children and the notes linking it name the new page.
    // Over v2 `properties` every page carries `props` with its audience
    // tag; typed notes carry their whole frontmatter where the wiki takes
    // typed props and the vault is a worldbuilding collection.
    let properties = capabilities.version == super::API_VERSION_2
        && capabilities
            .features
            .iter()
            .any(|feature| feature == super::FEATURE_PROPERTIES);
    let typed = properties
        && wiki.typed == Some(true)
        && crate::worldbuilding::is_worldbuilding_vault(paths);
    // Notes to give the entity id rpg-engine holds: path, the id they
    // carry, the held one.
    let mut adopt: Vec<(String, Option<String>, String)> = Vec::new();
    let mut replacing = BTreeMap::new();
    for target in &mut targets {
        if let Some(mapping) = state.pushed.get(&target.path) {
            if mapping.created
                && !mapping.app_leads
                && !mapping.deleted
                && mapping.readers == "restricted"
                && target.readers == "all"
            {
                target.id = new_page_id();
                replacing.insert(target.path.clone(), mapping.id.clone());
            }
        }
    }
    let ids = targets
        .iter()
        .map(|target| (target.path.clone(), target.id.clone()))
        .collect::<BTreeMap<_, _>>();
    for target in &mut targets {
        target.parent = target
            .parent_path
            .as_ref()
            .and_then(|parent| ids.get(parent).cloned())
            .unwrap_or_else(|| shelf.id.clone());
    }
    project_all(paths, &mut targets, audience.as_ref())?;
    if properties {
        for target in &mut targets {
            if let Some(mapping) = state.pushed.get(&target.path) {
                target.withheld.clone_from(&mapping.withheld);
            }
        }
        attach_props(paths, &mut targets, typed, &mut report)?;
        // The entity ids rpg-engine holds win over notes that have not
        // adopted them yet (a write-back cut short).
        for target in &mut targets {
            let held = state
                .pushed
                .get(&target.path)
                .and_then(|mapping| mapping.entity_id.clone());
            if let (Some(held), Some(props)) = (held, target.props.as_deref()) {
                if target.entity_id.as_deref() != Some(held.as_str()) {
                    if let Some((props, hash)) = with_entity_id(props, &held) {
                        adopt.push((target.path.clone(), target.entity_id.clone(), held.clone()));
                        target.props = Some(props);
                        target.props_hash = Some(hash);
                        target.entity_id = Some(held);
                    }
                }
            }
        }
    }
    let mut bytes = 0_u64;
    for target in &targets {
        if let Some(projection) = &target.projection {
            bytes = bytes.saturating_add(projection.markdown.len() as u64);
            for (kind, message) in &projection.diagnostics {
                report.diagnostic(&target.path, kind, message.clone());
            }
        }
    }
    if bytes > request.max_content_bytes {
        return Err(RpgError::TooLarge {
            limit: request.max_content_bytes,
        }
        .into());
    }
    targets.sort_by(|left, right| {
        left.depth
            .cmp(&right.depth)
            .then(left.path.cmp(&right.path))
    });
    let removals = state
        .pushed
        .keys()
        .filter(|path| !targets.iter().any(|target| target.path == **path))
        .cloned()
        .collect::<Vec<_>>();

    if request.dry_run {
        for target in &targets {
            let mapping = state.pushed.get(&target.path);
            match decide(mapping, target) {
                Decision::Create => {
                    report.action(RpgPushActionKind::Create, &target.path, &target.id, None);
                }
                Decision::Replace => {
                    report.action(
                        RpgPushActionKind::Replace,
                        &target.path,
                        &target.id,
                        Some("shown to more readers: a new page replaces the old one".to_string()),
                    );
                    if let Some(action) = report.actions.last_mut() {
                        action.replaced = replacing.get(&target.path).cloned();
                    }
                }
                Decision::Update(_) => {
                    report.action(RpgPushActionKind::Update, &target.path, &target.id, None);
                }
                Decision::Unchanged => report.unchanged += 1,
                Decision::Pending => report.action(
                    RpgPushActionKind::Conflict,
                    &target.path,
                    &target.id,
                    Some("edited in rpg-engine; waiting to be settled in the app".to_string()),
                ),
                Decision::Skip(_, reason) => report.action(
                    RpgPushActionKind::Skip,
                    &target.path,
                    &target.id,
                    Some(reason.to_string()),
                ),
            }
            if mapping.is_some_and(|mapping| mapping.remote_edited) {
                report.diagnostic(
                    &target.path,
                    "remote-edited",
                    "edited in rpg-engine since the vault last pushed it",
                );
            }
        }
        for path in &removals {
            let id = state.pushed[path].id.clone();
            let kind = if request.delete_missing && state.pushed[path].created {
                RpgPushActionKind::Delete
            } else {
                RpgPushActionKind::Retain
            };
            report.action(kind, path, &id, None);
        }
        return Ok(report);
    }

    // Save the ids of the pages about to be made before sending anything,
    // so a run cut short replays them.
    for target in &targets {
        let mapping = state.pushed.get(&target.path);
        let decision = decide(mapping, target);
        match decision {
            Decision::Create if mapping.is_none() => {
                state.pushed.insert(
                    target.path.clone(),
                    PushMapping {
                        id: target.id.clone(),
                        ..PushMapping::default()
                    },
                );
            }
            Decision::Replace if mapping.is_some_and(|mapping| mapping.created) => {
                if let Some(mapping) = state.pushed.get_mut(&target.path) {
                    mapping.replaces = Some(mapping.id.clone());
                    mapping.id.clone_from(&target.id);
                    mapping.created = false;
                }
            }
            _ => {}
        }
    }
    state.base_url = request.base_url.to_string();
    state.wiki = request.wiki.to_string();
    state.integration = Some(token.integration.clone());
    state.set_api_version(capabilities.version);
    if switched {
        // The old version's cursor must not outlive the switch: the feed was
        // relisted above and its effects are in the state now.
        state.cursor = Some(feed.cursor.clone());
    }
    save_state(paths, request.route, &state)?;

    let mut run = Run {
        paths,
        api,
        request,
        integration: token.integration.clone(),
        state,
        report,
        second_pass: Vec::new(),
        uploads_first: capabilities.version == super::API_VERSION_2,
        props: targets
            .iter()
            .filter_map(|target| Some((target.path.clone(), target.props.clone()?)))
            .collect(),
    };
    let outcome = (|| -> Result<(), AppError> {
        for (path, provisional, held) in &adopt {
            run.adopt_entity_id(path, provisional.as_deref(), held)?;
        }
        for target in &targets {
            // Decide now: an earlier replace may have tightened this page.
            let mut target = target.shallow_clone();
            if let Some(mapping) = run.state.pushed.get(&target.path) {
                target.id.clone_from(&mapping.id);
            }
            // The parent's page as it is now: a parent refused this run
            // keeps its old page (or has none yet).
            if let Some(parent_path) = &target.parent_path {
                match run.state.pushed.get(parent_path) {
                    Some(parent) if parent.created => target.parent.clone_from(&parent.id),
                    _ => {
                        run.report.action(
                            RpgPushActionKind::Skip,
                            &target.path,
                            &target.id,
                            Some(format!("its parent `{parent_path}` has no page yet")),
                        );
                        continue;
                    }
                }
            }
            if target
                .projection
                .as_ref()
                .is_some_and(|projection| opens_with_rule(&projection.markdown))
            {
                run.report.diagnostic(
                    &target.path,
                    "frontmatter-in-body",
                    "the body still starts with a `---` line after its frontmatter; rpg-engine would show it as text, so the note is not pushed (start it with something else, or write a rule as `***`)",
                );
                run.report.action(
                    RpgPushActionKind::Skip,
                    &target.path,
                    &target.id,
                    Some("its body starts with `---`".to_string()),
                );
                continue;
            }
            let mapping = run.state.pushed.get(&target.path).cloned();
            match decide(mapping.as_ref(), &target) {
                Decision::Create => run.create(&target)?,
                Decision::Replace => {
                    if mapping.as_ref().is_some_and(|mapping| mapping.created) {
                        // Tightened during this run: replace it now.
                        if let Some(entry) = run.state.pushed.get_mut(&target.path) {
                            entry.replaces = Some(entry.id.clone());
                            entry.id = new_page_id();
                            entry.created = false;
                            target.id.clone_from(&entry.id);
                        }
                    }
                    run.create(&target)?;
                }
                Decision::Update(update) => {
                    run.update(&target, &update, RpgPushActionKind::Update)?;
                    run.rename(&target)?;
                }
                Decision::Unchanged => {
                    run.report.unchanged += 1;
                    if mapping
                        .as_ref()
                        .is_some_and(|mapping| mapping.remote_edited)
                    {
                        run.report.diagnostic(
                            &target.path,
                            "remote-edited",
                            "edited in rpg-engine since the vault last pushed it; the app's version stands until the note changes",
                        );
                    }
                    if mapping
                        .as_ref()
                        .is_some_and(|mapping| mapping.files_pending)
                    {
                        let check = !run.uploads_first;
                        run.upload(&target, check)?;
                    }
                    run.rename(&target)?;
                }
                Decision::Pending => run.report.action(
                    RpgPushActionKind::Conflict,
                    &target.path,
                    &target.id,
                    Some("edited in rpg-engine; waiting to be settled in the app".to_string()),
                ),
                Decision::Skip(_, reason) => run.report.action(
                    RpgPushActionKind::Skip,
                    &target.path,
                    &target.id,
                    Some(reason.to_string()),
                ),
            }
        }
        // The second pass: links to pages made later in the run.
        let second = std::mem::take(&mut run.second_pass);
        for path in second {
            let Some(target) = targets.iter().find(|target| target.path == path) else {
                continue;
            };
            let target = target.shallow_clone();
            let update = UpdatePage {
                markdown: target
                    .projection
                    .as_ref()
                    .map(|projection| projection.markdown.clone()),
                strict: true,
                allow: allowed_codes(&target),
                ..UpdatePage::default()
            };
            run.update(&target, &update, RpgPushActionKind::Link)?;
        }
        let mut removals = removals.clone();
        removals.sort_by_key(|path| std::cmp::Reverse(path.matches('/').count()));
        for path in removals {
            run.remove(&path)?;
        }
        Ok(())
    })();
    let Run {
        mut state,
        mut report,
        ..
    } = run;
    state.cursor = Some(feed.cursor);
    save_state(paths, request.route, &state)?;
    outcome?;
    report.applied = true;
    Ok(report)
}

#[cfg(test)]
mod props_tests;
#[cfg(test)]
pub(super) mod tests;
