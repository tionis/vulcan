//! The web app's wiki API (`docs/specs/web-app.md` §8): reads of one vault
//! under one permission profile, shaped for the app.
//!
//! Every handler is an adapter over a guarded read the CLI, the MCP tools
//! and the REST API share, so a note outside the profile's read paths is
//! absent here as everywhere else. Notes are rendered by the shared HTML
//! renderer with links pointing at the app's own routes.

use std::collections::HashMap;

use serde_json::{json, Value};
use vulcan_core::{
    resolve_permission_profile, HtmlLinkTargets, HtmlRenderOptions, PermissionGuard as _,
    ProfilePermissionGuard, VaultHtmlRenderer, VaultPaths,
};

use crate::mcp_protocol::{
    McpMethodError, McpNoteGetArgs, McpNoteInfoArgs, McpNoteOutlineArgs, McpSearchArgs,
};
use crate::mcp_read_tools;
use crate::routed::render::RetainedRenders;
use sites::SiteScope;

/// One request below `app/api/<vault>/`.
#[derive(Debug, Clone, Copy)]
pub struct WebApiRequest<'a> {
    pub method: &'a str,
    /// The path after the vault, such as `note` or `tags/project`.
    pub route: &'a str,
    /// The raw query string.
    pub query: &'a str,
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
}

impl WebApiResponse {
    fn ok(body: Value) -> Self {
        Self {
            status: 200,
            body,
            file: None,
        }
    }

    #[must_use]
    pub fn error(status: u16, code: &str, message: impl Into<String>) -> Self {
        Self {
            status,
            body: json!({ "error": { "code": code, "message": message.into() } }),
            file: None,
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

/// [`handle_web_api`] in a long-lived host that keeps `renders` for the
/// vault, where site pages are cached per (site, profile, store clock).
#[must_use]
pub fn handle_web_api_retained(
    paths: &VaultPaths,
    profile: Option<&str>,
    address: WebAppAddress<'_>,
    request: &WebApiRequest<'_>,
    renders: Option<&RetainedRenders>,
) -> WebApiResponse {
    if request.method != "GET" {
        return WebApiResponse::error(405, "method_not_allowed", "the wiki API only reads");
    }
    let guard = match resolve_permission_profile(paths, profile) {
        Ok(selection) => ProfilePermissionGuard::new(paths, selection),
        Err(error) => return WebApiResponse::error(403, "permission_denied", error.to_string()),
    };
    let query = Query::parse(request.query);
    let route = request.route.trim_matches('/');
    // Files and history are reads of one file under the profile, which a
    // site does not narrow.
    if let Some(file) = route.strip_prefix("files/") {
        return attachment(paths, &guard, file);
    }
    let scope = if route == "history" {
        SiteScope::all()
    } else {
        match SiteScope::resolve(paths, &guard, query.get("site"), renders) {
            Ok(scope) => scope,
            Err(response) => return response,
        }
    };
    let reader = Reader {
        paths,
        guard: &guard,
        address,
        scope: &scope,
        universe: std::cell::OnceCell::new(),
    };
    match reader.route(route, &query) {
        Ok(body) => WebApiResponse::ok(body),
        Err(Refusal::Response(response)) => response,
        Err(Refusal::Method(error)) => from_method_error(&error),
    }
}

/// Why a route gave no body.
enum Refusal {
    Response(WebApiResponse),
    Method(McpMethodError),
}

impl From<McpMethodError> for Refusal {
    fn from(error: McpMethodError) -> Self {
        Self::Method(error)
    }
}

/// One reader of one vault through one site.
struct Reader<'a> {
    paths: &'a VaultPaths,
    guard: &'a ProfilePermissionGuard,
    address: WebAppAddress<'a>,
    scope: &'a SiteScope,
    /// The notes the reader may read, loaded on first use.
    universe: std::cell::OnceCell<Option<std::sync::Arc<std::collections::BTreeSet<String>>>>,
}

impl Reader<'_> {
    /// The filter every read of this reader goes through: the profile's,
    /// with notes judged by the universe so `tag:` rules and policy hooks
    /// hold for listings, links and backlinks; `None` when it restricts
    /// nothing.
    fn filter(&self) -> Result<Option<vulcan_core::PermissionFilter>, McpMethodError> {
        if let Some(notes) = self.universe.get() {
            return Ok(universe::universe_filter(self.guard, notes.as_ref()));
        }
        let notes = universe::readable_notes(self.paths, self.guard)
            .map_err(|error| McpMethodError::tool(error.to_string()))?;
        let notes = self.universe.get_or_init(|| notes);
        Ok(universe::universe_filter(self.guard, notes.as_ref()))
    }

    /// The filter listings use: the site's pages, else the universe.
    fn listing(&self) -> Result<Option<vulcan_core::PermissionFilter>, McpMethodError> {
        match self.scope.listing_filter(self.guard) {
            Some(filter) => Ok(Some(filter)),
            None => self.filter(),
        }
    }

    fn route(&self, route: &str, query: &Query) -> Result<Value, Refusal> {
        let (paths, guard, scope) = (self.paths, self.guard, self.scope);
        let required = |key: &str| {
            query.get(key).ok_or_else(|| {
                Refusal::Response(WebApiResponse::error(
                    400,
                    "invalid_argument",
                    format!("`{key}` is required"),
                ))
            })
        };
        let listing = self.listing()?;
        let failed = |error: vulcan_core::GraphQueryError| McpMethodError::tool(error.to_string());
        Ok(match route {
            "notes" => notes(self)?,
            "note" => note(self, required("path")?)?,
            "preview" => preview(self, required("path")?, query.get("heading"))?,
            "search" => search(paths, guard, scope, query)?,
            "graph" => graph(self, query)?,
            "properties" => properties(paths, listing.as_ref(), query.get("key"))?,
            "history" => history(paths, guard, required("path")?, query)?,
            "tags" => vulcan_core::list_tags_with_filter(paths, listing.as_ref())
                .map(|tags| json!({ "tags": tags }))
                .map_err(failed)?,
            tag if tag.starts_with("tags/") => {
                vulcan_core::list_tagged_note_identities_with_filter(
                    paths,
                    &tag["tags/".len()..],
                    listing.as_ref(),
                )
                .map(|notes| json!({ "notes": notes }))
                .map_err(failed)?
            }
            _ => {
                return Err(Refusal::Response(WebApiResponse::error(
                    404,
                    "not_found",
                    format!("no wiki API `{route}`"),
                )));
            }
        })
    }
}

/// The site's pages the profile may read, for the folder tree and
/// completion, with the site and its home.
fn notes(reader: &Reader<'_>) -> Result<Value, McpMethodError> {
    let (paths, scope) = (reader.paths, reader.scope);
    let mut notes = vulcan_core::list_note_identities_with_filter(paths, reader.filter()?.as_ref())
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    notes.retain(|note| scope.contains(&note.path));
    let site = scope.summary(notes.iter().map(|note| note.path.as_str()));
    Ok(json!({ "notes": notes, "site": site }))
}

/// A note as the app shows it: rendered HTML with app links, properties,
/// outline, links, backlinks and file facts.
fn note(reader: &Reader<'_>, path: &str) -> Result<Value, McpMethodError> {
    let (paths, guard, address) = (reader.paths, reader.guard, reader.address);
    let profile = guard.profile_name();
    let source = mcp_read_tools::note_get(
        paths,
        guard,
        &arguments::<McpNoteGetArgs>(json!({ "note": path, "no_frontmatter": true, "raw": true }))?,
    )?;
    let filter = reader.filter()?;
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
    let targets = link_targets(paths, guard, address, filter.as_ref(), &links)?;
    let rendered = VaultHtmlRenderer::load_with_guard(paths, Some(guard)).render(
        &source.content,
        &HtmlRenderOptions {
            source_path: Some(&source.path),
            guard: Some(guard),
            permission_profile: Some(profile),
            full_document: false,
            link_targets: Some(&targets),
            dataview_js_policy: vulcan_core::vault_dataview_js_policy(paths, None),
            ..HtmlRenderOptions::default()
        },
    );
    Ok(json!({
        "path": source.path,
        "site": reader.scope.site.name,
        "outside": !reader.scope.contains(&source.path),
        "html": rendered.html,
        "frontmatter": source.frontmatter,
        "content_hash": source.content_hash,
        "diagnostics": rendered.diagnostics,
        "outline": outline.sections,
        "links": links.links,
        "backlinks": backlinks.backlinks,
        "info": info,
    }))
}

/// About how much Markdown a hover preview shows, in characters.
const PREVIEW_BUDGET: usize = 600;

/// The start of a note, or of one heading's section, rendered with app
/// links for a hover preview: whole blocks up to [`PREVIEW_BUDGET`].
fn preview(
    reader: &Reader<'_>,
    path: &str,
    heading: Option<&str>,
) -> Result<Value, McpMethodError> {
    let (paths, guard, address) = (reader.paths, reader.guard, reader.address);
    let profile = guard.profile_name();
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
    let filter = reader.filter()?;
    let links = vulcan_core::query_links_with_filter(paths, &source.path, filter.as_ref())
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    let targets = link_targets(paths, guard, address, filter.as_ref(), &links)?;
    let rendered = VaultHtmlRenderer::load_with_guard(paths, Some(guard)).render(
        &excerpt,
        &HtmlRenderOptions {
            source_path: Some(&source.path),
            guard: Some(guard),
            permission_profile: Some(profile),
            full_document: false,
            link_targets: Some(&targets),
            dataview_js_policy: vulcan_core::vault_dataview_js_policy(paths, None),
            ..HtmlRenderOptions::default()
        },
    );
    Ok(json!({
        "path": source.path,
        "outside": !reader.scope.contains(&source.path),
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
            (
                target.clone(),
                format!(
                    "{}api/{}/files/{}",
                    address.base,
                    encode_segment(address.vault),
                    encode_path(target)
                ),
            )
        })
        .collect();
    Ok(HtmlLinkTargets {
        note_hrefs,
        asset_hrefs,
        tag_hrefs,
    })
}

/// Full-text search over the site's pages: the site is a note-set filter
/// after the query is parsed, never the query's own `path:`.
fn search(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    scope: &SiteScope,
    query: &Query,
) -> Result<Value, McpMethodError> {
    let Some(text) = query.get("q").filter(|text| !text.trim().is_empty()) else {
        return Ok(json!({ "hits": [], "page": { "has_more": false } }));
    };
    let mut args = json!({ "query": text, "context_size": 1 });
    for key in ["mode", "tag", "path_prefix", "cursor"] {
        if let Some(value) = query.get(key) {
            args[key] = json!(value);
        }
    }
    if let Some(limit) = query.get("limit") {
        let limit = limit.parse::<usize>().map_err(|_| {
            McpMethodError::invalid_argument("`limit` is a number", Some("limit".to_string()))
        })?;
        args["limit"] = json!(limit);
    }
    mcp_read_tools::search_scoped(
        paths,
        guard,
        arguments::<McpSearchArgs>(args)?,
        scope.pages.as_deref(),
    )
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

/// How many commits a note's history lists by default, and at most.
const HISTORY_DEFAULT_LIMIT: usize = 20;
const HISTORY_MAX_LIMIT: usize = 100;

/// The recent commits that changed a readable note, newest first. Empty,
/// with the reason in `unavailable`, when the vault is not in a Git
/// repository or the profile has no Git access (as the MCP `git_log`
/// requires).
fn history(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    path: &str,
    query: &Query,
) -> Result<Value, McpMethodError> {
    let limit = match query.get("limit") {
        Some(limit) => limit
            .parse::<usize>()
            .ok()
            .filter(|limit| (1..=HISTORY_MAX_LIMIT).contains(limit))
            .ok_or_else(|| {
                McpMethodError::invalid_argument(
                    format!("`limit` is a number from 1 to {HISTORY_MAX_LIMIT}"),
                    Some("limit".to_string()),
                )
            })?,
        None => HISTORY_DEFAULT_LIMIT,
    };
    let path = mcp_read_tools::note_info(
        paths,
        guard,
        &McpNoteInfoArgs {
            note: path.to_string(),
        },
    )?
    .path;
    let unavailable = if guard.check_git().is_err() {
        Some("git_not_permitted")
    } else if !vulcan_core::is_git_repo(paths.vault_root()) {
        Some("not_a_repository")
    } else {
        None
    };
    let entries = match unavailable {
        Some(_) => Vec::new(),
        None => vulcan_core::git_log(paths.vault_root(), &path, limit)
            .map_err(|error| McpMethodError::tool(error.to_string()))?,
    };
    let entries = entries
        .into_iter()
        .map(|entry| {
            json!({
                "commit": entry.commit,
                "short": entry.commit.chars().take(12).collect::<String>(),
                "author": entry.author_name,
                "committed_at": entry.committed_at,
                "summary": entry.summary,
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({ "path": path, "entries": entries, "unavailable": unavailable }))
}

/// How far from `around` a local graph reaches by default, and at most.
const GRAPH_DEFAULT_DEPTH: usize = 1;
const GRAPH_MAX_DEPTH: usize = 3;

/// The link graph of the site's pages the profile may read, in the schema of a
/// site's `assets/graph.json` with app addresses: all of it, or the notes
/// within `depth` links (either way) of the note `around`.
fn graph(reader: &Reader<'_>, query: &Query) -> Result<Value, McpMethodError> {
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
    let graph = vulcan_core::export_graph_with_filter(paths, reader.listing()?.as_ref())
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
    }
}

/// A vault-relative path with no parent, root or empty segments.
fn decode_path(encoded: &str) -> Option<String> {
    let decoded = percent_decode(encoded)?;
    let valid = !decoded.is_empty()
        && !decoded.starts_with('/')
        && !decoded.contains('\\')
        && !decoded.contains('\0')
        && decoded
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..");
    valid.then_some(decoded)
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

pub mod live;
pub mod sites;
pub mod universe;

#[cfg(test)]
mod site_tests;
#[cfg(test)]
mod tests;
