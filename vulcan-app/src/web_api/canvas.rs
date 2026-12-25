//! Canvases in the web app (`docs/specs/web-app.md` §8.3, roadmap 18.5):
//! the JSON Canvas files a reader may read, and one canvas parsed and
//! resolved for the canvas view.
//!
//! A canvas is read under the profile like any vault file. Its text nodes
//! are rendered as notes are, and a file node shows the note it names
//! only when the reader may read that note: an unreadable file reads as
//! absent (`unavailable`), the same as a missing one, so a canvas does not
//! reveal which hidden notes exist.

use serde_json::{json, Value};
use vulcan_core::canvas::{parse_canvas, CanvasNode};
use vulcan_core::{HtmlRenderOptions, PermissionGuard as _, VaultHtmlRenderer};

use super::{
    decode_path, encode_path, encode_segment, is_vault_path, link_targets, preview, Reader,
    Refusal, WebApiResponse,
};
use crate::mcp_protocol::McpMethodError;

/// Whether `path` names a JSON Canvas file.
pub(super) fn is_canvas_path(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("canvas"))
}

/// A canvas's title: its file name without `.canvas`.
pub(super) fn canvas_title(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".canvas").unwrap_or(name)
}

/// The canvases and `.excalidraw` drawings the reader may read that the
/// site shows (those under its root), with their titles and kinds, for
/// the explorer and `canvas`. Drawing notes (`.excalidraw.md`) are notes
/// and listed as notes.
pub(super) fn readable_canvases(reader: &Reader<'_>) -> Result<Vec<Value>, Refusal> {
    let root = reader.site.site.definition.root.trim_matches('/');
    let prefix = format!("{root}/");
    let under_root = |path: &str| root.is_empty() || path.starts_with(&prefix);
    let mut listed: Vec<Value> = vulcan_core::list_canvas_paths(reader.paths)
        .map_err(|error| McpMethodError::tool(error.to_string()))?
        .into_iter()
        .filter(|path| under_root(path))
        .filter(|path| reader.guard.check_read_path(path).is_ok())
        .map(|path| json!({ "title": canvas_title(&path), "path": path, "kind": "canvas" }))
        .collect();
    let drawings = crate::canvas::list_canvases(reader.paths, reader.guard)
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    listed.extend(
        drawings
            .into_iter()
            .filter(|item| item.kind == vulcan_core::canvas_query::CanvasKind::Excalidraw)
            .filter(|item| item.path.to_ascii_lowercase().ends_with(".excalidraw"))
            .filter(|item| under_root(&item.path))
            .filter(|item| reader.guard.check_read_path(&item.path).is_ok())
            .map(|item| {
                json!({
                    "title": super::excalidraw::drawing_title(&item.path),
                    "path": item.path,
                    "kind": "drawing",
                })
            }),
    );
    listed.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    Ok(listed)
}

fn absent(path: &str) -> Refusal {
    Refusal::Response(Box::new(WebApiResponse::error(
        404,
        "not_found",
        format!("no canvas `{path}`"),
    )))
}

/// One canvas as the canvas view draws it: its nodes in z-order, each text
/// node with its rendered HTML, each file node with what it refers to
/// resolved for this reader, and its edges.
pub(super) fn canvas(reader: &Reader<'_>, encoded: &str) -> Result<Value, Refusal> {
    let (paths, guard, address) = (reader.paths, reader.guard, reader.address);
    let Some(path) = decode_path(encoded).filter(|path| is_canvas_path(path)) else {
        return Err(absent(encoded));
    };
    if guard.check_read_path(&path).is_err() {
        return Err(absent(&path));
    }
    let Ok(content) = std::fs::read_to_string(paths.vault_root().join(&path)) else {
        return Err(absent(&path));
    };
    let parsed = parse_canvas(&content).map_err(|error| {
        Refusal::Response(Box::new(WebApiResponse::error(
            422,
            "invalid_canvas",
            format!("`{path}` is not a valid canvas: {error}"),
        )))
    })?;
    let filter = reader.site.filter()?;
    let no_links = vulcan_core::OutgoingLinksReport {
        note_path: path.clone(),
        matched_by: vulcan_core::NoteMatchKind::Path,
        links: Vec::new(),
    };
    let targets = link_targets(paths, guard, address, filter.as_ref(), &no_links)?;
    let titles = vulcan_core::indexed_note_titles(paths)
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    let renderer = VaultHtmlRenderer::load_with_guard(paths, Some(guard));
    let profile = guard.profile_name();
    let vault = format!("{}{}", address.base, encode_segment(address.vault));
    let file_href = |target: &str| {
        format!(
            "{}api/{}/files/{}",
            address.base,
            encode_segment(address.vault),
            encode_path(target)
        )
    };
    let readable_file = |target: &str| {
        is_vault_path(target)
            && guard.check_read_path(target).is_ok()
            && paths.vault_root().join(target).is_file()
    };
    let mut nodes = Vec::with_capacity(parsed.nodes.len());
    for node in &parsed.nodes {
        let mut value =
            serde_json::to_value(node).map_err(|error| McpMethodError::tool(error.to_string()))?;
        match node {
            CanvasNode::Text { text, .. } => {
                let text_html = renderer.render(
                    text,
                    &HtmlRenderOptions {
                        source_path: Some(&path),
                        guard: Some(guard),
                        permission_profile: Some(profile),
                        full_document: false,
                        link_targets: Some(&targets),
                        dataview_js_policy: vulcan_core::vault_dataview_js_policy(paths, None),
                        quiet_embed_failures: true,
                        ..HtmlRenderOptions::default()
                    },
                );
                value["html"] = json!(text_html.html);
            }
            CanvasNode::File { file, subpath, .. } => {
                let heading = subpath
                    .as_deref()
                    .map(|subpath| subpath.trim_start_matches('#'))
                    .filter(|heading| !heading.is_empty());
                value["ref"] =
                    file_ref(reader, file, heading, &targets, &titles, &vault, &file_href);
            }
            CanvasNode::Group { background, .. } => {
                let background = background.as_deref().map(|bg| bg.trim_start_matches('/'));
                if let Some(background) = background.filter(|bg| readable_file(bg)) {
                    value["background_href"] = json!(file_href(background));
                }
            }
            CanvasNode::Link { .. } => {}
        }
        nodes.push(value);
    }
    Ok(json!({
        "path": path,
        "title": canvas_title(&path),
        "site": reader.site.site.name,
        "nodes": nodes,
        "edges": parsed.edges,
    }))
}

/// What a file node shows: a readable note's title and the start of it
/// (or of the heading `subpath` names) with its app address; another
/// readable file's address and whether a browser shows it in place; for
/// anything else, only that it is unavailable.
fn file_ref(
    reader: &Reader<'_>,
    file: &str,
    heading: Option<&str>,
    targets: &vulcan_core::HtmlLinkTargets,
    titles: &std::collections::HashMap<String, vulcan_core::NoteTitle>,
    vault: &str,
    file_href: &dyn Fn(&str) -> String,
) -> Value {
    let (paths, guard) = (reader.paths, reader.guard);
    let unavailable = || json!({ "status": "unavailable" });
    let target = file.trim_start_matches('/');
    if !is_vault_path(target) || guard.check_read_path(target).is_err() {
        return unavailable();
    }
    let is_note = std::path::Path::new(target)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"));
    if is_note {
        // The notes the reader may read are those it has links to.
        if !targets.note_hrefs.contains_key(target) {
            return unavailable();
        }
        let Ok(shown) = preview(reader, target, heading) else {
            return unavailable();
        };
        let title = titles.get(target).map_or_else(
            || vulcan_core::note_title(None, None, target).title,
            |title| title.title.clone(),
        );
        return json!({
            "status": "note",
            "path": target,
            "title": title,
            "heading": heading,
            "href": format!("{vault}/n/{}", encode_path(target)),
            "html": shown["html"],
            "truncated": shown["truncated"],
            "outside": shown["outside"],
        });
    }
    if !paths.vault_root().join(target).is_file() {
        return unavailable();
    }
    let name = target.rsplit('/').next().unwrap_or(target).to_string();
    let (media_type, inline) = super::attachment_type(target);
    let (status, title, href) = if is_canvas_path(target) {
        (
            "canvas",
            canvas_title(target).to_string(),
            format!("{vault}/c/{}", encode_path(target)),
        )
    } else if super::excalidraw::is_drawing_name(target) {
        (
            "drawing",
            super::excalidraw::drawing_title(target).to_string(),
            format!("{vault}/d/{}", encode_path(target)),
        )
    } else {
        ("file", name, file_href(target))
    };
    json!({
        "status": status,
        "path": target,
        "title": title,
        "href": href,
        "media_type": media_type,
        "image": inline && media_type.starts_with("image/"),
    })
}
