//! Pulling an rpg-engine wiki into a vault review folder (roadmap 15.8).
//!
//! The route follows the wiki's change feed from the cursor it stored; the
//! first run, and any run the server answers 410 `sync.resync`, lists the
//! wiki instead and follows from the listing's first cursor. The pages the
//! token reads are kept in route state, so a run fetches only pages whose
//! canonical hash changed: a title, type, audience, or parent change
//! re-renders from the stored body.
//!
//! Each page becomes a note at `<local_root>/<shelf>/<ancestors…>/<name>.md`,
//! so a page with children sits beside the folder holding them. Links by id
//! become wikilinks to the notes pulled, and the note's audience tag comes
//! from the page's computed readers. Local edits since the last pull are
//! merged by diff3; edits that overlap stop a review route before anything
//! is written, and a remote-authority route overwrites them. Remote
//! renames move the note with a link-rewriting move.

use super::inbound::{pulled_props, render_with_props, PullPropsContext};
use super::state::{
    load_state, load_text, local_hash, read_local, save_state, store_text, Mapping, RemotePage,
    RouteState,
};
use super::transform::{
    embeds_to_paths, headings_by_slug, links_to_wikilinks, only_page_type_changed, path_segment,
    render_note, take_page_type, LinkTarget,
};
use super::{
    check_capabilities, file_hash, FeedEvent, FeedResult, PageFile, PageResult, RpgDiagnostic,
    RpgEngineApi, RpgError, Shelf, WriteResult,
};
use crate::collab::moves::ConnectorMoves;
use crate::integrations::contract::{PlanAction, PlanVerb};
use crate::AppError;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use unicode_normalization::UnicodeNormalization;
use vulcan_core::interchange_props::InterchangeContext;
use vulcan_core::paths::secure_write;
use vulcan_core::VaultPaths;

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's skip_serializing_if
fn is_zero(count: &usize) -> bool {
    *count == 0
}

/// The most listing or feed requests one run makes before it gives up.
const MAX_PAGES_OF_RESULTS: usize = 10_000;

/// The folder under a route's local root that pulled files land in.
const FILES_FOLDER: &str = "_files";

/// Who wins when rpg-engine and the vault both changed a note.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RpgPullAuthority {
    /// rpg-engine's version replaces local edits that do not merge.
    Remote,
    /// Overlapping edits stop the run before anything is written.
    Review,
}

/// What happens to a pulled note whose page is gone or out of view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RpgMissingPolicy {
    /// Keep the note and forget the mapping.
    Retain,
    /// Move an unedited note under this vault folder.
    Archive(String),
}

/// One pull of one route.
#[derive(Debug, Clone)]
pub struct RpgPullRequest<'a> {
    /// The route, which names the state.
    pub route: &'a str,
    /// The normalized base URL the state is bound to.
    pub base_url: &'a str,
    pub wiki: &'a str,
    /// The vault folder notes land in.
    pub local_root: &'a str,
    /// Page ids left out, each with the pages below it.
    pub excluded: &'a [String],
    pub authority: RpgPullAuthority,
    pub missing: RpgMissingPolicy,
    /// The most pages a route pulls.
    pub max_pages: usize,
    /// The most Markdown bytes one run fetches.
    pub max_content_bytes: u64,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RpgPullActionKind {
    /// A new page is written as a note.
    Create,
    /// A remote change replaces an unedited note.
    Update,
    /// A remote change merged cleanly with local edits.
    Merge,
    /// The note already matches; only the mapping is recorded.
    Adopt,
    /// A remote rename or move is followed locally.
    Move,
    /// Both sides changed and the edits overlap, or a file is in the way;
    /// nothing is written for it.
    Conflict,
    /// Under remote authority, a conflicting note is replaced.
    Overwrite,
    /// The page is gone or out of view; the note stays.
    Retain,
    /// The page is gone; the unedited note moves to the archive.
    Archive,
    /// The page was detached from the route's integration; the note stays
    /// and the page is never pulled again.
    Detach,
    /// A file a page names is written into the route's `_files` folder.
    File,
}

/// One planned or applied change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RpgPullAction {
    pub kind: RpgPullActionKind,
    /// The page's id.
    pub page: String,
    pub local_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_local_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl PlanAction for RpgPullAction {
    fn verb(&self) -> PlanVerb {
        match self.kind {
            RpgPullActionKind::Create | RpgPullActionKind::File => PlanVerb::Create,
            RpgPullActionKind::Update => PlanVerb::Update,
            RpgPullActionKind::Merge => PlanVerb::Merge,
            RpgPullActionKind::Adopt => PlanVerb::Adopt,
            RpgPullActionKind::Move => PlanVerb::Move,
            RpgPullActionKind::Conflict => PlanVerb::Conflict,
            RpgPullActionKind::Overwrite => PlanVerb::Overwrite,
            RpgPullActionKind::Retain | RpgPullActionKind::Detach => PlanVerb::Retain,
            RpgPullActionKind::Archive => PlanVerb::Archive,
        }
    }

    fn local_path(&self) -> Option<&str> {
        Some(&self.local_path)
    }
}

/// What a pull planned or did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RpgPullReport {
    pub route: String,
    pub base_url: String,
    pub wiki: String,
    /// The integration the token belongs to.
    pub integration: String,
    pub dry_run: bool,
    /// Whether the vault and the route state were changed.
    pub applied: bool,
    /// Whether the wiki was listed (first run or 410) instead of followed.
    pub relisted: bool,
    /// Feed events read.
    pub events: usize,
    /// Of those, events the route's own integration caused.
    pub echoes: usize,
    /// Of those, updates the server made with no one editing (links shown
    /// or cut, a replace's redirects); pulled like any update.
    pub caused: usize,
    /// Pages fetched with their body.
    pub fetched: usize,
    /// Pages the route pulls.
    pub remote_pages: usize,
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
    pub detached: usize,
    /// Files written into the vault.
    #[serde(default)]
    pub files: usize,
    /// `$unresolved` placeholders left out of pulled notes: counted here
    /// and nowhere else, so a note never shows that a reference was there.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub hidden_references: usize,
    /// Note names reported back for pages the app leads (RFC 0001 §4.3).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub note_names: usize,
    pub actions: Vec<RpgPullAction>,
    pub diagnostics: Vec<RpgDiagnostic>,
    /// Editors who have a note the pull moves open in the web app, by the
    /// note's path; they follow it.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub live_editors: BTreeMap<String, usize>,
}

impl RpgPullReport {
    /// The vault paths a live run wrote, moved, or archived.
    #[must_use]
    pub fn changed_paths(&self) -> Vec<String> {
        let mut changed = BTreeSet::new();
        for action in &self.actions {
            match action.kind {
                RpgPullActionKind::Create
                | RpgPullActionKind::Update
                | RpgPullActionKind::Merge
                | RpgPullActionKind::Overwrite
                | RpgPullActionKind::File => {
                    changed.insert(action.local_path.clone());
                }
                RpgPullActionKind::Move | RpgPullActionKind::Archive => {
                    changed.insert(action.local_path.clone());
                    changed.extend(action.from_local_path.clone());
                }
                RpgPullActionKind::Adopt
                | RpgPullActionKind::Conflict
                | RpgPullActionKind::Retain
                | RpgPullActionKind::Detach => {}
            }
        }
        changed.into_iter().collect()
    }

    /// How many notes and files the run writes, moves, or archives.
    #[must_use]
    pub fn changes(&self) -> usize {
        self.created
            + self.updated
            + self.merged
            + self.moved
            + self.overwritten
            + self.archived
            + self.files
    }
}

/// The wiki's pages after following the feed or listing it.
struct Synced {
    remote: BTreeMap<String, RemotePage>,
    cursor: String,
    relisted: bool,
    events: usize,
    echoes: usize,
    detached: BTreeSet<String>,
    /// Pages a replace retired, with the pages that replaced them.
    replaced: BTreeMap<String, String>,
    /// Updates the server made with no one editing (events with a cause).
    caused: usize,
}

fn list_wiki(
    api: &dyn RpgEngineApi,
    wiki: &str,
    limit: u32,
) -> Result<(BTreeMap<String, RemotePage>, String), AppError> {
    let mut remote = BTreeMap::new();
    let mut cursor = None;
    let mut after: Option<String> = None;
    for _ in 0..MAX_PAGES_OF_RESULTS {
        let listing = api.list_pages(wiki, after.as_deref(), limit)?;
        // The first page's cursor predates everything listed, so changes
        // made during the listing are replayed from the feed.
        cursor.get_or_insert(listing.cursor);
        for entry in &listing.pages {
            remote.insert(entry.id.clone(), RemotePage::from(entry));
        }
        match listing.next {
            Some(next) => after = Some(next),
            None => {
                return Ok((remote, cursor.unwrap_or_default()));
            }
        }
    }
    Err(RpgError::Protocol("rpg-engine's listing did not end".to_string()).into())
}

/// Applies one feed event to the known pages. Returns whether the page was
/// detached from an integration.
fn apply_event(remote: &mut BTreeMap<String, RemotePage>, event: &FeedEvent) -> bool {
    let set_revision = |page: &mut RemotePage, event: &FeedEvent| {
        if let Some(rev) = &event.rev {
            page.rev.clone_from(rev);
        }
        if let Some(hash) = &event.hash {
            page.hash.clone_from(hash);
        }
    };
    match event.kind.as_str() {
        "create" | "restore" | "added" | "update" | "audience" if event.entry.is_some() => {
            if let Some(entry) = &event.entry {
                remote.insert(event.page.clone(), RemotePage::from(entry));
            }
        }
        "update" | "mode" => {
            if let Some(page) = remote.get_mut(&event.page) {
                set_revision(page, event);
            }
        }
        "audience" => {
            if let Some(page) = remote.get_mut(&event.page) {
                if let Some(audience) = &event.audience {
                    page.audience.clone_from(audience);
                }
                if let Some(readers) = &event.readers {
                    page.readers.clone_from(readers);
                }
                set_revision(page, event);
            }
        }
        "move" => {
            if let Some(page) = remote.get_mut(&event.page) {
                if let Some(parent) = &event.parent {
                    page.parent.clone_from(parent);
                }
                page.shelf.clone_from(&event.shelf);
                set_revision(page, event);
            }
        }
        "detach" => {
            if let Some(page) = remote.get_mut(&event.page) {
                set_revision(page, event);
            }
            return true;
        }
        "delete" | "removed" => {
            remote.remove(&event.page);
        }
        // `conflict` and `settled` concern pushes; anything newer is
        // ignored until the connector learns it.
        _ => {}
    }
    false
}

fn sync_pages(
    api: &dyn RpgEngineApi,
    request: &RpgPullRequest<'_>,
    state: &RouteState,
    integration: &str,
    list_limit: u32,
    feed_limit: u32,
) -> Result<Synced, AppError> {
    let mut synced = Synced {
        remote: state.remote.clone(),
        cursor: String::new(),
        relisted: false,
        events: 0,
        echoes: 0,
        detached: BTreeSet::new(),
        replaced: BTreeMap::new(),
        caused: 0,
    };
    if let Some(start) = &state.cursor {
        let mut cursor = start.clone();
        let mut followed = false;
        for _ in 0..MAX_PAGES_OF_RESULTS {
            match api.changes(request.wiki, &cursor, feed_limit)? {
                FeedResult::Resync => break,
                FeedResult::Events(page) => {
                    for event in &page.events {
                        synced.events += 1;
                        if event.by.as_ref().and_then(|by| by.integration.as_deref())
                            == Some(integration)
                        {
                            synced.echoes += 1;
                        }
                        if event.cause.is_some() {
                            synced.caused += 1;
                        }
                        if let (Some(new), "delete" | "removed") =
                            (&event.replaced_by, event.kind.as_str())
                        {
                            synced.replaced.insert(event.page.clone(), new.clone());
                        }
                        if apply_event(&mut synced.remote, event) {
                            synced.detached.insert(event.page.clone());
                        }
                    }
                    cursor = page.cursor;
                    if !page.more {
                        followed = true;
                        break;
                    }
                }
            }
        }
        if followed {
            synced.cursor = cursor;
            return Ok(synced);
        }
    }
    let (remote, cursor) = list_wiki(api, request.wiki, list_limit)?;
    synced.remote = remote;
    synced.cursor = cursor;
    synced.relisted = true;
    Ok(synced)
}

/// A change the apply phase makes.
enum Planned {
    Write {
        id: String,
        local_path: String,
        bytes: Vec<u8>,
        /// The page's canonical Markdown and the note it renders to.
        body: String,
        rendered: String,
        rev: String,
        hash: String,
        /// v2 props: as pulled, their short hash, and what the note left
        /// out.
        props: Option<String>,
        props_hash: Option<String>,
        withheld: BTreeMap<String, String>,
        /// What the note must still be when the change applies; `None`
        /// when it must not exist, and not checked after a move.
        expected_local: Option<String>,
        after_move: bool,
    },
    Move {
        from: String,
        to: String,
        expected_local: String,
    },
    Archive {
        id: String,
        from: String,
        to: String,
        expected_local: String,
    },
    Forget {
        id: String,
    },
    Refresh {
        id: String,
        rev: String,
        hash: String,
        props: Option<String>,
        props_hash: Option<String>,
        withheld: BTreeMap<String, String>,
    },
    /// A file a page names: written when `bytes` holds them, else already
    /// in place and only recorded.
    File {
        hash: String,
        path: String,
        bytes: Option<Vec<u8>>,
    },
}

struct Plan {
    report: RpgPullReport,
    changes: Vec<Planned>,
    state: RouteState,
    synced: Synced,
    /// Whether the token may report note names back: a writing GM token
    /// with v2 `properties` (the readers' route is never served them).
    report_names: bool,
}

/// What pulled props resolve references against: the collection's typed
/// notes (in a worldbuilding vault) and the pages this route pulls, by
/// entity id and page id; and the tag prefixes a push lets through.
fn pull_names(
    paths: &VaultPaths,
    synced: &Synced,
    local_paths: &BTreeMap<String, String>,
    props_of: &BTreeMap<String, String>,
) -> Result<(InterchangeContext, Vec<String>), AppError> {
    let mut names = InterchangeContext::new();
    let mut public = vec!["audience/".to_string()];
    if props_of.is_empty() {
        return Ok((names, public));
    }
    if crate::worldbuilding::is_worldbuilding_vault(paths) {
        if let Ok(pack) = vulcan_core::worldbuilding::check::WbPack::load(paths.vault_root()) {
            for prefix in pack.public_tags {
                if !public.contains(&prefix) {
                    public.push(prefix);
                }
            }
        }
        let (_, _, records, _) = crate::mdbase::load_worldbuilding_inputs(paths, None)?;
        for record in &records.records {
            let field = |key: &str| {
                record
                    .frontmatter
                    .get(key)
                    .and_then(serde_json::Value::as_str)
            };
            if let (Some(_), Some(id)) = (field("type"), field("id")) {
                names.add_note(stem_of(&record.path), id);
            }
        }
    }
    // The route's own notes name what it pulls, over notes elsewhere.
    for (id, path) in local_paths {
        match synced
            .remote
            .get(id)
            .and_then(|remote| remote.entity_id.as_deref())
        {
            Some(entity) => names.add_note(stem_of(path), entity),
            None => names.add_page(stem_of(path), id.clone()),
        }
    }
    Ok((names, public))
}

fn collision_key(path: &str) -> String {
    path.nfc().collect::<String>().to_lowercase()
}

/// `<stem>-<hash of the id>.md`, stable for the page.
fn collision_path(path: &str, id: &str) -> String {
    let suffix = &local_hash(id.as_bytes())[..8];
    let stem = path.strip_suffix(".md").unwrap_or(path);
    format!("{stem}-{suffix}.md")
}

/// The note path for a page from its shelf and the names of it and its
/// ancestors, and whether its whole chain was known. A page's name is its
/// `note_name` (v2 `properties`, the GMs' route only) where it has one, so a
/// pulled note keeps the name links reach it by; else its title.
fn page_path(
    id: &str,
    remote: &BTreeMap<String, RemotePage>,
    shelves: &BTreeMap<String, &Shelf>,
    local_root: &str,
) -> (String, bool) {
    let mut segments = Vec::new();
    let mut current = id;
    let mut known = false;
    for _ in 0..64 {
        let Some(page) = remote.get(current) else {
            break;
        };
        segments.push(path_segment(
            page.note_name.as_deref().unwrap_or(&page.title),
        ));
        if let Some(shelf) = shelves.get(&page.parent) {
            segments.push(path_segment(&shelf.title));
            known = true;
            break;
        }
        if page.parent == id || !remote.contains_key(&page.parent) {
            break;
        }
        current = &page.parent;
    }
    segments.reverse();
    let root = local_root.trim_matches('/');
    let relative = segments.join("/");
    let path = if root.is_empty() {
        format!("{relative}.md")
    } else {
        format!("{root}/{relative}.md")
    };
    (path, known)
}

fn is_excluded(id: &str, remote: &BTreeMap<String, RemotePage>, excluded: &BTreeSet<&str>) -> bool {
    let mut current = id;
    for _ in 0..64 {
        if excluded.contains(current) {
            return true;
        }
        match remote.get(current) {
            Some(page) if page.parent != current => current = &page.parent,
            _ => return false,
        }
    }
    false
}

/// The vault file name for a pulled file: its name with the characters
/// file systems or wikilinks reject replaced, or its hash when it has none.
fn file_name(file: &PageFile) -> String {
    let name = path_segment(&file.name);
    if name.trim_matches(['_', '.']).is_empty() {
        let hex = file.hash.strip_prefix("blake3:").unwrap_or(&file.hash);
        hex.chars().take(16).collect()
    } else {
        name
    }
}

/// `<stem>-<8 hex of the hash>.<extension>`, stable for the file.
fn suffixed_file_path(path: &str, hash: &str) -> String {
    let hex = hash.strip_prefix("blake3:").unwrap_or(hash);
    let suffix = hex.get(..8).unwrap_or(hex);
    let (directory, name) = path.rsplit_once('/').unwrap_or(("", path));
    let named = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => format!("{stem}-{suffix}.{extension}"),
        _ => format!("{name}-{suffix}"),
    };
    if directory.is_empty() {
        named
    } else {
        format!("{directory}/{named}")
    }
}

fn stem_of(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".md").unwrap_or(name)
}

#[allow(clippy::too_many_lines)]
fn plan_pull(
    paths: &VaultPaths,
    api: &dyn RpgEngineApi,
    request: &RpgPullRequest<'_>,
) -> Result<Plan, AppError> {
    let capabilities = api.capabilities()?;
    check_capabilities(&capabilities, request.wiki)?;
    let integration = capabilities
        .token
        .as_ref()
        .map_or_else(String::new, |token| token.integration.clone());
    let mut state = load_state(paths, request.route)?
        .unwrap_or_else(|| super::state::RouteState::new(request.base_url, request.wiki));
    if (state.base_url != request.base_url || state.wiki != request.wiki) && !state.pages.is_empty()
    {
        return Err(AppError::operation_with_code(
            "route_state_invalid",
            format!(
                "route `{}` was pulled from wiki `{}` at {}, not wiki `{}` at {}; remove its state to bind it to the new wiki",
                request.route, state.wiki, state.base_url, request.wiki, request.base_url
            ),
        ));
    }
    // A cursor of another API version means nothing to this one: list the
    // wiki again (pulls compare bodies by hash, which both versions share).
    if state.api_version() != capabilities.version {
        state.cursor = None;
    }
    state.set_api_version(capabilities.version);
    let wiki = api.wiki(request.wiki)?;
    let shelves = wiki
        .shelves
        .iter()
        .map(|shelf| (shelf.id.clone(), shelf))
        .collect::<BTreeMap<_, _>>();
    let list_limit = capabilities.limits.list_max.unwrap_or(200).clamp(1, 500);
    let feed_limit = capabilities.limits.feed_max.unwrap_or(500).clamp(1, 1000);
    let mut synced = sync_pages(api, request, &state, &integration, list_limit, feed_limit)?;
    // A page replaced under a new id (made visible to more readers) keeps
    // its note: the mapping follows the new id, and the new body is merged
    // into the note as any update is.
    for (old, new) in &synced.replaced {
        if state.pages.contains_key(new) || !synced.remote.contains_key(new) {
            continue;
        }
        if let Some(mapping) = state.pages.remove(old) {
            state.pages.insert(new.clone(), mapping);
        }
    }

    let mut report = RpgPullReport {
        route: request.route.to_string(),
        base_url: request.base_url.to_string(),
        wiki: request.wiki.to_string(),
        integration: integration.clone(),
        dry_run: request.dry_run,
        applied: false,
        hidden_references: 0,
        note_names: 0,
        relisted: synced.relisted,
        events: synced.events,
        echoes: synced.echoes,
        caused: synced.caused,
        fetched: 0,
        remote_pages: 0,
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
        detached: 0,
        files: 0,
        actions: Vec::new(),
        diagnostics: Vec::new(),
        live_editors: BTreeMap::new(),
    };

    let excluded = request
        .excluded
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let detached = state
        .detached
        .iter()
        .chain(&synced.detached)
        .cloned()
        .collect::<BTreeSet<_>>();
    let selected = synced
        .remote
        .keys()
        .filter(|id| {
            !shelves.contains_key(*id)
                && !detached.contains(*id)
                && !is_excluded(id, &synced.remote, &excluded)
        })
        .cloned()
        .collect::<Vec<_>>();
    if selected.len() > request.max_pages {
        return Err(AppError::operation_with_code(
            "remote_too_large",
            format!(
                "the rpg-engine wiki holds {} pages for this route, more than its limit of {}",
                selected.len(),
                request.max_pages
            ),
        ));
    }
    report.remote_pages = selected.len();

    // Paths: mapped pages keep theirs when it still fits; new ones that
    // would collide on a case-insensitive or normalizing file system get a
    // suffix.
    let mut wanted = BTreeMap::new();
    for id in &selected {
        let (path, known) = page_path(id, &synced.remote, &shelves, request.local_root);
        if !known {
            report.diagnostics.push(RpgDiagnostic {
                page: id.clone(),
                kind: "parent-unknown".to_string(),
                message: format!(
                    "its parent is not a shelf or page this route reads; pulled as `{path}`"
                ),
            });
        }
        wanted.insert(id.clone(), path);
    }
    let mut claimed = BTreeSet::new();
    let mut local_paths = BTreeMap::new();
    let mapped_first = selected
        .iter()
        .filter(|id| {
            state
                .pages
                .get(*id)
                .is_some_and(|mapping| mapping.local_path == wanted[*id])
        })
        .chain(selected.iter().filter(|id| {
            state
                .pages
                .get(*id)
                .is_none_or(|mapping| mapping.local_path != wanted[*id])
        }));
    for id in mapped_first {
        let mut path = wanted[id].clone();
        if !claimed.insert(collision_key(&path)) {
            path = collision_path(&path, id);
            claimed.insert(collision_key(&path));
            report.diagnostics.push(RpgDiagnostic {
                page: id.clone(),
                kind: "path-collision".to_string(),
                message: format!("another page claims the same note name; pulled as `{path}`"),
            });
        }
        local_paths.insert(id.clone(), path);
    }

    // Bodies: stored when the canonical hash is unchanged, else fetched.
    let mut bodies = BTreeMap::new();
    let mut props_of = BTreeMap::<String, String>::new();
    let mut unavailable = BTreeSet::new();
    let mut fetched_bytes = 0_u64;
    for id in &selected {
        let remote = &synced.remote[id];
        // State from before file pulls lacks a page's file list; such a
        // page is fetched once to learn it.
        let lacks_files = remote.files > 0 && remote.file_refs.is_empty();
        let stored = match state.pages.get(id) {
            Some(mapping)
                if mapping.hash == remote.hash
                    && mapping.props_hash == remote.props_hash
                    && !lacks_files =>
            {
                let props = match &mapping.props {
                    Some(key) => load_text(paths, request.route, key)?.map(Some),
                    None => Some(None),
                };
                load_text(paths, request.route, &mapping.body)?.zip(props)
            }
            _ => None,
        };
        if let Some((body, props)) = stored {
            bodies.insert(id.clone(), body);
            if let Some(props) = props {
                props_of.insert(id.clone(), props);
            }
            continue;
        }
        match api.page(request.wiki, id)? {
            PageResult::Found(page) => {
                report.fetched += 1;
                fetched_bytes = fetched_bytes.saturating_add(page.markdown.len() as u64);
                if fetched_bytes > request.max_content_bytes {
                    return Err(RpgError::TooLarge {
                        limit: request.max_content_bytes,
                    }
                    .into());
                }
                // The page as fetched is newer than the feed's view of it.
                synced
                    .remote
                    .insert(id.clone(), RemotePage::from(&page.entry));
                bodies.insert(id.clone(), page.markdown);
                if let Some(props) = page.props {
                    props_of.insert(id.clone(), props);
                }
            }
            PageResult::Missing | PageResult::Replaced { .. } => {
                // Gone since the feed was read; the next run's feed says so.
                unavailable.insert(id.clone());
                report.diagnostics.push(RpgDiagnostic {
                    page: id.clone(),
                    kind: "page-unavailable".to_string(),
                    message: "the page could not be read; left as it is until the next run"
                        .to_string(),
                });
            }
        }
    }

    let targets = bodies
        .iter()
        .map(|(id, body)| {
            (
                id.clone(),
                LinkTarget {
                    path: local_paths[id].clone(),
                    headings: headings_by_slug(body),
                },
            )
        })
        .collect::<BTreeMap<_, _>>();

    let (names, public) = pull_names(paths, &synced, &local_paths, &props_of)?;
    let mut changes = Vec::new();
    let page_files = plan_files(
        paths,
        api,
        request,
        &state,
        &selected,
        &bodies,
        &synced,
        &mut report,
        &mut changes,
    )?;
    for id in &selected {
        let Some(body) = bodies.get(id) else {
            continue;
        };
        let remote = &synced.remote[id];
        let target_path = local_paths[id].clone();
        let (linked, kept) = links_to_wikilinks(body, &targets);
        let linked = match page_files.get(id) {
            Some(files) => embeds_to_paths(&linked, files),
            None => linked,
        };
        if !kept.is_empty() {
            report.diagnostics.push(RpgDiagnostic {
                page: id.clone(),
                kind: "link-kept".to_string(),
                message: format!(
                    "{} link(s) to pages this route does not pull stay as `rpg:page:` links",
                    kept.len()
                ),
            });
        }
        if remote.readers != "all" && remote.readers != "restricted" {
            report.diagnostics.push(RpgDiagnostic {
                page: id.clone(),
                kind: "restricted-readers".to_string(),
                message: "named members read the page; it is tagged `audience/gm`".to_string(),
            });
        }
        let props = props_of.get(id);
        let mut withheld = BTreeMap::new();
        let rendered = match props {
            Some(props) => {
                let local = read_local(paths, &target_path)?
                    .and_then(|bytes| String::from_utf8(bytes).ok());
                match pulled_props(
                    props,
                    &PullPropsContext {
                        names: &names,
                        public: &public,
                        readers: &remote.readers,
                        title: &remote.title,
                        stem: stem_of(&target_path),
                        body: &linked,
                        local: local.as_deref(),
                    },
                ) {
                    Ok(pulled) => {
                        report.hidden_references += pulled.hidden;
                        for (kind, message) in pulled.diagnostics {
                            report.diagnostics.push(RpgDiagnostic {
                                page: id.clone(),
                                kind,
                                message,
                            });
                        }
                        withheld = pulled.withheld;
                        render_with_props(&pulled.yaml, &linked)
                    }
                    Err(message) => {
                        report.diagnostics.push(RpgDiagnostic {
                            page: id.clone(),
                            kind: "props-unreadable".to_string(),
                            message: format!(
                                "{message}; the note carries the page's metadata instead"
                            ),
                        });
                        render_note(
                            &remote.title,
                            stem_of(&target_path),
                            &remote.page_type,
                            &remote.readers,
                            &linked,
                        )
                    }
                }
            }
            None => render_note(
                &remote.title,
                stem_of(&target_path),
                &remote.page_type,
                &remote.readers,
                &linked,
            ),
        };
        let props = props.cloned();
        let mapping = state.pages.get(id);
        let base_text = match mapping {
            Some(mapping) => load_text(paths, request.route, &mapping.base)?,
            None => None,
        };
        let refresh = || Planned::Refresh {
            id: id.clone(),
            rev: remote.rev.clone(),
            hash: remote.hash.clone(),
            props: props.clone(),
            props_hash: remote.props_hash.clone(),
            withheld: withheld.clone(),
        };
        if mapping.is_some_and(|mapping| mapping.local_path == target_path)
            && base_text.as_deref() == Some(rendered.as_str())
        {
            report.unchanged += 1;
            changes.push(refresh());
            continue;
        }
        let action =
            |kind, local_path: &str, from: Option<String>, reason: Option<&str>| RpgPullAction {
                kind,
                page: id.clone(),
                local_path: local_path.to_string(),
                from_local_path: from,
                reason: reason.map(ToString::to_string),
            };

        // A remote rename or move: the note follows when nothing is in
        // the way.
        let mut moved_from = None;
        let mut local = read_local(paths, &target_path)?;
        if let Some(mapping) = mapping.filter(|mapping| mapping.local_path != target_path) {
            let old = read_local(paths, &mapping.local_path)?;
            match (&old, &local) {
                (Some(old_bytes), None) => {
                    report.moved += 1;
                    report.actions.push(action(
                        RpgPullActionKind::Move,
                        &target_path,
                        Some(mapping.local_path.clone()),
                        Some("renamed or moved in rpg-engine"),
                    ));
                    changes.push(Planned::Move {
                        from: mapping.local_path.clone(),
                        to: target_path.clone(),
                        expected_local: local_hash(old_bytes),
                    });
                    moved_from = Some(mapping.local_path.clone());
                    local = old;
                }
                (None, _) => {}
                (Some(_), Some(_)) => {
                    report.conflicts += 1;
                    report.actions.push(action(
                        RpgPullActionKind::Conflict,
                        &target_path,
                        Some(mapping.local_path.clone()),
                        Some("renamed or moved in rpg-engine, but a file is in the way"),
                    ));
                    continue;
                }
            }
        }
        // A new type alone brings nothing back to a note deleted here: it
        // stays deleted, as it does while the page is unchanged.
        if local.is_none()
            && props.is_none()
            && mapping.is_some_and(|mapping| mapping.local_path == target_path)
            && base_text
                .as_deref()
                .is_some_and(|base| only_page_type_changed(base, &rendered))
        {
            report.unchanged += 1;
            changes.push(refresh());
            continue;
        }
        let local_digest = local.as_deref().map(local_hash);
        let write = |bytes: Vec<u8>| Planned::Write {
            id: id.clone(),
            local_path: target_path.clone(),
            bytes,
            body: body.clone(),
            rendered: rendered.clone(),
            rev: remote.rev.clone(),
            hash: remote.hash.clone(),
            props: props.clone(),
            props_hash: remote.props_hash.clone(),
            withheld: withheld.clone(),
            expected_local: local_digest.clone(),
            after_move: moved_from.is_some(),
        };
        if local.as_deref() == Some(rendered.as_bytes()) {
            if mapping.is_none() {
                report.adopted += 1;
                report
                    .actions
                    .push(action(RpgPullActionKind::Adopt, &target_path, None, None));
            }
            changes.push(write(rendered.clone().into_bytes()));
            continue;
        }
        let (kind, reason, bytes): (RpgPullActionKind, Option<&str>, Option<Vec<u8>>) =
            match (mapping, &local) {
                (None, None) => (
                    RpgPullActionKind::Create,
                    None,
                    Some(rendered.clone().into_bytes()),
                ),
                (Some(_), None) => (
                    RpgPullActionKind::Conflict,
                    Some("deleted locally but changed in rpg-engine"),
                    None,
                ),
                (None, Some(_)) => (
                    RpgPullActionKind::Conflict,
                    Some("a local file the route does not manage is in the way"),
                    None,
                ),
                (Some(mapping), Some(_)) if mapping.unedited(local_digest.as_deref()) => (
                    RpgPullActionKind::Update,
                    None,
                    Some(rendered.clone().into_bytes()),
                ),
                (Some(_), Some(local_bytes)) => {
                    match (&base_text, std::str::from_utf8(local_bytes)) {
                        (Some(base), Ok(local_text)) => {
                            // A page's props carry their own `kind`.
                            let retyped = props
                                .is_none()
                                .then(|| take_page_type(local_text, base, &rendered))
                                .flatten();
                            let (local_text, base) = retyped
                                .as_ref()
                                .map_or((local_text, base.as_str()), |(local, base)| {
                                    (local.as_str(), base.as_str())
                                });
                            let merge = crate::text_merge::three_way_merge(
                                local_text,
                                base,
                                &rendered,
                                &format!("RPG-ENGINE {id}"),
                            )?;
                            if merge.has_conflicts {
                                (
                                    RpgPullActionKind::Conflict,
                                    Some("local and remote edits overlap"),
                                    None,
                                )
                            } else {
                                (
                                    RpgPullActionKind::Merge,
                                    None,
                                    Some(merge.content.into_bytes()),
                                )
                            }
                        }
                        _ => (
                            RpgPullActionKind::Conflict,
                            Some("changed on both sides and cannot be merged"),
                            None,
                        ),
                    }
                }
            };
        match (kind, bytes) {
            (RpgPullActionKind::Conflict, _) if request.authority == RpgPullAuthority::Remote => {
                report.overwritten += 1;
                report.actions.push(action(
                    RpgPullActionKind::Overwrite,
                    &target_path,
                    None,
                    reason,
                ));
                changes.push(write(rendered.clone().into_bytes()));
            }
            (RpgPullActionKind::Conflict, _) => {
                report.conflicts += 1;
                report.actions.push(action(
                    RpgPullActionKind::Conflict,
                    &target_path,
                    None,
                    reason,
                ));
            }
            (kind, Some(bytes)) => {
                match kind {
                    RpgPullActionKind::Create => report.created += 1,
                    RpgPullActionKind::Merge => report.merged += 1,
                    _ => report.updated += 1,
                }
                report
                    .actions
                    .push(action(kind, &target_path, None, reason));
                changes.push(write(bytes));
            }
            (_, None) => unreachable!("only conflicts carry no bytes"),
        }
    }

    // Mapped pages that are gone, out of view, excluded, or detached.
    let selected_set = selected.iter().collect::<BTreeSet<_>>();
    for (id, mapping) in &state.pages {
        if selected_set.contains(id) || unavailable.contains(id) {
            continue;
        }
        let local = read_local(paths, &mapping.local_path)?;
        let unedited = mapping.unedited(local.as_deref().map(local_hash).as_deref());
        let action = |kind, local_path: String, from: Option<String>, reason: &str| RpgPullAction {
            kind,
            page: id.clone(),
            local_path,
            from_local_path: from,
            reason: Some(reason.to_string()),
        };
        if detached.contains(id) {
            report.detached += 1;
            report.actions.push(action(
                RpgPullActionKind::Detach,
                mapping.local_path.clone(),
                None,
                "detached from the route's integration in rpg-engine; the note stays",
            ));
            changes.push(Planned::Forget { id: id.clone() });
            continue;
        }
        match (&request.missing, unedited) {
            (RpgMissingPolicy::Archive(directory), true) => {
                let relative = mapping
                    .local_path
                    .strip_prefix(request.local_root.trim_matches('/'))
                    .map_or(mapping.local_path.as_str(), |rest| {
                        rest.trim_start_matches('/')
                    });
                let to = format!("{}/{relative}", directory.trim_matches('/'));
                report.archived += 1;
                report.actions.push(action(
                    RpgPullActionKind::Archive,
                    to.clone(),
                    Some(mapping.local_path.clone()),
                    "gone from rpg-engine or out of the token's view",
                ));
                changes.push(Planned::Archive {
                    id: id.clone(),
                    from: mapping.local_path.clone(),
                    to,
                    expected_local: mapping.local_hash.clone(),
                });
            }
            (_, unedited) => {
                report.retained += 1;
                report.actions.push(action(
                    RpgPullActionKind::Retain,
                    mapping.local_path.clone(),
                    None,
                    if unedited || local.is_none() {
                        "gone from rpg-engine or out of the token's view; the note stays"
                    } else {
                        "gone from rpg-engine or out of the token's view but edited locally; the note stays"
                    },
                ));
                changes.push(Planned::Forget { id: id.clone() });
            }
        }
    }
    state.integration = Some(integration);
    report.live_editors = crate::collab::moves::live_editors_of(
        paths,
        report
            .actions
            .iter()
            .filter_map(|action| action.from_local_path.as_deref()),
    );
    let report_names = capabilities.version == super::API_VERSION_2
        && capabilities
            .features
            .iter()
            .any(|feature| feature == super::FEATURE_PROPERTIES)
        && capabilities
            .token
            .as_ref()
            .is_some_and(|token| token.write && token.class.as_deref() == Some("gm"));
    Ok(Plan {
        report,
        changes,
        state,
        synced,
        report_names,
    })
}

/// Plans the files the selected pages name, each written once by hash into
/// `<local_root>/_files/`, and returns per page the file names its embeds
/// use with the vault paths they point at. A file in place with the right
/// bytes is only recorded; one changed locally, or an unmanaged file in the
/// way of both its name and its suffixed name, is left alone. Bytes are
/// fetched only by live runs; files rpg-engine has no bytes for yet are
/// fetched by a later run.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn plan_files(
    paths: &VaultPaths,
    api: &dyn RpgEngineApi,
    request: &RpgPullRequest<'_>,
    state: &RouteState,
    selected: &[String],
    bodies: &BTreeMap<String, String>,
    synced: &Synced,
    report: &mut RpgPullReport,
    changes: &mut Vec<Planned>,
) -> Result<BTreeMap<String, BTreeMap<String, String>>, AppError> {
    let root = request.local_root.trim_matches('/');
    let folder = if root.is_empty() {
        FILES_FOLDER.to_string()
    } else {
        format!("{root}/{FILES_FOLDER}")
    };
    // Who holds each file name, case-insensitively and after NFC.
    let mut claims = state
        .files
        .iter()
        .map(|(hash, path)| (collision_key(path), hash.clone()))
        .collect::<BTreeMap<_, _>>();
    let mut placed: BTreeMap<String, String> = BTreeMap::new();
    let mut per_page = BTreeMap::new();
    for id in selected {
        if !bodies.contains_key(id) {
            continue;
        }
        let mut names = BTreeMap::new();
        for file in &synced.remote[id].file_refs {
            let mut diagnostic = |kind: &str, message: String| {
                report.diagnostics.push(RpgDiagnostic {
                    page: id.clone(),
                    kind: kind.to_string(),
                    message,
                });
            };
            if !super::is_file_hash(&file.hash) {
                diagnostic(
                    "file-invalid",
                    format!("`{}` names no BLAKE3 hash; not pulled", file.name),
                );
                continue;
            }
            if let Some(path) = placed.get(&file.hash) {
                names.insert(file.name.clone(), path.clone());
                continue;
            }
            let recorded = state.files.get(&file.hash).cloned();
            let path = if let Some(path) = recorded.clone() {
                path
            } else {
                let free = |candidate: &str| -> Result<bool, AppError> {
                    if claims
                        .get(&collision_key(candidate))
                        .is_some_and(|holder| holder != &file.hash)
                    {
                        return Ok(false);
                    }
                    Ok(read_local(paths, candidate)?
                        .is_none_or(|bytes| file_hash(&bytes) == file.hash))
                };
                let plain = format!("{folder}/{}", file_name(file));
                if free(&plain)? {
                    plain
                } else {
                    let suffixed = suffixed_file_path(&plain, &file.hash);
                    if !free(&suffixed)? {
                        diagnostic(
                            "file-conflict",
                            format!(
                                "`{plain}` and `{suffixed}` hold other files; `{}` is not pulled",
                                file.name
                            ),
                        );
                        continue;
                    }
                    suffixed
                }
            };
            claims.insert(collision_key(&path), file.hash.clone());
            placed.insert(file.hash.clone(), path.clone());
            names.insert(file.name.clone(), path.clone());
            match read_local(paths, &path)? {
                Some(bytes) if file_hash(&bytes) == file.hash => {
                    if recorded.is_none() {
                        changes.push(Planned::File {
                            hash: file.hash.clone(),
                            path,
                            bytes: None,
                        });
                    }
                }
                Some(_) => diagnostic(
                    "file-edited",
                    format!("`{path}` was changed in the vault; left as it is"),
                ),
                None if file.size > request.max_content_bytes => diagnostic(
                    "file-too-large",
                    format!(
                        "`{}` is {} bytes, more than the route's {}; not pulled",
                        file.name, file.size, request.max_content_bytes
                    ),
                ),
                None => {
                    let bytes = if request.dry_run {
                        None
                    } else if let Some(bytes) = api.get_file(request.wiki, id, &file.hash)? {
                        Some(bytes)
                    } else {
                        diagnostic(
                            "file-missing",
                            format!(
                                "rpg-engine has no bytes for `{}` yet; pulled by a later run",
                                file.name
                            ),
                        );
                        continue;
                    };
                    if let Some(bytes) = &bytes {
                        if file_hash(bytes) != file.hash {
                            return Err(RpgError::Protocol(format!(
                                "rpg-engine answered `{}` with other bytes",
                                file.hash
                            ))
                            .into());
                        }
                        if bytes.len() as u64 > request.max_content_bytes {
                            diagnostic(
                                "file-too-large",
                                format!(
                                    "`{}` is {} bytes, more than the route's {}; not pulled",
                                    file.name,
                                    bytes.len(),
                                    request.max_content_bytes
                                ),
                            );
                            continue;
                        }
                    }
                    report.files += 1;
                    report.actions.push(RpgPullAction {
                        kind: RpgPullActionKind::File,
                        page: id.clone(),
                        local_path: path.clone(),
                        from_local_path: None,
                        reason: None,
                    });
                    if bytes.is_some() {
                        changes.push(Planned::File {
                            hash: file.hash.clone(),
                            path,
                            bytes,
                        });
                    }
                }
            }
        }
        per_page.insert(id.clone(), names);
    }
    Ok(per_page)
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

/// Moves `from` to `to`; open editors follow the note (design §9.4).
fn move_note(
    paths: &VaultPaths,
    live: &mut ConnectorMoves,
    from: &str,
    to: &str,
) -> Result<(), AppError> {
    if read_local(paths, to)?.is_some() {
        return Err(AppError::operation(format!(
            "cannot move `{from}` to `{to}`: the destination exists"
        )));
    }
    let guard = live.before_move(paths, from, to)?;
    let moved = vulcan_core::move_rewrite::move_note_unlocked(paths, from, to, false)
        .map(|_| ())
        .map_err(AppError::operation);
    guard.finish(moved.is_ok());
    moved
}

/// Pulls a route's rpg-engine wiki into its vault folder: follows the feed
/// (or lists the wiki), plans, and unless the request is a dry run or stops
/// at conflicts under review, applies the plan under the vault write lock,
/// saves the route state with the new cursor, and rescans.
/// `authorize_write` sees every vault path before it is written.
///
/// # Errors
///
/// On rpg-engine failures (an unknown API or missing feature fails closed),
/// malformed state, a local note that changed while the pull was planned,
/// or a write the permission profile refuses.
#[allow(clippy::too_many_lines)]
pub fn pull_rpgengine(
    paths: &VaultPaths,
    api: &dyn RpgEngineApi,
    request: &RpgPullRequest<'_>,
    authorize_write: &dyn Fn(&str) -> Result<(), AppError>,
) -> Result<RpgPullReport, AppError> {
    let Plan {
        mut report,
        changes,
        mut state,
        mut synced,
        report_names,
    } = plan_pull(paths, api, request)?;
    if request.dry_run || (report.conflicts > 0 && request.authority == RpgPullAuthority::Review) {
        return Ok(report);
    }
    for action in &report.actions {
        if !matches!(
            action.kind,
            RpgPullActionKind::Retain | RpgPullActionKind::Adopt | RpgPullActionKind::Detach
        ) {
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
    for change in &changes {
        match change {
            Planned::Write {
                local_path,
                expected_local,
                after_move: false,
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
            Planned::File {
                path,
                bytes: Some(_),
                ..
            } => ensure_local(paths, path, None)?,
            Planned::Write { .. }
            | Planned::Forget { .. }
            | Planned::Refresh { .. }
            | Planned::File { .. } => {}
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
    let mut written = false;
    // Moves first, so writes land on the moved notes.
    for change in &changes {
        if let Planned::Move { from, to, .. } = change {
            move_note(paths, &mut live, from, to)?;
            written = true;
        }
    }
    for change in changes {
        match change {
            Planned::Write {
                id,
                local_path,
                bytes,
                body,
                rendered,
                rev,
                hash,
                props,
                props_hash,
                withheld,
                ..
            } => {
                let current = read_local(paths, &local_path)?;
                if current.as_deref() != Some(bytes.as_slice()) {
                    secure_write(paths.vault_root(), Path::new(&local_path), &bytes).map_err(
                        |error| {
                            AppError::operation(format!("failed to write `{local_path}`: {error}"))
                        },
                    )?;
                    written = true;
                }
                let body = store_text(paths, request.route, &body)?;
                let base = store_text(paths, request.route, &rendered)?;
                let props = props
                    .map(|props| store_text(paths, request.route, &props))
                    .transpose()?;
                state.pages.insert(
                    id,
                    Mapping {
                        local_path,
                        rev,
                        hash,
                        body,
                        base,
                        local_hash: local_hash(&bytes),
                        props,
                        props_hash,
                        withheld,
                    },
                );
            }
            Planned::Move { .. } => {}
            Planned::Archive { id, from, to, .. } => {
                move_note(paths, &mut live, &from, &to)?;
                written = true;
                state.pages.remove(&id);
            }
            Planned::Forget { id } => {
                state.pages.remove(&id);
            }
            Planned::Refresh {
                id,
                rev,
                hash,
                props,
                props_hash,
                withheld,
            } => {
                let props = props
                    .map(|props| store_text(paths, request.route, &props))
                    .transpose()?;
                if let Some(mapping) = state.pages.get_mut(&id) {
                    mapping.rev = rev;
                    mapping.hash = hash;
                    mapping.props = props;
                    mapping.props_hash = props_hash;
                    mapping.withheld = withheld;
                }
            }
            Planned::File { hash, path, bytes } => {
                if let Some(bytes) = bytes {
                    secure_write(paths.vault_root(), Path::new(&path), &bytes).map_err(
                        |error| AppError::operation(format!("failed to write `{path}`: {error}")),
                    )?;
                    written = true;
                }
                state.files.insert(hash, path);
            }
        }
    }
    if report_names {
        report_note_names(api, request, &mut state, &mut synced.remote, &mut report);
    }
    state.base_url = request.base_url.to_string();
    state.wiki = request.wiki.to_string();
    state.remote = synced.remote;
    state.cursor = Some(synced.cursor);
    state.detached.extend(synced.detached);
    save_state(paths, request.route, &state)?;
    if written {
        vulcan_core::scan::scan_vault_unlocked(paths, vulcan_core::ScanMode::Incremental)
            .map_err(AppError::operation)?;
    }
    report.applied = true;
    Ok(report)
}

/// Reports the note name of every pulled page the app leads whose served
/// `note_name` is not its note's (RFC 0001 §4.3): a page made in the app has
/// none until a vault names it, and one whose name had to change locally
/// (unusable characters, a collision) gets the name its note has. Only pages
/// with props carry a name. A refusal or failure leaves the page as it was
/// and is reported; the next pull tries again.
fn report_note_names(
    api: &dyn RpgEngineApi,
    request: &RpgPullRequest<'_>,
    state: &mut RouteState,
    remote: &mut BTreeMap<String, RemotePage>,
    report: &mut RpgPullReport,
) {
    for (id, mapping) in &mut state.pages {
        let Some(page) = remote.get_mut(id) else {
            continue;
        };
        if page.vault_leads || page.props_hash.is_none() {
            continue;
        }
        let Some(name) = Path::new(&mapping.local_path)
            .file_stem()
            .and_then(|stem| stem.to_str())
        else {
            continue;
        };
        if page.note_name.as_deref() == Some(name) {
            continue;
        }
        let refused =
            match api.set_note_name(request.wiki, id, name, page.note_name.as_deref(), &page.rev) {
                Ok(WriteResult::Written(written)) => {
                    if mapping.rev == page.rev {
                        mapping.rev.clone_from(&written.page.rev);
                    }
                    page.rev = written.page.rev;
                    page.note_name = Some(name.to_string());
                    report.note_names += 1;
                    continue;
                }
                Ok(WriteResult::Stale { .. }) => "the page changed since it was read".to_string(),
                Ok(WriteResult::Refused(refusal)) => {
                    format!(
                        "rpg-engine refused it: {} {}",
                        refusal.code, refusal.message
                    )
                }
                Err(error) => error.to_string(),
            };
        report.diagnostics.push(RpgDiagnostic {
            page: id.clone(),
            kind: "note-name-not-reported".to_string(),
            message: format!("its note name `{name}` was not reported back: {refused}"),
        });
    }
}

#[cfg(test)]
#[path = "pull_props_tests.rs"]
mod props_tests;

#[cfg(test)]
pub(crate) mod tests {
    use super::super::state::state_relative;
    use super::super::{By, FeedEvent, MemoryRpgEngine, Page, PageEntry, PageFile, Shelf};
    use super::*;

    const WIKI: &str = "w1";
    const ME: &str = "int_me";

    fn vault() -> (tempfile::TempDir, VaultPaths) {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(paths.vulcan_dir()).expect("vulcan dir");
        (dir, paths)
    }

    fn shelves() -> Vec<Shelf> {
        vec![
            Shelf {
                id: "s-people".to_string(),
                role: "people".to_string(),
                title: "People & places".to_string(),
                audience: "inherit".to_string(),
                readers: "all".to_string(),
                page_type: None,
                entity: None,
                start: None,
            },
            Shelf {
                id: "s-gm".to_string(),
                role: "gm".to_string(),
                title: "GMs only".to_string(),
                audience: "restricted".to_string(),
                readers: "restricted".to_string(),
                page_type: None,
                entity: None,
                start: None,
            },
        ]
    }

    fn entry(id: &str, parent: &str, title: &str, readers: &str, markdown: &str) -> PageEntry {
        PageEntry {
            id: id.to_string(),
            parent: parent.to_string(),
            shelf: None,
            title: title.to_string(),
            page_type: "article".to_string(),
            order: None,
            audience: if readers == "all" {
                "inherit"
            } else {
                "restricted"
            }
            .to_string(),
            readers: readers.to_string(),
            rev: format!(
                "r-{}",
                local_hash(format!("{title}{parent}{readers}{markdown}").as_bytes())
            ),
            hash: format!("sha256:{}", local_hash(markdown.as_bytes())),
            mode: None,
            integration: None,
            modified: None,
            by: None,
            files: Vec::new(),
            files_missing: 0,
            declined: None,
            state: None,
            entity_id: None,
            note_name: None,
            props_hash: None,
        }
    }

    pub(crate) fn page(id: &str, parent: &str, title: &str, readers: &str, markdown: &str) -> Page {
        Page {
            props: None,
            entry: entry(id, parent, title, readers, markdown),
            markdown: markdown.to_string(),
        }
    }

    pub(crate) fn engine() -> MemoryRpgEngine {
        let engine = MemoryRpgEngine::new(WIKI, ME, shelves());
        engine.put(page(
            "p1",
            "s-people",
            "Redmond Barrens",
            "all",
            "## Gangs\n\nThe Ancients ride here.\n",
        ));
        engine.put(page(
            "p2",
            "p1",
            "Ancients",
            "all",
            "A gang of the [Barrens](rpg:page:p1#gangs).\n",
        ));
        engine.put(page("p3", "s-gm", "Secret", "restricted", "Hidden.\n"));
        engine
    }

    pub(crate) fn request(dry_run: bool) -> RpgPullRequest<'static> {
        RpgPullRequest {
            route: "wiki",
            base_url: "https://rpg.example",
            wiki: WIKI,
            local_root: "Review",
            excluded: &[],
            authority: RpgPullAuthority::Review,
            missing: RpgMissingPolicy::Retain,
            max_pages: 100,
            max_content_bytes: 1_000_000,
            dry_run,
        }
    }

    fn pull(paths: &VaultPaths, engine: &MemoryRpgEngine) -> RpgPullReport {
        pull_rpgengine(paths, engine, &request(false), &|_| Ok(())).expect("pull")
    }

    fn read(paths: &VaultPaths, path: &str) -> String {
        std::fs::read_to_string(paths.vault_root().join(path)).expect(path)
    }

    pub(crate) fn event(kind: &str, page: &str) -> FeedEvent {
        FeedEvent {
            at: None,
            wiki: None,
            page: page.to_string(),
            kind: kind.to_string(),
            parts: Vec::new(),
            rev: None,
            hash: None,
            entry: None,
            parent: None,
            order: None,
            shelf: None,
            audience: None,
            readers: None,
            mode: None,
            integration: None,
            replaced_by: None,
            replaced: None,
            cause: None,
            resolution: None,
            declined: None,
            by: None,
        }
    }

    fn update(engine: &MemoryRpgEngine, page: Page) {
        let mut event = event("update", &page.entry.id);
        event.parts = vec!["body".to_string()];
        event.rev = Some(page.entry.rev.clone());
        event.hash = Some(page.entry.hash.clone());
        event.entry = Some(page.entry.clone());
        engine.put(page);
        engine.push_event(event);
    }

    #[test]
    fn a_first_pull_lists_the_wiki_and_writes_notes_with_links_and_audience() {
        let (_dir, paths) = vault();
        let engine = engine();
        let report = pull(&paths, &engine);
        assert!(report.applied && report.relisted);
        assert_eq!((report.created, report.conflicts), (3, 0));
        assert_eq!(
            read(&paths, "Review/People & places/Redmond Barrens.md"),
            "---\nkind: article\ntags:\n  - audience/players\n---\n\n## Gangs\n\nThe Ancients ride here.\n"
        );
        assert_eq!(
            read(&paths, "Review/People & places/Redmond Barrens/Ancients.md"),
            "---\nkind: article\ntags:\n  - audience/players\n---\n\n\
             A gang of the [[Review/People & places/Redmond Barrens#Gangs|Barrens]].\n"
        );
        assert!(read(&paths, "Review/GMs only/Secret.md").contains("- audience/gm\n"));
        // No rpg-engine id reaches a note.
        for path in [
            "Review/People & places/Redmond Barrens.md",
            "Review/People & places/Redmond Barrens/Ancients.md",
            "Review/GMs only/Secret.md",
        ] {
            assert!(!read(&paths, path).contains("p1"), "{path}");
        }
        let state = load_state(&paths, "wiki").expect("state").expect("saved");
        assert_eq!(state.cursor.as_deref(), Some("c0"));
        assert_eq!(state.pages.len(), 3);
        assert_eq!(state.integration.as_deref(), Some(ME));
    }

    #[test]
    fn a_dry_run_writes_nothing_and_keeps_no_state() {
        let (_dir, paths) = vault();
        let engine = engine();
        let report = pull_rpgengine(&paths, &engine, &request(true), &|_| Ok(())).expect("pull");
        assert!(!report.applied);
        assert_eq!(report.created, 3);
        assert!(!paths
            .vault_root()
            .join("Review/People & places/Redmond Barrens.md")
            .exists());
        assert!(load_state(&paths, "wiki").expect("state").is_none());
    }

    #[test]
    fn later_runs_follow_the_feed_and_fetch_only_changed_bodies() {
        let (_dir, paths) = vault();
        let engine = engine();
        pull(&paths, &engine);
        let reads = engine.page_reads();
        let lists = engine.list_reads();

        let report = pull(&paths, &engine);
        assert!(!report.relisted);
        assert_eq!(report.unchanged, 3);
        assert_eq!(engine.page_reads(), reads);
        assert_eq!(engine.list_reads(), lists);

        update(
            &engine,
            page("p3", "s-gm", "Secret", "restricted", "Hidden, and more.\n"),
        );
        let report = pull(&paths, &engine);
        assert_eq!((report.events, report.updated, report.fetched), (1, 1, 1));
        assert!(read(&paths, "Review/GMs only/Secret.md").ends_with("Hidden, and more.\n"));
        assert_eq!(engine.list_reads(), lists);
    }

    #[test]
    fn a_title_change_moves_the_note_and_rerenders_without_a_fetch() {
        let (_dir, paths) = vault();
        let engine = engine();
        pull(&paths, &engine);
        let reads = engine.page_reads();
        let renamed = page(
            "p1",
            "s-people",
            "The Barrens",
            "all",
            "## Gangs\n\nThe Ancients ride here.\n",
        );
        let mut event = event("update", "p1");
        event.parts = vec!["title".to_string()];
        event.entry = Some(renamed.entry.clone());
        engine.put(renamed);
        engine.push_event(event);
        let report = pull(&paths, &engine);
        assert_eq!(engine.page_reads(), reads, "the body hash did not change");
        // The page and its child move; the child's link follows.
        assert_eq!(report.moved, 2);
        assert!(paths
            .vault_root()
            .join("Review/People & places/The Barrens.md")
            .exists());
        assert!(
            read(&paths, "Review/People & places/The Barrens/Ancients.md")
                .contains("[[Review/People & places/The Barrens#Gangs|Barrens]]")
        );
        assert!(!paths
            .vault_root()
            .join("Review/People & places/Redmond Barrens.md")
            .exists());
    }

    /// Mappings, the feed cursor, and a pending conflict live in route
    /// state: deleting `cache.db` between runs changes nothing.
    #[test]
    fn runs_without_the_cache_keep_mappings_cursor_and_conflicts() {
        let (_dir, paths) = vault();
        let engine = engine();
        pull(&paths, &engine);
        let reads = engine.page_reads();
        let _ = std::fs::remove_file(paths.cache_db());
        let report = pull(&paths, &engine);
        assert_eq!((report.unchanged, report.changes()), (3, 0), "{report:#?}");
        assert_eq!(engine.page_reads(), reads);

        let path = "Review/GMs only/Secret.md";
        let note = read(&paths, path);
        std::fs::write(
            paths.vault_root().join(path),
            note.replace("Hidden.", "Hidden, locally."),
        )
        .expect("edit");
        update(
            &engine,
            page("p3", "s-gm", "Secret", "restricted", "Hidden, remotely.\n"),
        );
        assert_eq!(pull(&paths, &engine).conflicts, 1);
        let before = read(&paths, path);
        let _ = std::fs::remove_file(paths.cache_db());
        let report = pull(&paths, &engine);
        assert_eq!(report.conflicts, 1, "{report:#?}");
        assert_eq!(read(&paths, path), before);
    }

    #[test]
    fn local_edits_merge_and_overlapping_ones_stop_a_review_route() {
        let (_dir, paths) = vault();
        let engine = engine();
        pull(&paths, &engine);
        let path = "Review/GMs only/Secret.md";
        let note = read(&paths, path);
        std::fs::write(
            paths.vault_root().join(path),
            note.replace("kind: article\n", "kind: article\nstatus: my own line\n"),
        )
        .expect("edit");
        update(
            &engine,
            page("p3", "s-gm", "Secret", "restricted", "Hidden, remotely.\n"),
        );
        let report = pull(&paths, &engine);
        assert_eq!(report.merged, 1);
        let merged = read(&paths, path);
        assert!(merged.contains("Hidden, remotely.") && merged.contains("status: my own line"));

        std::fs::write(
            paths.vault_root().join(path),
            merged.replace("Hidden, remotely.", "Hidden, locally."),
        )
        .expect("edit");
        update(
            &engine,
            page(
                "p3",
                "s-gm",
                "Secret",
                "restricted",
                "Hidden, remotely again.\n",
            ),
        );
        let before = read(&paths, path);
        let report = pull(&paths, &engine);
        assert_eq!(report.conflicts, 1);
        assert!(!report.applied);
        assert_eq!(read(&paths, path), before, "nothing written on conflict");
        // The cursor did not move, so the next run sees the change again.
        let state = load_state(&paths, "wiki").expect("state").expect("saved");
        assert_eq!(state.cursor.as_deref(), Some("c1"));
    }

    #[test]
    fn a_new_page_type_is_set_alone_in_an_edited_note() {
        let (_dir, paths) = vault();
        let engine = engine();
        pull(&paths, &engine);
        let path = "Review/GMs only/Secret.md";
        let edited = read(&paths, path)
            .replace("kind: article\n", "mine: 1\nkind: article\nstatus: open\n")
            .replace("Hidden.", "Hidden, locally.");
        std::fs::write(paths.vault_root().join(path), &edited).expect("edit");
        engine.retype("p3", "links");
        let report = pull(&paths, &engine);
        assert_eq!((report.merged, report.conflicts), (1, 0));
        let taken = edited.replace("kind: article", "kind: links");
        assert_eq!(read(&paths, path), taken);
        assert_eq!(pull(&paths, &engine).changes(), 0);

        // Only a `kind` changed on both sides is a conflict.
        let mine = taken.replace("kind: links", "kind: place");
        std::fs::write(paths.vault_root().join(path), &mine).expect("edit");
        engine.retype("p3", "article");
        let report = pull(&paths, &engine);
        assert_eq!((report.conflicts, report.applied), (1, false));
        assert_eq!(read(&paths, path), mine);
    }

    #[test]
    fn a_new_page_type_does_not_conflict_with_a_deleted_note() {
        let (_dir, paths) = vault();
        let engine = engine();
        pull(&paths, &engine);
        let path = paths.vault_root().join("Review/GMs only/Secret.md");
        std::fs::remove_file(&path).expect("delete");
        engine.retype("p3", "links");
        for _ in 0..2 {
            let report = pull(&paths, &engine);
            assert!(report.applied && report.conflicts == 0 && report.changes() == 0);
            assert!(!path.exists());
        }
        // A change to its text still asks.
        update(
            &engine,
            page("p3", "s-gm", "Secret", "restricted", "New.\n"),
        );
        assert_eq!(pull(&paths, &engine).conflicts, 1);
    }

    #[test]
    fn merged_local_edits_survive_the_next_remote_change() {
        let (_dir, paths) = vault();
        let engine = engine();
        pull(&paths, &engine);
        let path = "Review/GMs only/Secret.md";
        let note = read(&paths, path);
        std::fs::write(
            paths.vault_root().join(path),
            note.replace("kind: article\n", "kind: article\nstatus: my own line\n"),
        )
        .expect("edit");
        for body in ["Hidden, remotely.\n", "Hidden, remotely again.\n"] {
            update(&engine, page("p3", "s-gm", "Secret", "restricted", body));
            let report = pull(&paths, &engine);
            assert_eq!((report.merged, report.updated), (1, 0), "{body}");
            let merged = read(&paths, path);
            assert!(merged.ends_with(body) && merged.contains("status: my own line"));
        }
        // The merged note still counts as edited, so it is not archived.
        engine.remove("p3");
        let report = pull_rpgengine(
            &paths,
            &engine,
            &RpgPullRequest {
                missing: RpgMissingPolicy::Archive("Archive".to_string()),
                ..request(false)
            },
            &|_| Ok(()),
        )
        .expect("pull");
        assert_eq!(report.archived, 0);
        assert!(read(&paths, path).contains("status: my own line"));
    }

    #[test]
    fn remote_authority_overwrites_a_conflicting_note() {
        let (_dir, paths) = vault();
        let engine = engine();
        pull(&paths, &engine);
        let path = "Review/GMs only/Secret.md";
        std::fs::write(paths.vault_root().join(path), "mine\n").expect("edit");
        update(
            &engine,
            page("p3", "s-gm", "Secret", "restricted", "Theirs.\n"),
        );
        let report = pull_rpgengine(
            &paths,
            &engine,
            &RpgPullRequest {
                authority: RpgPullAuthority::Remote,
                ..request(false)
            },
            &|_| Ok(()),
        )
        .expect("pull");
        assert_eq!(report.overwritten, 1);
        assert!(read(&paths, path).ends_with("Theirs.\n"));
    }

    #[test]
    fn a_deleted_or_removed_page_keeps_its_note_or_archives_it_unedited() {
        let (_dir, paths) = vault();
        let engine = engine();
        pull(&paths, &engine);
        engine.remove("p3");
        engine.push_event(event("removed", "p3"));
        let report = pull(&paths, &engine);
        assert_eq!(report.retained, 1);
        assert!(paths
            .vault_root()
            .join("Review/GMs only/Secret.md")
            .exists());
        assert_eq!(load_state(&paths, "wiki").unwrap().unwrap().pages.len(), 2);

        engine.remove("p2");
        engine.push_event(event("delete", "p2"));
        let report = pull_rpgengine(
            &paths,
            &engine,
            &RpgPullRequest {
                missing: RpgMissingPolicy::Archive("Archive/rpg".to_string()),
                ..request(false)
            },
            &|_| Ok(()),
        )
        .expect("pull");
        assert_eq!(report.archived, 1);
        assert!(paths
            .vault_root()
            .join("Archive/rpg/People & places/Redmond Barrens/Ancients.md")
            .exists());
    }

    #[test]
    fn a_replaced_page_keeps_its_note_under_the_new_id() {
        let (_dir, paths) = vault();
        let engine = engine();
        pull(&paths, &engine);
        let before = load_state(&paths, "wiki").unwrap().unwrap();
        let old_path = before.pages["p3"].local_path.clone();
        let replacement = page("p9", "s-gm", "Secret", "restricted", "Now told.\n");
        engine.remove("p3");
        engine.put(replacement.clone());
        let mut create = event("create", "p9");
        create.entry = Some(replacement.entry.clone());
        create.rev = Some(replacement.entry.rev.clone());
        create.hash = Some(replacement.entry.hash.clone());
        engine.push_event(create);
        let mut retired = event("delete", "p3");
        retired.replaced_by = Some("p9".to_string());
        engine.push_event(retired);
        let report = pull(&paths, &engine);
        assert_eq!((report.created, report.retained), (0, 0), "{report:#?}");
        let after = load_state(&paths, "wiki").unwrap().unwrap();
        assert!(!after.pages.contains_key("p3"));
        assert_eq!(after.pages["p9"].local_path, old_path);
        assert!(read(&paths, &old_path).contains("Now told."));
    }

    #[test]
    fn a_detached_page_keeps_its_note_and_is_never_pulled_again() {
        let (_dir, paths) = vault();
        let engine = engine();
        pull(&paths, &engine);
        let mut detach = event("detach", "p3");
        detach.rev = Some("r-new".to_string());
        detach.hash = Some("sha256:new".to_string());
        engine.push_event(detach);
        let report = pull(&paths, &engine);
        assert_eq!(report.detached, 1);
        assert!(paths
            .vault_root()
            .join("Review/GMs only/Secret.md")
            .exists());
        update(
            &engine,
            page(
                "p3",
                "s-gm",
                "Secret",
                "restricted",
                "Changed in the app.\n",
            ),
        );
        let report = pull(&paths, &engine);
        assert_eq!(report.updated, 0);
        assert!(!read(&paths, "Review/GMs only/Secret.md").contains("Changed in the app"));
        assert!(load_state(&paths, "wiki")
            .unwrap()
            .unwrap()
            .detached
            .contains("p3"));
    }

    #[test]
    fn a_page_made_the_gms_changes_its_audience_tag() {
        let (_dir, paths) = vault();
        let engine = engine();
        pull(&paths, &engine);
        let restricted = page(
            "p1",
            "s-people",
            "Redmond Barrens",
            "restricted",
            "## Gangs\n\nThe Ancients ride here.\n",
        );
        let mut event = event("audience", "p1");
        event.audience = Some("restricted".to_string());
        event.readers = Some("restricted".to_string());
        event.rev = Some(restricted.entry.rev.clone());
        event.hash = Some(restricted.entry.hash.clone());
        engine.put(restricted);
        engine.push_event(event);
        pull(&paths, &engine);
        assert!(
            read(&paths, "Review/People & places/Redmond Barrens.md").contains("- audience/gm\n")
        );
    }

    #[test]
    fn a_resync_lists_again_and_echoes_are_counted() {
        let (_dir, paths) = vault();
        let engine = engine();
        pull(&paths, &engine);
        let lists = engine.list_reads();
        let mut echo = event("mode", "p1");
        echo.by = Some(By {
            user: None,
            integration: Some(ME.to_string()),
        });
        engine.push_event(echo);
        let report = pull(&paths, &engine);
        assert_eq!((report.events, report.echoes), (1, 1));

        engine.raise_floor();
        let mut state = load_state(&paths, "wiki").unwrap().unwrap();
        state.cursor = Some("c0".to_string());
        save_state(&paths, "wiki", &state).unwrap();
        let report = pull(&paths, &engine);
        assert!(report.relisted);
        assert_eq!(engine.list_reads(), lists + 1);
        assert_eq!(report.unchanged, 3);
    }

    #[test]
    fn moving_a_route_to_v2_lists_the_wiki_again_and_keeps_its_notes() {
        let (_dir, paths) = vault();
        let engine = engine();
        let first = pull(&paths, &engine);
        assert_eq!(first.created, 3);
        engine.switch_to_v2();
        let lists = engine.list_reads();
        let switched = pull(&paths, &engine);
        assert!(switched.relisted, "{switched:#?}");
        assert_eq!(engine.list_reads(), lists + 1);
        // The bodies' hashes did not change: nothing is fetched or written.
        assert_eq!(
            (switched.created, switched.updated, switched.conflicts),
            (0, 0, 0),
            "{switched:#?}"
        );
        let state = load_state(&paths, "wiki").expect("state").expect("saved");
        assert_eq!(state.api, Some(2));
        assert!(state
            .cursor
            .as_deref()
            .is_some_and(|cursor| cursor.starts_with('v')));
        let again = pull(&paths, &engine);
        assert!(!again.relisted, "{again:#?}");
    }

    #[test]
    fn listings_are_followed_page_by_page_from_the_first_cursor() {
        let (_dir, paths) = vault();
        let engine = engine();
        engine.set_list_limit(1);
        let report = pull(&paths, &engine);
        assert_eq!(report.created, 3);
        assert_eq!(engine.list_reads(), 3);
    }

    #[test]
    fn an_unknown_server_fails_closed_before_anything_is_read() {
        let (_dir, paths) = vault();
        let engine = engine();
        engine.set_features(&["canonical", "links:id"]);
        let error = pull_rpgengine(&paths, &engine, &request(false), &|_| Ok(())).unwrap_err();
        assert!(error.message().contains("feed"), "{error:?}");
        assert_eq!(engine.list_reads(), 0);
        assert!(!paths.vault_root().join(state_relative("wiki")).exists());
    }

    #[test]
    fn an_unmanaged_file_in_the_way_is_a_conflict_and_excluded_subtrees_stay_out() {
        let (_dir, paths) = vault();
        let engine = engine();
        std::fs::create_dir_all(paths.vault_root().join("Review/GMs only")).unwrap();
        std::fs::write(
            paths.vault_root().join("Review/GMs only/Secret.md"),
            "mine\n",
        )
        .unwrap();
        let excluded = vec!["p1".to_string()];
        let report = pull_rpgengine(
            &paths,
            &engine,
            &RpgPullRequest {
                excluded: &excluded,
                ..request(false)
            },
            &|_| Ok(()),
        )
        .expect("pull");
        assert_eq!(report.remote_pages, 1, "p1 and its child p2 are excluded");
        assert_eq!(report.conflicts, 1);
        assert!(!report.applied);
    }

    fn named_file(name: &str, bytes: &[u8]) -> PageFile {
        PageFile {
            hash: file_hash(bytes),
            name: name.to_string(),
            content_type: "image/jpeg".to_string(),
            size: bytes.len() as u64,
        }
    }

    #[test]
    fn files_are_pulled_once_by_hash_and_links_to_unpulled_pages_reported() {
        let (_dir, paths) = vault();
        let engine = engine();
        let mut with_files = page(
            "p4",
            "s-people",
            "Map",
            "all",
            "![[map.jpg|300]], ![[plan.png]] and [elsewhere](rpg:page:zz9).\n",
        );
        with_files.entry.files = vec![
            named_file("map.jpg", b"map"),
            named_file("plan.png", b"plan"),
        ];
        engine.put(with_files);
        // Another page names a different file under the same name.
        let mut other = page("p6", "s-people", "Other map", "all", "![[map.jpg]]\n");
        other.entry.files = vec![named_file("map.jpg", b"other map")];
        engine.put(other);
        engine
            .put_file(WIKI, "p4", &file_hash(b"map"), b"map")
            .expect("upload");
        engine
            .put_file(WIKI, "p6", &file_hash(b"other map"), b"other map")
            .expect("upload");

        let planned = pull_rpgengine(&paths, &engine, &request(true), &|_| Ok(())).expect("plan");
        assert_eq!(planned.files, 3, "{planned:#?}");
        assert!(!paths.vault_root().join("Review/_files").exists());

        let report = pull(&paths, &engine);
        let kinds = report
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.page == "p4")
            .map(|diagnostic| diagnostic.kind.as_str())
            .collect::<Vec<_>>();
        assert_eq!(kinds, vec!["file-missing", "link-kept"]);
        assert_eq!(report.files, 2);
        let map = read(&paths, "Review/People & places/Map.md");
        assert!(map.contains("(rpg:page:zz9)"));
        assert!(
            map.contains("![[Review/_files/map.jpg|300]], ![[Review/_files/plan.png]]"),
            "{map}"
        );
        assert_eq!(read(&paths, "Review/_files/map.jpg"), "map");
        let suffixed = format!("Review/_files/map-{}.jpg", &file_hash(b"other map")[7..15]);
        assert_eq!(read(&paths, &suffixed), "other map");
        assert!(read(&paths, "Review/People & places/Other map.md")
            .contains(&format!("![[{suffixed}]]")));
        assert!(report
            .changed_paths()
            .contains(&"Review/_files/map.jpg".to_string()));

        // Nothing is fetched again; the missing file arrives once uploaded.
        let again = pull(&paths, &engine);
        assert_eq!((again.files, again.changes()), (0, 0), "{again:#?}");
        engine
            .put_file(WIKI, "p4", &file_hash(b"plan"), b"plan")
            .expect("upload");
        let later = pull(&paths, &engine);
        assert_eq!(later.files, 1);
        assert_eq!(read(&paths, "Review/_files/plan.png"), "plan");
        assert_eq!(later.created + later.updated, 0);

        // A pulled file changed in the vault is left alone.
        std::fs::write(paths.vault_root().join("Review/_files/map.jpg"), "mine").expect("edit");
        let edited = pull(&paths, &engine);
        assert_eq!(edited.files, 0);
        assert_eq!(read(&paths, "Review/_files/map.jpg"), "mine");
    }

    #[test]
    fn state_from_before_file_pulls_fetches_the_page_once_for_its_files() {
        let (_dir, paths) = vault();
        let engine = engine();
        let mut with_files = page("p4", "s-people", "Map", "all", "![[map.jpg]]\n");
        with_files.entry.files = vec![named_file("map.jpg", b"map")];
        engine.put(with_files);
        engine
            .put_file(WIKI, "p4", &file_hash(b"map"), b"map")
            .expect("upload");
        pull(&paths, &engine);
        // Forget the file list and the file, as older state would.
        let mut state = load_state(&paths, "wiki").expect("state").expect("saved");
        state.remote.get_mut("p4").expect("p4").file_refs.clear();
        state.files.clear();
        save_state(&paths, "wiki", &state).expect("save");
        std::fs::remove_file(paths.vault_root().join("Review/_files/map.jpg")).expect("remove");
        let reads = engine.page_reads();
        let report = pull(&paths, &engine);
        assert_eq!(engine.page_reads(), reads + 1);
        assert_eq!(report.files, 1);
        assert_eq!(read(&paths, "Review/_files/map.jpg"), "map");
    }

    #[test]
    fn colliding_titles_get_a_stable_suffix() {
        let (_dir, paths) = vault();
        let engine = engine();
        engine.put(page("p5", "s-people", "redmond barrens", "all", "Twin.\n"));
        let report = pull(&paths, &engine);
        assert!(report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == "path-collision"));
        assert_eq!(report.created, 4);
    }
}
