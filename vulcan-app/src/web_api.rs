//! The web app's wiki API (`docs/specs/web-app.md` §8): reads of one vault
//! under one permission profile, shaped for the app.
//!
//! Every handler is an adapter over a guarded read the CLI, the MCP tools
//! and the REST API share, so a note outside the profile's read paths is
//! absent here as everywhere else. Notes are rendered by the shared HTML
//! renderer with links pointing at the app's own routes.

use std::cell::RefCell;
use std::collections::HashMap;

use serde_json::{json, Value};
use vulcan_core::{
    resolve_permission_profile, HtmlLinkTargets, HtmlRenderOptions, HtmlRenderResult,
    PermissionGuard as _, ProfilePermissionGuard, VaultHtmlRenderer, VaultPaths,
};

use crate::mcp_protocol::{McpMethodError, McpNoteGetArgs, McpNoteInfoArgs, McpNoteOutlineArgs};
use crate::mcp_read_tools;
use crate::routed::render::RetainedRenders;
use sites::{SiteFailure, SiteReader};

/// One request below `app/api/<vault>/`.
#[derive(Debug, Clone, Copy)]
pub struct WebApiRequest<'a> {
    pub method: &'a str,
    /// The path after the vault, such as `note` or `tags/project`.
    pub route: &'a str,
    /// The raw query string.
    pub query: &'a str,
    /// The request's body: JSON for the management routes, empty for
    /// reads.
    pub body: &'a [u8],
}

/// Where the app lives, for the links rendered notes carry.
#[derive(Debug, Clone, Copy)]
pub struct WebAppAddress<'a> {
    /// The app's base address, ending in `/` (`/mcp/app/`).
    pub base: &'a str,
    /// The vault's id in app routes.
    pub vault: &'a str,
}

/// A file the API answers with instead of JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebApiFile {
    pub media_type: &'static str,
    pub bytes: Vec<u8>,
    /// Whether a browser may show it in place: only kinds that cannot run
    /// script in the app's origin (raster images, audio, video, PDF).
    pub inline: bool,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WebApiResponse {
    pub status: u16,
    pub body: Value,
    pub file: Option<WebApiFile>,
    /// What the host should log about a failure whose detail the reader
    /// does not get.
    pub log: Option<String>,
}

impl WebApiResponse {
    fn ok(body: Value) -> Self {
        Self {
            status: 200,
            body,
            file: None,
            log: None,
        }
    }

    #[must_use]
    pub fn error(status: u16, code: &str, message: impl Into<String>) -> Self {
        Self {
            status,
            body: json!({ "error": { "code": code, "message": message.into() } }),
            file: None,
            log: None,
        }
    }
}

/// Answers `request` for the vault at `paths` under the permission profile
/// `profile` (the vault's default when `None`). The caller has already
/// checked that the profile is one this person may use.
#[must_use]
pub fn handle_web_api(
    paths: &VaultPaths,
    profile: Option<&str>,
    address: WebAppAddress<'_>,
    request: &WebApiRequest<'_>,
) -> WebApiResponse {
    handle_web_api_retained(paths, profile, address, request, None)
}

/// [`handle_web_api`] in a long-lived host that keeps `renders`, where
/// universes and site pages are cached per (vault, site, profile, store
/// clock).
#[must_use]
pub fn handle_web_api_retained(
    paths: &VaultPaths,
    profile: Option<&str>,
    address: WebAppAddress<'_>,
    request: &WebApiRequest<'_>,
    renders: Option<&RetainedRenders>,
) -> WebApiResponse {
    let route = request.route.trim_matches('/');
    let managing = manage::handles(request.method, route);
    let editing = editor::handles(request.method, route);
    if request.method != "GET" && !managing && !editing {
        return WebApiResponse::error(
            405,
            "method_not_allowed",
            "the wiki API only reads, but for its management and editor routes",
        );
    }
    let guard = match resolve_permission_profile(paths, profile) {
        Ok(selection) => ProfilePermissionGuard::new(paths, selection),
        Err(error) => return WebApiResponse::error(403, "permission_denied", error.to_string()),
    };
    // Note management is not narrowed by a site: it is bounded by the
    // profile alone.
    if managing {
        return manage::handle(paths, &guard, request.method, route, request.body);
    }
    // So is the editor's assistance, which reads the editor's own text.
    if editing {
        return editor::handle(paths, &guard, address, route, request.body);
    }
    let query = Query::parse(request.query);
    // Files, history and pending changes are reads under the profile,
    // which a site does not narrow.
    if let Some(file) = route.strip_prefix("files/") {
        return attachment(paths, &guard, file);
    }
    let cache = renders.map(RetainedRenders::site_cache);
    let site = if route == "history" || route.starts_with("history/") || route == "pending" {
        SiteReader::for_site(
            paths,
            &guard,
            vulcan_core::sites::ResolvedSite::all(),
            cache,
        )
    } else {
        match SiteReader::new(paths, &guard, query.get("site"), cache) {
            Ok(site) => site,
            Err(unknown) => return WebApiResponse::error(404, "not_found", unknown.to_string()),
        }
    };
    let reader = Reader {
        paths,
        guard: &guard,
        address,
        site,
        log: RefCell::new(None),
    };
    let mut response = match reader.route(route, &query) {
        Ok(body) => WebApiResponse::ok(body),
        Err(Refusal::Response(response)) => *response,
        Err(Refusal::Method(error)) => from_method_error(&error),
        Err(Refusal::Site(failure)) => failure.response(&reader.site.site.name),
    };
    if response.log.is_none() {
        response.log = reader.log.take();
    }
    response
}

/// Why a route gave no body.
enum Refusal {
    Response(Box<WebApiResponse>),
    Method(McpMethodError),
    /// The reader's universe or the site's pages could not be worked out.
    Site(SiteFailure),
}

impl From<McpMethodError> for Refusal {
    fn from(error: McpMethodError) -> Self {
        Self::Method(error)
    }
}

impl From<SiteFailure> for Refusal {
    fn from(failure: SiteFailure) -> Self {
        Self::Site(failure)
    }
}

/// One reader of one vault through one site.
struct Reader<'a> {
    paths: &'a VaultPaths,
    guard: &'a ProfilePermissionGuard,
    address: WebAppAddress<'a>,
    site: SiteReader<'a>,
    /// What the host should log about an answer that still succeeded
    /// (see [`WebApiResponse::log`]).
    log: RefCell<Option<String>>,
}

impl Reader<'_> {
    fn route(&self, route: &str, query: &Query) -> Result<Value, Refusal> {
        let (paths, guard) = (self.paths, self.guard);
        let required = |key: &str| {
            query.get(key).ok_or_else(|| {
                Refusal::Response(Box::new(WebApiResponse::error(
                    400,
                    "invalid_argument",
                    format!("`{key}` is required"),
                )))
            })
        };
        let failed = |error: vulcan_core::GraphQueryError| McpMethodError::tool(error.to_string());
        Ok(match route {
            "notes" => notes(self)?,
            "canvas" => json!({ "canvases": canvas::readable_canvases(self)? }),
            item if item.starts_with("canvas/") => canvas::canvas(self, &item["canvas/".len()..])?,
            item if item.starts_with("excalidraw/") => {
                excalidraw::excalidraw(self, &item["excalidraw/".len()..])?
            }
            "note" => note(self, required("path")?)?,
            "folder" => folder(self, query.get("path").unwrap_or_default())?,
            "preview" => preview(self, required("path")?, query.get("heading"))?,
            "search" => search::search(self, query)?,
            "search/capabilities" => search::capabilities(),
            "search/complete" => search::complete(self, query)?,
            "search/titles" => search::titles(self)?,
            "graph" => graph(self, query)?,
            "properties" => properties(paths, self.site.listing()?.as_ref(), query.get("key"))?,
            "history" => history::history(paths, guard, required("path")?, query)?,
            "history/version" => {
                history::version(paths, guard, required("path")?, required("commit")?)?
            }
            "history/diff" => history::diff(
                paths,
                guard,
                required("path")?,
                required("from")?,
                query.get("to"),
            )?,
            "pending" => history::pending(paths, guard, query.get("path"))?,
            "work" => {
                let filter = work::WorkFilter {
                    project: query.get("project").map(ToOwned::to_owned),
                    status: query.get("status").map(ToOwned::to_owned),
                    owner: query.get("owner").map(ToOwned::to_owned),
                    tag: query.get("tag").map(ToOwned::to_owned),
                    state: query.get("state").map(ToOwned::to_owned),
                };
                let items = work::work_items(paths, guard).map_err(McpMethodError::tool)?;
                serde_json::to_value(work::work_list(items, &filter))
                    .map_err(|error| McpMethodError::tool(error.to_string()))?
            }
            item if item.starts_with("work/") => {
                // One task's item page: the readable notes with the slug,
                // several when it is ambiguous, none when there is no such
                // note or the reader may not read it.
                let slug = &item["work/".len()..];
                let items: Vec<work::WorkItem> = work::work_items(paths, guard)
                    .map_err(McpMethodError::tool)?
                    .into_iter()
                    .filter(|each| each.slug == slug)
                    .collect();
                json!({ "items": items })
            }
            "tags" => vulcan_core::list_tags_with_filter(paths, self.site.listing()?.as_ref())
                .map(|tags| json!({ "tags": tags }))
                .map_err(failed)?,
            tag if tag.starts_with("tags/") => {
                vulcan_core::list_tagged_note_identities_with_filter(
                    paths,
                    &tag["tags/".len()..],
                    self.site.listing()?.as_ref(),
                )
                .map(|notes| json!({ "notes": notes }))
                .map_err(failed)?
            }
            _ => {
                return Err(Refusal::Response(Box::new(WebApiResponse::error(
                    404,
                    "not_found",
                    format!("no wiki API `{route}`"),
                ))));
            }
        })
    }
}

impl Reader<'_> {
    /// `source`, the text of the note at `path` (all of it or an excerpt,
    /// as `kind` says), rendered with app links from `targets`. A host with
    /// a [`sites::SiteCache`] keeps the render in the vault's
    /// [`sites::WikiRenders`], reads notes through its session's snapshot
    /// and shares its `DataviewJS` universe; a kept page is returned while
    /// the text, the store clock, the configuration (sites among it), the
    /// profile, and every file it read are unchanged.
    fn render(
        &self,
        kind: &str,
        path: &str,
        source: &str,
        targets: impl FnOnce() -> Result<HtmlLinkTargets, McpMethodError>,
    ) -> Result<HtmlRenderResult, Refusal> {
        let (paths, guard) = (self.paths, self.guard);
        let profile = guard.profile_name();
        let dataview_js_policy = vulcan_core::vault_dataview_js_policy(paths, None);
        let render = |note_store: Option<&dyn vulcan_core::note_store::NoteStore>,
                      universe: Option<vulcan_core::DataviewJsUniverse>,
                      targets: &HtmlLinkTargets| {
            let mut renderer = VaultHtmlRenderer::load_with_guard(paths, Some(guard));
            if let Some(universe) = universe {
                renderer = renderer.with_js_universe(universe);
            }
            renderer.render(
                source,
                &HtmlRenderOptions {
                    source_path: Some(path),
                    guard: Some(guard),
                    permission_profile: Some(profile),
                    full_document: false,
                    link_targets: Some(targets),
                    dataview_js_policy,
                    note_store,
                    ..HtmlRenderOptions::default()
                },
            )
        };
        let Some(cache) = self.site.cache() else {
            return Ok(render(None, None, &targets()?));
        };
        let renders = cache.renders(paths);
        // The links follow from the site and the app's address besides the
        // store clock and the profile the cache keys by.
        let request = format!(
            "wiki-{kind}\0{path}\0{}\0{}\0{}\0{}\0{}",
            self.site.site.name,
            self.address.base,
            self.address.vault,
            dataview_js_policy.as_str(),
            blake3::hash(source.as_bytes()).to_hex()
        );
        Ok(renders
            .pages
            .render(&renders.session, paths, guard, request, || {
                let targets = targets()?;
                // One snapshot for the whole render, so every block reads
                // one cache state.
                let snapshot = renders.session.snapshot();
                let universe = renders
                    .universes
                    .universe(&renders.session, paths, Some(profile));
                Ok::<_, McpMethodError>(render(
                    snapshot
                        .as_ref()
                        .map(|snapshot| snapshot as &dyn vulcan_core::note_store::NoteStore),
                    universe,
                    &targets,
                ))
            })?)
    }
}

/// The site's pages the profile may read, for the folder tree and
/// completion, each with its title and the folder it is the folder note of,
/// with the site and its home among them.
fn notes(reader: &Reader<'_>) -> Result<Value, Refusal> {
    let notes = vulcan_core::list_note_identities_with_filter(
        reader.paths,
        reader.site.listing()?.as_ref(),
    )
    .map_err(|error| McpMethodError::tool(error.to_string()))?;
    let titles = vulcan_core::indexed_note_titles(reader.paths)
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    let folder_notes = vulcan_core::load_vault_config(reader.paths)
        .config
        .folder_notes;
    let site = reader
        .site
        .summary(notes.iter().map(|note| note.path.as_str()));
    let notes = notes
        .iter()
        .map(|note| {
            let title = titles
                .get(&note.path)
                .cloned()
                .unwrap_or_else(|| vulcan_core::note_title(None, None, &note.path));
            json!({
                "path": note.path,
                "filename": note.filename,
                "aliases": note.aliases,
                "title": title.title,
                "h1_is_title": title.h1_is_title,
                "folder_note": folder_notes.folder_for_note_path(&note.path),
            })
        })
        .collect::<Vec<_>>();
    let canvases = canvas::readable_canvases(reader)?;
    Ok(json!({ "notes": notes, "site": site, "canvases": canvases }))
}

/// A note as the app shows it: rendered HTML with app links, properties,
/// outline, links, backlinks and file facts.
fn note(reader: &Reader<'_>, path: &str) -> Result<Value, Refusal> {
    let (paths, guard, address) = (reader.paths, reader.guard, reader.address);
    let source = mcp_read_tools::note_get(
        paths,
        guard,
        &arguments::<McpNoteGetArgs>(json!({ "note": path, "no_frontmatter": true, "raw": true }))?,
    )?;
    let filter = reader.site.filter()?;
    let links = vulcan_core::query_links_with_filter(paths, &source.path, filter.as_ref())
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    let backlinks = vulcan_core::query_backlinks_with_filter(paths, &source.path, filter.as_ref())
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    let outline = mcp_read_tools::note_outline(
        paths,
        guard,
        &McpNoteOutlineArgs {
            note: source.path.clone(),
            section_id: None,
            depth: None,
        },
    )?;
    let info = mcp_read_tools::note_info(
        paths,
        guard,
        &McpNoteInfoArgs {
            note: source.path.clone(),
        },
    )?;
    let rendered = reader.render("note", &source.path, &source.content, || {
        link_targets(paths, guard, address, filter.as_ref(), &links)
    })?;
    // The index's rule, so the page and the explorer agree; the rendered
    // headings stand in until the note is indexed.
    let title = vulcan_core::indexed_note_title(paths, &source.path)
        .map_err(|error| McpMethodError::tool(error.to_string()))?
        .unwrap_or_else(|| {
            vulcan_core::note_title(
                None,
                rendered
                    .headings
                    .iter()
                    .find(|heading| heading.level == 1)
                    .map(|heading| heading.text.as_str()),
                &source.path,
            )
        });
    // A drawing note (the Excalidraw plugin's rule) also opens in the
    // drawing view.
    let drawing_href = (source.path.to_ascii_lowercase().ends_with(".excalidraw.md")
        || source
            .frontmatter
            .as_ref()
            .is_some_and(|frontmatter| frontmatter.get("excalidraw-plugin").is_some()))
    .then(|| {
        format!(
            "{}{}/d/{}",
            address.base,
            encode_segment(address.vault),
            encode_path(&source.path)
        )
    });
    Ok(json!({
        "path": source.path,
        "site": reader.site.site.name,
        "outside": reader.site.outside(&source.path),
        "title": title.title,
        "h1_is_title": title.h1_is_title,
        "headings": rendered.headings,
        "html": rendered.html,
        "drawing_href": drawing_href,
        "frontmatter": source.frontmatter,
        "content_hash": source.content_hash,
        "diagnostics": rendered.diagnostics,
        "outline": outline.sections,
        "links": links.links,
        "backlinks": backlinks.backlinks,
        "info": info,
    }))
}

/// The answer for a folder that is missing, hidden or outside the site,
/// all alike.
fn no_folder(folder: &str) -> Refusal {
    Refusal::Response(Box::new(WebApiResponse::error(
        404,
        "not_found",
        format!("no folder `{folder}`"),
    )))
}

/// `path` NFC-normalised: folder pages compare paths so, as
/// `contains_path` does, and a folder name decomposed on disk (macOS)
/// matches its composed spelling.
fn nfc(path: &str) -> String {
    use unicode_normalization::UnicodeNormalization as _;
    if path.is_ascii() {
        path.to_string()
    } else {
        path.nfc().collect()
    }
}

/// A folder of the site as its folder page shows it: the folder note's
/// page (per the vault's `folder_notes` convention, when it is one of the
/// site's pages the reader may read) and the folder's children among those
/// pages. `folder` empty is the site's root; a folder outside the root, or
/// holding no page, is absent.
fn folder(reader: &Reader<'_>, folder: &str) -> Result<Value, Refusal> {
    let root = nfc(reader.site.site.definition.root.trim_matches('/'));
    let folder = match folder.trim_matches('/') {
        "" => root.clone(),
        folder => nfc(folder),
    };
    let absent = || no_folder(&folder);
    if !(root.is_empty() || folder == root || folder.starts_with(&format!("{root}/"))) {
        return Err(absent());
    }
    let listed = vulcan_core::list_note_identities_with_filter(
        reader.paths,
        reader.site.listing()?.as_ref(),
    )
    .map_err(|error| McpMethodError::tool(error.to_string()))?;
    // Each page by its normalised path, which the listing below uses; the
    // stored path is what is read.
    let pages = listed
        .iter()
        .map(|page| (nfc(&page.path), page.path.as_str()))
        .collect::<std::collections::BTreeMap<_, _>>();
    let prefix = if folder.is_empty() {
        String::new()
    } else {
        format!("{folder}/")
    };
    if folder != root && !pages.keys().any(|path| path.starts_with(&prefix)) {
        return Err(absent());
    }
    let titles = vulcan_core::indexed_note_titles(reader.paths)
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    let conventions = vulcan_core::load_vault_config(reader.paths)
        .config
        .folder_notes;
    let page = |path: &str| pages.get(&nfc(path)).copied();
    let title_of = |path: &str| {
        titles.get(path).map_or_else(
            || vulcan_core::note_title(None, None, path).title,
            |title| title.title.clone(),
        )
    };
    let folder_note = conventions
        .note_path_for_folder(&folder)
        .and_then(|path| page(&path));
    let mut folders = std::collections::BTreeMap::<&str, usize>::new();
    let mut notes = Vec::new();
    for (path, stored) in &pages {
        let Some(rest) = path.strip_prefix(&prefix) else {
            continue;
        };
        match rest.split_once('/') {
            Some((child, _)) => *folders.entry(child).or_default() += 1,
            None => notes.push(*stored),
        }
    }
    let folders = folders
        .into_iter()
        .map(|(name, count)| {
            let path = format!("{prefix}{name}");
            let note = conventions
                .note_path_for_folder(&path)
                .and_then(|note| page(&note));
            json!({
                "path": path,
                "name": name,
                "title": note.map_or_else(|| name.to_string(), title_of),
                "note": note,
                "count": count,
            })
        })
        .collect::<Vec<_>>();
    // A folder's own note is its page's body, and a child folder's note
    // (placed next to it) stands for that folder: neither is listed twice.
    let notes = notes
        .into_iter()
        .filter(|path| {
            Some(*path) != folder_note
                && conventions.folder_for_note_path(path).is_none_or(|child| {
                    let child = nfc(&child);
                    !folders.iter().any(|entry| entry["path"] == child)
                })
        })
        .map(|path| json!({ "path": path, "title": title_of(path) }))
        .collect::<Vec<_>>();
    let body = match folder_note {
        Some(path) => Some(note(reader, path)?),
        None => None,
    };
    let name = folder.rsplit('/').next().unwrap_or(&folder);
    let title = match &body {
        Some(body) => body["title"].as_str().unwrap_or(name).to_string(),
        None if folder == root => reader.site.site.title(),
        None => name.to_string(),
    };
    Ok(json!({
        "path": folder,
        "site": reader.site.site.name,
        "title": title,
        "note": body,
        "folders": folders,
        "notes": notes,
    }))
}

/// About how much Markdown a hover preview shows, in characters.
const PREVIEW_BUDGET: usize = 600;

/// The start of a note, or of one heading's section, rendered with app
/// links for a hover preview: whole blocks up to [`PREVIEW_BUDGET`].
fn preview(reader: &Reader<'_>, path: &str, heading: Option<&str>) -> Result<Value, Refusal> {
    let (paths, guard, address) = (reader.paths, reader.guard, reader.address);
    let source = mcp_read_tools::note_get(
        paths,
        guard,
        &arguments::<McpNoteGetArgs>(json!({ "note": path, "raw": true }))?,
    )?;
    // Comments go before the section is chosen and cut: either can separate
    // a comment from its closing marker. Line breaks stay, so sections do too.
    let visible = vulcan_core::strip_comments(&source.content);
    let parsed =
        vulcan_core::parse_document(&visible, &vulcan_core::load_vault_config(paths).config);
    let mut scope = vulcan_core::NoteReadOptions {
        no_frontmatter: true,
        ..vulcan_core::NoteReadOptions::default()
    };
    if let Some(wanted) = heading.filter(|heading| !heading.trim().is_empty()) {
        let outline = vulcan_core::outline_note(&visible, &parsed);
        match preview_scope(&outline.sections, &outline.block_refs, wanted) {
            (Some("section_id"), id) => scope.section_id = Some(id),
            (Some(_), id) => scope.block_ref = Some(id),
            (None, _) => {}
        }
    }
    let selection = vulcan_core::read_note(&visible, &parsed, &scope)
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    let (excerpt, truncated) = leading_blocks(&selection.content, PREVIEW_BUDGET);
    let filter = reader.site.filter()?;
    let rendered = reader.render("preview", &source.path, &excerpt, || {
        let links = vulcan_core::query_links_with_filter(paths, &source.path, filter.as_ref())
            .map_err(|error| McpMethodError::tool(error.to_string()))?;
        link_targets(paths, guard, address, filter.as_ref(), &links)
    })?;
    Ok(json!({
        "path": source.path,
        "outside": reader.site.outside(&source.path),
        "heading": heading,
        "html": rendered.html,
        "truncated": truncated,
    }))
}

/// The part of a note a preview of `wanted` shows, as a note read's
/// argument: the heading of that text, else the heading or block a link
/// fragment (`#later-on`, `#^block`) names; the whole note when none does.
fn preview_scope(
    sections: &[vulcan_core::NoteOutlineSection],
    block_refs: &[vulcan_core::NoteOutlineBlockRef],
    wanted: &str,
) -> (Option<&'static str>, String) {
    let wanted = wanted.trim();
    let fragment = wanted.trim_start_matches('^');
    let heading = |matches: &dyn Fn(&str) -> bool| {
        sections
            .iter()
            .find(|section| section.heading.as_deref().is_some_and(matches))
    };
    if let Some(section) = heading(&|text| text == wanted)
        .or_else(|| heading(&|text| vulcan_core::slugify_fragment(text) == wanted))
    {
        return (Some("section_id"), section.id.clone());
    }
    match block_refs
        .iter()
        .find(|block| block.id == fragment || vulcan_core::slugify_fragment(&block.id) == fragment)
    {
        Some(block) => (Some("block_ref"), block.id.clone()),
        None => (None, String::new()),
    }
}

/// The leading Markdown blocks of `source` (split at blank lines outside
/// fenced code) while they fit in about `budget` characters, always at
/// least the first; a first block far over the budget is cut at a line,
/// closing a fence the cut leaves open. Whether anything was left out
/// comes second.
fn leading_blocks(source: &str, budget: usize) -> (String, bool) {
    let mut blocks = Vec::new();
    let mut block = String::new();
    let mut fence = None;
    for line in source.lines() {
        fence = next_fence(fence, line);
        if fence.is_none() && line.trim().is_empty() {
            if !block.is_empty() {
                blocks.push(std::mem::take(&mut block));
            }
            continue;
        }
        block.push_str(line);
        block.push('\n');
    }
    if !block.is_empty() {
        blocks.push(block);
    }
    let mut excerpt = String::new();
    let mut used = 0;
    for (index, block) in blocks.iter().enumerate() {
        let size = block.chars().count();
        if index > 0 && used + size > budget {
            return (excerpt, true);
        }
        if index == 0 && size > budget * 2 {
            let mut fence = None;
            for line in block.lines() {
                if used > budget {
                    if let Some(marker) = fence {
                        excerpt.push_str(marker);
                        excerpt.push('\n');
                    }
                    return (excerpt, true);
                }
                fence = next_fence(fence, line);
                excerpt.push_str(line);
                excerpt.push('\n');
                used += line.chars().count() + 1;
            }
            continue;
        }
        if index > 0 {
            excerpt.push('\n');
        }
        excerpt.push_str(block);
        used += size;
    }
    (excerpt, false)
}

/// The fence open after `line`, given the one open before it.
fn next_fence(open: Option<&'static str>, line: &str) -> Option<&'static str> {
    let trimmed = line.trim_start();
    let marker = ["```", "~~~"]
        .into_iter()
        .find(|marker| trimmed.starts_with(marker));
    match (open, marker) {
        (None, Some(marker)) => Some(marker),
        (Some(open), Some(marker)) if open == marker => None,
        (open, _) => open,
    }
}

/// Links to every readable note and tag, and to the attachments this note
/// links, as app addresses.
fn link_targets(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    address: WebAppAddress<'_>,
    filter: Option<&vulcan_core::PermissionFilter>,
    links: &vulcan_core::OutgoingLinksReport,
) -> Result<HtmlLinkTargets, McpMethodError> {
    let vault = format!("{}{}", address.base, encode_segment(address.vault));
    let folder_notes = vulcan_core::load_vault_config(paths).config.folder_notes;
    let mut note_hrefs = HashMap::new();
    for identity in vulcan_core::list_note_identities_with_filter(paths, filter)
        .map_err(|error| McpMethodError::tool(error.to_string()))?
    {
        let href = format!("{vault}/n/{}", encode_path(&identity.path));
        for alias in crate::site::note_route_aliases(&identity.path, &folder_notes) {
            note_hrefs.insert(alias, href.clone());
        }
    }
    let tag_hrefs = vulcan_core::list_tags_with_filter(paths, filter)
        .map_err(|error| McpMethodError::tool(error.to_string()))?
        .into_iter()
        .map(|tag| {
            let bare = tag.name.trim_start_matches('#').to_string();
            let href = format!("{vault}/tags/{}", encode_path(&bare));
            (tag.name, href)
        })
        .collect();
    let asset_hrefs = links
        .links
        .iter()
        .filter_map(|link| link.resolved_target_path.as_ref())
        .filter(|target| !note_hrefs.contains_key(*target) && guard.check_read_path(target).is_ok())
        .map(|target| {
            // A canvas opens in the canvas view, a drawing in the drawing
            // view, any other file as itself.
            let href = if canvas::is_canvas_path(target) {
                format!("{vault}/c/{}", encode_path(target))
            } else if excalidraw::is_drawing_name(target) {
                format!("{vault}/d/{}", encode_path(target))
            } else {
                format!(
                    "{}api/{}/files/{}",
                    address.base,
                    encode_segment(address.vault),
                    encode_path(target)
                )
            };
            (target.clone(), href)
        })
        .collect();
    Ok(HtmlLinkTargets {
        note_hrefs,
        asset_hrefs,
        tag_hrefs,
    })
}

/// The properties of the site's pages the profile may read (`filter`):
/// every key with the number of notes using it, or, given `key`, that
/// key's values with the notes holding each.
fn properties(
    paths: &VaultPaths,
    filter: Option<&vulcan_core::PermissionFilter>,
    key: Option<&str>,
) -> Result<Value, McpMethodError> {
    let failed = |error: vulcan_core::PropertyError| McpMethodError::tool(error.to_string());
    match key.filter(|key| !key.is_empty()) {
        None => {
            let mut keys =
                vulcan_core::list_properties_with_filter(paths, filter).map_err(failed)?;
            // Configured types are listed even where no note uses them.
            keys.retain(|entry| entry.count > 0);
            Ok(json!({ "properties": keys }))
        }
        Some(key) => {
            let values = vulcan_core::list_property_values_with_filter(paths, key, filter)
                .map_err(failed)?;
            Ok(json!({ "key": key, "values": values }))
        }
    }
}

/// How far from `around` a local graph reaches by default, and at most.
const GRAPH_DEFAULT_DEPTH: usize = 1;
const GRAPH_MAX_DEPTH: usize = 3;

/// The link graph of the site's pages the profile may read, in the schema of a
/// site's `assets/graph.json` with app addresses: all of it, or the notes
/// within `depth` links (either way) of the note `around`.
fn graph(reader: &Reader<'_>, query: &Query) -> Result<Value, Refusal> {
    let (paths, guard, address) = (reader.paths, reader.guard, reader.address);
    let depth = match query.get("depth") {
        Some(depth) => depth
            .parse::<usize>()
            .ok()
            .filter(|depth| (1..=GRAPH_MAX_DEPTH).contains(depth))
            .ok_or_else(|| {
                McpMethodError::invalid_argument(
                    format!("`depth` is a number from 1 to {GRAPH_MAX_DEPTH}"),
                    Some("depth".to_string()),
                )
            })?,
        None => GRAPH_DEFAULT_DEPTH,
    };
    let center = match query.get("around").filter(|around| !around.is_empty()) {
        Some(around) => Some(
            mcp_read_tools::note_info(
                paths,
                guard,
                &McpNoteInfoArgs {
                    note: around.to_string(),
                },
            )?
            .path,
        ),
        None => None,
    };
    let graph = vulcan_core::export_graph_with_filter(paths, reader.site.listing()?.as_ref())
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    let reach = center
        .as_deref()
        .map(|center| neighbourhood(&graph.edges, center, depth));
    let vault = format!("{}{}", address.base, encode_segment(address.vault));
    let mut schema = crate::site::graph_schema(graph, |path| {
        if reach.as_ref().is_some_and(|reach| !reach.contains(path)) {
            return None;
        }
        let name = path.rsplit('/').next().unwrap_or(path);
        let title = name.strip_suffix(".md").unwrap_or(name).to_string();
        Some((title, format!("{vault}/n/{}", encode_path(path))))
    });
    schema["around"] = json!(center);
    Ok(schema)
}

/// The notes within `depth` links of `center`, following links either way.
fn neighbourhood(
    edges: &[vulcan_core::GraphExportEdge],
    center: &str,
    depth: usize,
) -> std::collections::HashSet<String> {
    let mut adjacent = HashMap::<&str, Vec<&str>>::new();
    for edge in edges {
        adjacent.entry(&edge.source).or_default().push(&edge.target);
        adjacent.entry(&edge.target).or_default().push(&edge.source);
    }
    let mut reached = std::collections::HashSet::from([center.to_string()]);
    let mut frontier = vec![center];
    for _ in 0..depth {
        let mut next = Vec::new();
        for path in frontier {
            for &neighbour in adjacent.get(path).into_iter().flatten() {
                if reached.insert(neighbour.to_string()) {
                    next.push(neighbour);
                }
            }
        }
        frontier = next;
    }
    reached
}

/// A vault file the profile may read. Kinds that could run script in the
/// app's origin (HTML, SVG, anything unknown) are always downloads.
fn attachment(paths: &VaultPaths, guard: &ProfilePermissionGuard, path: &str) -> WebApiResponse {
    let Some(path) = decode_path(path) else {
        return WebApiResponse::error(400, "invalid_argument", "not a vault path");
    };
    if guard.check_read_path(&path).is_err() {
        return WebApiResponse::error(404, "not_found", format!("no file `{path}`"));
    }
    let Ok(bytes) = std::fs::read(paths.vault_root().join(&path)) else {
        return WebApiResponse::error(404, "not_found", format!("no file `{path}`"));
    };
    let (media_type, inline) = attachment_type(&path);
    WebApiResponse {
        status: 200,
        body: Value::Null,
        file: Some(WebApiFile {
            media_type,
            bytes,
            inline,
            name: path.rsplit('/').next().unwrap_or(&path).to_string(),
        }),
        log: None,
    }
}

/// A vault-relative path with no parent, root or empty segments.
fn decode_path(encoded: &str) -> Option<String> {
    percent_decode(encoded).filter(|decoded| is_vault_path(decoded))
}

/// Whether `path` is vault-relative with no parent, root or empty segments.
fn is_vault_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.contains('\0')
        && path
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

/// Percent-decodes one address component (`+` stays `+`); `None` when it
/// is malformed or not UTF-8.
#[must_use]
pub fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = value.get(index + 1..index + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn attachment_type(path: &str) -> (&'static str, bool) {
    let extension = path
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase());
    match extension.as_deref() {
        Some("png") => ("image/png", true),
        Some("jpg" | "jpeg") => ("image/jpeg", true),
        Some("gif") => ("image/gif", true),
        Some("webp") => ("image/webp", true),
        Some("avif") => ("image/avif", true),
        Some("bmp") => ("image/bmp", true),
        Some("mp3") => ("audio/mpeg", true),
        Some("ogg") => ("audio/ogg", true),
        Some("wav") => ("audio/wav", true),
        Some("m4a") => ("audio/mp4", true),
        Some("mp4") => ("video/mp4", true),
        Some("webm") => ("video/webm", true),
        Some("pdf") => ("application/pdf", true),
        Some("txt" | "md") => ("text/plain; charset=utf-8", false),
        _ => ("application/octet-stream", false),
    }
}

/// Tool arguments built the way an MCP call's are, so defaults match.
fn arguments<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, McpMethodError> {
    serde_json::from_value(value).map_err(|error| McpMethodError::invalid_params(error.to_string()))
}

fn from_method_error(error: &McpMethodError) -> WebApiResponse {
    let (message, code) = match error {
        McpMethodError::JsonRpc { code, message, .. } => (
            message.as_str(),
            (*code == -32602).then_some("invalid_argument"),
        ),
        McpMethodError::Tool {
            message,
            structured,
        } => (
            message.as_str(),
            structured
                .as_ref()
                .and_then(|value| value.pointer("/error/code"))
                .and_then(Value::as_str),
        ),
    };
    let lower = message.to_ascii_lowercase();
    match code {
        Some("invalid_argument") => WebApiResponse::error(400, "invalid_argument", message),
        Some("ambiguous") => WebApiResponse::error(409, "ambiguous", message),
        Some("index_missing") => WebApiResponse::error(503, "index_missing", message),
        // Outside the read paths reads as absent, as in search and links.
        Some("not_found" | "permission_denied") => WebApiResponse::error(404, "not_found", message),
        Some(other) => WebApiResponse::error(500, other, message),
        None if lower.contains("permission")
            || lower.contains("not allowed")
            || lower.contains("not found")
            || lower.contains("no note") =>
        {
            WebApiResponse::error(404, "not_found", message)
        }
        None => WebApiResponse::error(500, "failed", message),
    }
}

/// One path segment, percent-encoded for an app address.
fn encode_segment(segment: &str) -> String {
    url::form_urlencoded::byte_serialize(segment.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
}

/// A vault path, each segment percent-encoded and `/` kept.
fn encode_path(path: &str) -> String {
    path.split('/')
        .map(encode_segment)
        .collect::<Vec<_>>()
        .join("/")
}

struct Query(Vec<(String, String)>);

impl Query {
    fn parse(raw: &str) -> Self {
        Self(
            url::form_urlencoded::parse(raw.as_bytes())
                .into_owned()
                .collect(),
        )
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }
}

mod canvas;
mod editor;
mod excalidraw;
mod history;
pub mod live;
mod manage;
mod search;
pub mod sites;
pub mod universe;
pub mod work;

#[cfg(test)]
mod canvas_tests;
#[cfg(test)]
mod editor_tests;
#[cfg(test)]
mod excalidraw_tests;
#[cfg(test)]
mod history_tests;
#[cfg(test)]
mod manage_tests;
#[cfg(test)]
mod search_tests;
#[cfg(test)]
mod shell_tests;
#[cfg(test)]
mod site_tests;
#[cfg(test)]
mod tests;
