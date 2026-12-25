//! Canvases and Excalidraw drawings an export carries (roadmap 18.7): the
//! `.canvas` and `.excalidraw` files its notes link, under the rule that
//! decides which attachments travel. ZIP exports write them beside the
//! attachments and list them in the manifest; JSON exports carry their
//! content.
//!
//! An export bound to a read filter carries what that reader may see: a
//! file node naming a file the filter hides becomes an empty text node
//! (its id and geometry kept, so edges stay valid), a hidden group
//! background is dropped, and links to hidden targets in text nodes and
//! drawing elements are removed, so the carried file reads as if the
//! hidden files did not exist. A canvas that cannot be parsed then is
//! left out rather than carried unread.

use super::{export_path_allowed, load_export_links_for_document_ids, ExportLinkRecord};
use crate::AppError;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeSet;
use vulcan_core::canvas_query::CanvasKind;
use vulcan_core::permissions::PermissionFilter;
use vulcan_core::{CacheDatabase, VaultPaths};

/// One canvas or drawing an export carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExportedCanvasDocument {
    pub document_path: String,
    /// `canvas` or `excalidraw`, as `vulcan canvas list` names them.
    pub kind: CanvasKind,
    /// The file as written, or as the export's reader may see it.
    pub content: String,
}

/// Whether `extension` (lowercase, as the cache stores it) is a canvas's or
/// a drawing file's.
pub(crate) fn is_canvas_extension(extension: &str) -> bool {
    matches!(extension, "canvas" | "excalidraw")
}

/// The canvases and drawings `links` (already filtered) resolve to, by
/// path, as `read_filter` lets them be seen.
pub(crate) fn carried_canvases(
    paths: &VaultPaths,
    links: &[ExportLinkRecord],
    read_filter: Option<&PermissionFilter>,
) -> Result<Vec<ExportedCanvasDocument>, AppError> {
    let carried = links
        .iter()
        .filter(|link| {
            link.resolved_target_extension
                .as_deref()
                .is_some_and(is_canvas_extension)
        })
        .filter_map(|link| link.resolved_target_path.clone())
        .collect::<BTreeSet<_>>();
    let mut documents = Vec::with_capacity(carried.len());
    for path in carried {
        let content =
            std::fs::read_to_string(paths.vault_root().join(&path)).map_err(AppError::operation)?;
        let kind = CanvasKind::of_path(&path);
        let content = match read_filter {
            None => Some(content),
            Some(filter) => visible_content(paths, &path, kind, &content, filter)?,
        };
        if let Some(content) = content {
            documents.push(ExportedCanvasDocument {
                document_path: path,
                kind,
                content,
            });
        }
    }
    Ok(documents)
}

/// The file at `path` as `filter`'s reader may see it, or `None` when it
/// cannot be read as a canvas or drawing.
fn visible_content(
    paths: &VaultPaths,
    path: &str,
    kind: CanvasKind,
    content: &str,
    filter: &PermissionFilter,
) -> Result<Option<String>, AppError> {
    let Ok(mut scene) = serde_json::from_str::<Value>(content) else {
        return Ok(None);
    };
    let hidden = |target: &str| !export_path_allowed(filter, target.trim_start_matches('/'));
    // Links the scan read out of the file whose targets the reader may not
    // see, by their text as written.
    let hidden_links = document_links(paths, path)?
        .into_iter()
        .filter(|link| link.resolved_target_path.as_deref().is_some_and(&hidden))
        .map(|link| link.raw_text)
        .filter(|raw| !raw.is_empty())
        .collect::<BTreeSet<_>>();
    let unlink = |text: &mut Value| -> bool {
        let Some(original) = text.as_str() else {
            return false;
        };
        let mut redacted = original.to_string();
        for raw in &hidden_links {
            redacted = redacted.replace(raw.as_str(), "");
        }
        let changed = redacted != original;
        *text = Value::String(redacted);
        changed
    };
    let mut changed = false;
    match kind {
        CanvasKind::Canvas => {
            for node in scene
                .get_mut("nodes")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                changed |= hide_canvas_node(node, &hidden, &unlink);
            }
        }
        CanvasKind::Excalidraw => {
            for element in scene
                .get_mut("elements")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                let Some(element) = element.as_object_mut() else {
                    continue;
                };
                let link = element.get("link").and_then(Value::as_str).unwrap_or("");
                if !link.is_empty() && hidden_links.iter().any(|raw| link.contains(raw.as_str())) {
                    element.remove("link");
                    changed = true;
                }
                for key in ["text", "originalText", "rawText"] {
                    if let Some(text) = element.get_mut(key) {
                        changed |= unlink(text);
                    }
                }
            }
        }
    }
    if !changed {
        return Ok(Some(content.to_string()));
    }
    serde_json::to_string_pretty(&scene)
        .map(Some)
        .map_err(AppError::operation)
}

/// Hides what `node` shows of hidden files; whether it changed.
fn hide_canvas_node(
    node: &mut Value,
    hidden: &dyn Fn(&str) -> bool,
    unlink: &dyn Fn(&mut Value) -> bool,
) -> bool {
    let Some(object) = node.as_object_mut() else {
        return false;
    };
    match object.get("type").and_then(Value::as_str) {
        Some("file") => {
            let file = object.get("file").and_then(Value::as_str).unwrap_or("");
            if !hidden(file) {
                return false;
            }
            // The node stays, empty, so the edges that join it still do.
            object.retain(|key, _| {
                matches!(
                    key.as_str(),
                    "id" | "x" | "y" | "width" | "height" | "color"
                )
            });
            object.insert("type".to_string(), Value::String("text".to_string()));
            object.insert("text".to_string(), Value::String(String::new()));
            true
        }
        Some("group") => {
            let background = object.get("background").and_then(Value::as_str);
            if !background.is_some_and(hidden) {
                return false;
            }
            object.remove("background");
            object.remove("backgroundStyle");
            true
        }
        Some("text") => object.get_mut("text").is_some_and(unlink),
        _ => false,
    }
}

/// The links the scan read out of the document at `path`.
fn document_links(paths: &VaultPaths, path: &str) -> Result<Vec<ExportLinkRecord>, AppError> {
    let database = CacheDatabase::open(paths).map_err(AppError::operation)?;
    let id = database
        .connection()
        .query_row("SELECT id FROM documents WHERE path = ?1", [path], |row| {
            row.get::<_, String>(0)
        })
        .map_err(AppError::operation)?;
    drop(database);
    load_export_links_for_document_ids(paths, &[id.as_str()])
}
