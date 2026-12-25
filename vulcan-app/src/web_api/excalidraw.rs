//! Excalidraw drawings in the web app (`docs/specs/web-app.md` §8.3,
//! roadmap 18.8.3): one drawing read for the drawing view, its elements
//! with what drawing them takes and the vault files they name resolved
//! for this reader.
//!
//! A drawing is found as `vulcan canvas` finds it ([`crate::canvas`]), so
//! one the profile hides is the same 404 as a missing one. Its element
//! links and images resolve through the drawing's indexed links; a target
//! the reader may not read reads as `unavailable`, exactly like a missing
//! one. Images come from the vault (under the read paths) or from the
//! drawing itself as `data:` image URLs, which the app's CSP allows;
//! nothing is loaded from elsewhere.

use std::collections::HashMap;

use serde_json::{json, Map, Value};
use vulcan_core::canvas_query::{CanvasKind, CanvasRefRecord};
use vulcan_core::PermissionGuard as _;

use super::{decode_path, encode_path, encode_segment, is_vault_path, link_targets, Reader};
use super::{Refusal, WebApiResponse};
use crate::canvas::{canvas_report, list_canvases, CanvasReport, CanvasView};
use crate::mcp_protocol::McpMethodError;

/// Whether `path` names a drawing by its name: a `.excalidraw` file or a
/// `.excalidraw.md` note. (A note can also be a drawing by its
/// frontmatter; the index knows those.)
pub(super) fn is_drawing_name(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".excalidraw") || lower.ends_with(".excalidraw.md")
}

/// A drawing's title: its file name without `.excalidraw` or
/// `.excalidraw.md` (or `.md`).
pub(super) fn drawing_title(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    let lower = name.to_ascii_lowercase();
    [".excalidraw.md", ".excalidraw", ".md"]
        .iter()
        .find(|suffix| lower.ends_with(*suffix))
        .map_or(name, |suffix| &name[..name.len() - suffix.len()])
}

fn absent(path: &str) -> Refusal {
    Refusal::Response(Box::new(WebApiResponse::error(
        404,
        "not_found",
        format!("no drawing `{path}`"),
    )))
}

fn failed(error: impl std::fmt::Display) -> Refusal {
    McpMethodError::tool(error.to_string()).into()
}

/// The element fields the view draws with, as written (camelCase) and as
/// answered.
const DRAWN: &[(&str, &str)] = &[
    ("angle", "angle"),
    ("strokeColor", "stroke_color"),
    ("backgroundColor", "background_color"),
    ("fillStyle", "fill_style"),
    ("strokeWidth", "stroke_width"),
    ("strokeStyle", "stroke_style"),
    ("roughness", "roughness"),
    ("opacity", "opacity"),
    ("roundness", "roundness"),
    ("points", "points"),
    ("startArrowhead", "start_arrowhead"),
    ("endArrowhead", "end_arrowhead"),
    ("text", "text"),
    ("fontSize", "font_size"),
    ("fontFamily", "font_family"),
    ("textAlign", "text_align"),
    ("verticalAlign", "vertical_align"),
    ("lineHeight", "line_height"),
    ("containerId", "container_id"),
    ("frameId", "frame_id"),
    ("name", "name"),
    ("scale", "scale"),
    ("crop", "crop"),
];

/// Image data a drawing may carry itself: raster and SVG images as
/// base64 `data:` URLs, which the CSP lets the browser show.
fn embedded_image(url: &str) -> bool {
    const TYPES: &[&str] = &[
        "image/png",
        "image/jpeg",
        "image/gif",
        "image/webp",
        "image/avif",
        "image/bmp",
        "image/svg+xml",
    ];
    url.strip_prefix("data:")
        .and_then(|rest| rest.split_once(";base64,"))
        .is_some_and(|(media_type, _)| TYPES.contains(&media_type.to_ascii_lowercase().as_str()))
}

/// One drawing as the drawing view draws it: its elements in scene order
/// (bottom first), each with its geometry and style as written, element
/// links and images resolved for this reader.
pub(super) fn excalidraw(reader: &Reader<'_>, encoded: &str) -> Result<Value, Refusal> {
    let (paths, guard, address) = (reader.paths, reader.guard, reader.address);
    let Some(path) = decode_path(encoded) else {
        return Err(absent(encoded));
    };
    // Found as `vulcan canvas list` finds it, under the profile: hidden,
    // missing, and not a drawing are alike.
    let listed = list_canvases(paths, guard).map_err(failed)?;
    if !listed
        .iter()
        .any(|item| item.path == path && item.kind == CanvasKind::Excalidraw)
        || guard.check_read_path(&path).is_err()
    {
        return Err(absent(&path));
    }
    let Ok(source) = std::fs::read_to_string(paths.vault_root().join(&path)) else {
        return Err(absent(&path));
    };
    let scene = vulcan_core::excalidraw::read_scene(&path, &source).map_err(|error| {
        Refusal::Response(Box::new(WebApiResponse::error(
            422,
            "invalid_drawing",
            format!("`{path}` is not a valid drawing: {error}"),
        )))
    })?;
    let refs = match canvas_report(paths, guard, &path, CanvasView::Refs).map_err(failed)? {
        CanvasReport::DrawingRefs(drawing) => drawing.refs,
        _ => Vec::new(),
    };
    let refs: HashMap<(&str, &str), &CanvasRefRecord> = refs
        .iter()
        .map(|reference| ((reference.node_id.as_str(), reference.field), reference))
        .collect();

    let filter = reader.site.filter()?;
    let no_links = vulcan_core::OutgoingLinksReport {
        note_path: path.clone(),
        matched_by: vulcan_core::NoteMatchKind::Path,
        links: Vec::new(),
    };
    let targets = link_targets(paths, guard, address, filter.as_ref(), &no_links)?;
    let titles = vulcan_core::indexed_note_titles(paths).map_err(failed)?;
    let vault = format!("{}{}", address.base, encode_segment(address.vault));
    let resolver = Resolver {
        reader,
        targets: &targets,
        titles: &titles,
        vault: &vault,
    };

    let mut elements = Vec::with_capacity(scene.elements.len());
    for (element, raw) in scene.drawing.elements.iter().zip(&scene.elements) {
        let mut value = Map::new();
        value.insert("id".into(), json!(element.id));
        value.insert("type".into(), json!(element.element_type));
        for (key, number) in [
            ("x", element.x),
            ("y", element.y),
            ("width", element.width),
            ("height", element.height),
        ] {
            value.insert(key.into(), json!(number));
        }
        for (written, answered) in DRAWN {
            if let Some(field) = raw.get(*written).filter(|field| !field.is_null()) {
                value.insert((*answered).into(), field.clone());
            }
        }
        if let Some(link) = &element.link {
            let reference = refs.get(&(element.id.as_str(), "link")).copied();
            value.insert("link".into(), resolver.link(link, reference));
        }
        if element.element_type == "image" {
            let reference = refs.get(&(element.id.as_str(), "file")).copied();
            let data = element
                .file_id
                .as_deref()
                .and_then(|id| scene.files.get(id))
                .and_then(|file| file.get("dataURL"))
                .and_then(Value::as_str);
            value.insert("image".into(), resolver.image(reference, data));
        }
        elements.push(Value::Object(value));
    }
    Ok(json!({
        "path": path,
        "title": drawing_title(&path),
        "site": reader.site.site.name,
        "format": scene.drawing.format.as_str(),
        "background": scene.background,
        "elements": elements,
    }))
}

/// Resolves what elements name to what this reader may follow.
struct Resolver<'a> {
    reader: &'a Reader<'a>,
    targets: &'a vulcan_core::HtmlLinkTargets,
    titles: &'a HashMap<String, vulcan_core::NoteTitle>,
    vault: &'a str,
}

impl Resolver<'_> {
    fn file_href(&self, target: &str) -> String {
        let address = self.reader.address;
        format!(
            "{}api/{}/files/{}",
            address.base,
            encode_segment(address.vault),
            encode_path(target)
        )
    }

    /// The readable vault file `reference` resolved to, if any.
    fn readable<'r>(&self, reference: Option<&'r CanvasRefRecord>) -> Option<&'r str> {
        let target = reference?.resolved_path.as_deref()?;
        (is_vault_path(target)
            && self.reader.guard.check_read_path(target).is_ok()
            && self.reader.paths.vault_root().join(target).is_file())
        .then_some(target)
    }

    /// An element's link: an external address as written, a vault file or
    /// note with its app address, or `unavailable` for anything missing
    /// or hidden, alike.
    fn link(&self, link: &str, reference: Option<&CanvasRefRecord>) -> Value {
        let unavailable = json!({ "status": "unavailable" });
        let trimmed = link.trim();
        if reference.is_none() {
            // Not a vault link: an address, shown when a browser may follow it.
            let external = ["http://", "https://", "mailto:"]
                .iter()
                .any(|scheme| trimmed.to_ascii_lowercase().starts_with(scheme));
            return if external {
                json!({ "status": "external", "url": trimmed })
            } else {
                unavailable
            };
        }
        let Some(target) = self.readable(reference) else {
            return unavailable;
        };
        let heading = reference
            .and_then(|reference| reference.subpath.as_deref())
            .map(|subpath| subpath.trim_start_matches('#'))
            .filter(|heading| !heading.is_empty() && !heading.starts_with('^'));
        let is_note = std::path::Path::new(target)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"));
        if is_note {
            // The notes the reader may follow are those of its universe.
            let Some(href) = self.targets.note_hrefs.get(target) else {
                return unavailable;
            };
            let title = self.titles.get(target).map_or_else(
                || vulcan_core::note_title(None, None, target).title,
                |title| title.title.clone(),
            );
            return json!({
                "status": "note",
                "path": target,
                "title": title,
                "heading": heading,
                "href": href,
            });
        }
        let name = target.rsplit('/').next().unwrap_or(target);
        let (status, title, href) = if super::canvas::is_canvas_path(target) {
            (
                "canvas",
                super::canvas::canvas_title(target).to_string(),
                format!("{}/c/{}", self.vault, encode_path(target)),
            )
        } else if is_drawing_name(target) {
            (
                "drawing",
                drawing_title(target).to_string(),
                format!("{}/d/{}", self.vault, encode_path(target)),
            )
        } else {
            ("file", name.to_string(), self.file_href(target))
        };
        json!({ "status": status, "path": target, "title": title, "href": href })
    }

    /// An image element's picture: a readable vault image, else the image
    /// data the drawing carries, else `unavailable`.
    fn image(&self, reference: Option<&CanvasRefRecord>, data: Option<&str>) -> Value {
        if let Some(target) = self.readable(reference) {
            let (media_type, inline) = super::attachment_type(target);
            if inline && media_type.starts_with("image/") {
                return json!({
                    "status": "file",
                    "path": target,
                    "href": self.file_href(target),
                });
            }
        }
        // A vault file named but unreadable is not replaced by data the
        // drawing may carry for it.
        if reference.is_none() {
            if let Some(data) = data.filter(|data| embedded_image(data)) {
                return json!({ "status": "embedded", "href": data });
            }
        }
        json!({ "status": "unavailable" })
    }
}
