//! Reading indexed canvases and Excalidraw drawings: listing them, their
//! nodes, edges, elements, and file references from the cache, and
//! checking one file as written.
//!
//! The cache holds what the last scan read (`canvas_nodes`,
//! `canvas_edges`, and `canvas_file_ref` links; `excalidraw_drawings`,
//! `excalidraw_elements`, and the drawings' links); [`validate_canvas`]
//! and [`validate_drawing`] read the file itself, so they also judge one
//! changed since.

use crate::canvas::{parse_canvas, CanvasNode};
use crate::{CacheDatabase, PermissionFilter, VaultPaths};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::fmt;

/// How many characters of a node's text a preview keeps.
const PREVIEW_CHARS: usize = 60;

#[derive(Debug)]
pub enum CanvasQueryError {
    CacheMissing,
    NotFound(String),
    Ambiguous {
        reference: String,
        matches: Vec<String>,
    },
    /// The reference names a drawing where a canvas is needed, or the
    /// other way round.
    WrongKind {
        path: String,
        expected: CanvasKind,
    },
    Io(std::io::Error),
    Sqlite(rusqlite::Error),
}

impl fmt::Display for CanvasQueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CacheMissing => write!(f, "the cache is missing; run `vulcan scan` first"),
            Self::NotFound(reference) => {
                write!(f, "no indexed canvas or drawing matches `{reference}`")
            }
            Self::Ambiguous { reference, matches } => write!(
                f,
                "`{reference}` matches several canvases or drawings: {}",
                matches.join(", ")
            ),
            Self::WrongKind { path, expected } => match expected {
                CanvasKind::Canvas => write!(f, "{path} is an Excalidraw drawing, not a canvas"),
                CanvasKind::Excalidraw => {
                    write!(f, "{path} is a canvas, not an Excalidraw drawing")
                }
            },
            Self::Io(error) => write!(f, "{error}"),
            Self::Sqlite(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for CanvasQueryError {}

impl From<rusqlite::Error> for CanvasQueryError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<crate::cache::CacheError> for CanvasQueryError {
    fn from(error: crate::cache::CacheError) -> Self {
        Self::Io(std::io::Error::other(error.to_string()))
    }
}

/// Which kind of visual document a path is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CanvasKind {
    /// A JSON Canvas file (`.canvas`).
    Canvas,
    /// An Excalidraw drawing (`.excalidraw`, or a `.excalidraw.md` note).
    Excalidraw,
}

impl CanvasKind {
    /// The kind of an indexed path: `.canvas` files are canvases, and the
    /// other paths the cache knows as visual documents are drawings.
    #[must_use]
    pub fn of_path(path: &str) -> Self {
        if path.to_ascii_lowercase().ends_with(".canvas") {
            Self::Canvas
        } else {
            Self::Excalidraw
        }
    }
}

/// One canvas or drawing in [`list_canvases`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CanvasListItem {
    pub path: String,
    pub kind: CanvasKind,
    /// A canvas's nodes, or a drawing's elements.
    pub nodes: usize,
    /// A canvas's edges, or a drawing's arrows bound at both ends.
    pub edges: usize,
    /// File references whose file is not in the vault.
    pub broken_refs: usize,
    /// Whether the canvas parsed when it was last scanned.
    pub valid: bool,
}

/// One indexed node.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CanvasNodeRecord {
    pub id: String,
    #[serde(rename = "type")]
    pub node_type: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// Text, file path, URL, or group label.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subpath: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// The innermost group holding the node.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// `content` on one line, shortened.
    pub preview: String,
}

/// One indexed edge, with previews of the nodes it joins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CanvasEdgeRecord {
    pub id: String,
    pub from_node: String,
    pub to_node: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_side: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_side: Option<String>,
    pub from_end: String,
    pub to_end: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    pub from_preview: String,
    pub to_preview: String,
}

/// A vault file a node names and whether it is there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CanvasRefRecord {
    pub node_id: String,
    /// `file` (a file node) or `background` (a group's image).
    pub field: &'static str,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subpath: Option<String>,
    /// `found` or `missing`.
    pub status: &'static str,
    /// The indexed document it resolved to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_path: Option<String>,
}

/// A canvas as indexed: its nodes, edges, and file references.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IndexedCanvas {
    pub path: String,
    pub valid: bool,
    /// Why the canvas did not parse, when it did not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub nodes: Vec<CanvasNodeRecord>,
    pub edges: Vec<CanvasEdgeRecord>,
    pub refs: Vec<CanvasRefRecord>,
}

/// A group and the nodes directly inside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CanvasGroupSummary {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    pub children: Vec<String>,
}

/// `vulcan canvas <path>`: counts, references, and groups.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CanvasSummary {
    pub path: String,
    pub valid: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Node counts by type.
    pub node_counts: BTreeMap<String, usize>,
    pub edge_count: usize,
    pub refs_found: usize,
    pub refs_missing: usize,
    pub refs: Vec<CanvasRefRecord>,
    pub groups: Vec<CanvasGroupSummary>,
}

/// One indexed element of a drawing.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DrawingElementRecord {
    pub id: String,
    #[serde(rename = "type")]
    pub element_type: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// A text element's text, or a frame's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The shape a text element labels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// The vault file an image shows, as its note links it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame: Option<String>,
    /// The elements an arrow starts and ends at.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    /// `text`, `link`, or `file` on one line, shortened.
    pub preview: String,
}

/// A drawing as indexed: its elements and the vault files they name.
/// References are [`CanvasRefRecord`]s whose `node_id` is the element and
/// whose `field` is `file` (an image) or `link` (an element link).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IndexedDrawing {
    pub path: String,
    /// `excalidraw`, `json`, or `compressed-json`, when it was read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    pub valid: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub elements: Vec<DrawingElementRecord>,
    pub refs: Vec<CanvasRefRecord>,
}

/// `vulcan canvas <drawing>`: element counts, references, and text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DrawingSummary {
    pub path: String,
    pub kind: CanvasKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    pub valid: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Element counts by type.
    pub element_counts: BTreeMap<String, usize>,
    pub refs_found: usize,
    pub refs_missing: usize,
    pub refs: Vec<CanvasRefRecord>,
    /// Previews of the text elements and frame names, in scene order.
    pub text: Vec<String>,
}

/// One problem [`validate_canvas`] or [`validate_drawing`] found. `code`
/// is stable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CanvasIssue {
    /// `invalid_canvas`, `overlapping_nodes`, `broken_canvas_ref`, or
    /// `invalid_drawing`.
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<String>,
}

/// `vulcan canvas validate`: errors make the canvas unreadable; warnings
/// do not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CanvasValidationReport {
    pub path: String,
    pub valid: bool,
    pub errors: Vec<CanvasIssue>,
    pub warnings: Vec<CanvasIssue>,
}

fn open_cache(paths: &VaultPaths) -> Result<CacheDatabase, CanvasQueryError> {
    if !paths.cache_db().exists() {
        return Err(CanvasQueryError::CacheMissing);
    }
    Ok(CacheDatabase::open(paths)?)
}

/// Every indexed canvas and drawing the filter lets the reader see, by
/// path.
///
/// # Errors
///
/// When the cache is missing or cannot be read.
pub fn list_canvases(
    paths: &VaultPaths,
    filter: Option<&PermissionFilter>,
) -> Result<Vec<CanvasListItem>, CanvasQueryError> {
    let database = open_cache(paths)?;
    let mut statement = database.connection().prepare(
        "SELECT documents.path,
             (SELECT COUNT(*) FROM canvas_nodes WHERE canvas_document_id = documents.id),
             (SELECT COUNT(*) FROM canvas_edges WHERE canvas_document_id = documents.id),
             (SELECT COUNT(*) FROM links WHERE source_document_id = documents.id
                 AND link_kind = 'canvas_file_ref' AND resolved_target_id IS NULL),
             NOT EXISTS (SELECT 1 FROM diagnostics WHERE document_id = documents.id
                 AND kind = 'parse_error')
         FROM documents WHERE extension = 'canvas' ORDER BY documents.path",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(CanvasListItem {
            path: row.get(0)?,
            kind: CanvasKind::Canvas,
            nodes: count(row.get(1)?),
            edges: count(row.get(2)?),
            broken_refs: count(row.get(3)?),
            valid: row.get(4)?,
        })
    })?;
    let mut canvases = rows.collect::<Result<Vec<_>, _>>()?;
    canvases.retain(|item| visible(filter, &item.path));
    if filter.is_some() {
        // A reference to a file the reader may not see counts as broken.
        for item in &mut canvases {
            let id = document_id(database.connection(), &item.path)?;
            let nodes = load_nodes(database.connection(), &id)?;
            item.broken_refs = load_refs(database.connection(), &id, &nodes, filter)?
                .iter()
                .filter(|reference| reference.status == "missing")
                .count();
        }
    }
    let mut statement = database.connection().prepare(
        "SELECT documents.id, documents.path,
             (SELECT COUNT(*) FROM excalidraw_elements WHERE drawing_document_id = documents.id),
             (SELECT COUNT(*) FROM excalidraw_elements WHERE drawing_document_id = documents.id
                 AND element_type = 'arrow' AND start_id IS NOT NULL AND end_id IS NOT NULL),
             excalidraw_drawings.error IS NULL
         FROM excalidraw_drawings JOIN documents ON documents.id = excalidraw_drawings.document_id",
    )?;
    let drawings = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                CanvasListItem {
                    path: row.get(1)?,
                    kind: CanvasKind::Excalidraw,
                    nodes: count(row.get(2)?),
                    edges: count(row.get(3)?),
                    broken_refs: 0,
                    valid: row.get(4)?,
                },
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (id, mut item) in drawings {
        if !visible(filter, &item.path) {
            continue;
        }
        let elements = load_elements(database.connection(), &id)?;
        item.broken_refs = load_drawing_refs(database.connection(), &id, &elements, filter)?
            .iter()
            .filter(|reference| reference.status == "missing")
            .count();
        canvases.push(item);
    }
    canvases.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(canvases)
}

/// The indexed canvas or drawing `reference` names: its path, the path
/// without `.canvas`, `.excalidraw`, `.excalidraw.md`, or `.md`, or a file
/// name that only one of them has. Documents `filter` hides are not
/// candidates, so a hidden canvas reads exactly like a missing one.
///
/// # Errors
///
/// When the cache is missing, or nothing or several match.
pub fn resolve_canvas_path(
    paths: &VaultPaths,
    reference: &str,
    filter: Option<&PermissionFilter>,
) -> Result<String, CanvasQueryError> {
    let database = open_cache(paths)?;
    resolve_in(database.connection(), reference, None, filter).map(|(_, path)| path)
}

/// Whether `filter` lets the reader see `path`.
fn visible(filter: Option<&PermissionFilter>, path: &str) -> bool {
    filter.is_none_or(|filter| filter.is_allowed(path))
}

fn document_id(connection: &Connection, path: &str) -> Result<String, CanvasQueryError> {
    Ok(
        connection.query_row("SELECT id FROM documents WHERE path = ?1", [path], |row| {
            row.get(0)
        })?,
    )
}

/// Suffixes a reference may leave off, longest first.
const SUFFIXES: &[&str] = &[".excalidraw.md", ".excalidraw", ".canvas", ".md"];

/// The visual documents: canvases and drawings.
const VISUAL_DOCUMENTS: &str = "(documents.extension = 'canvas' OR documents.id IN
    (SELECT document_id FROM excalidraw_drawings))";

fn resolve_in(
    connection: &Connection,
    reference: &str,
    expected: Option<CanvasKind>,
    filter: Option<&PermissionFilter>,
) -> Result<(String, String), CanvasQueryError> {
    let found = find_in(connection, reference, filter)?;
    match expected {
        Some(expected) if CanvasKind::of_path(&found.1) != expected => {
            Err(CanvasQueryError::WrongKind {
                path: found.1,
                expected,
            })
        }
        _ => Ok(found),
    }
}

fn find_in(
    connection: &Connection,
    reference: &str,
    filter: Option<&PermissionFilter>,
) -> Result<(String, String), CanvasQueryError> {
    let reference = reference.trim_start_matches("./");
    let lowercase = reference.to_ascii_lowercase();
    let suffix = SUFFIXES
        .iter()
        .find(|suffix| lowercase.ends_with(*suffix))
        .copied();
    let stem = suffix.map_or(reference, |suffix| {
        &reference[..reference.len() - suffix.len()]
    });
    let exact = connection
        .query_row(
            &format!("SELECT id, path FROM documents WHERE path = ?1 AND {VISUAL_DOCUMENTS}"),
            [reference],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .filter(|(_, path): &(String, String)| visible(filter, path));
    if let Some(found) = exact {
        return Ok(found);
    }
    let candidates = SUFFIXES
        .iter()
        .map(|suffix| format!("{stem}{suffix}"))
        .collect::<Vec<_>>();
    let mut statement = connection.prepare(&format!(
        "SELECT id, path FROM documents WHERE path IN (?1, ?2, ?3, ?4) AND {VISUAL_DOCUMENTS}
         ORDER BY path"
    ))?;
    let mut matches = statement
        .query_map(params_from_iter(&candidates), |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<Result<Vec<(String, String)>, _>>()?;
    matches.retain(|(_, path)| visible(filter, path));
    if matches.is_empty() {
        let name = stem.rsplit_once('/').map_or(stem, |(_, name)| name);
        let mut statement = connection.prepare(&format!(
            "SELECT id, path FROM documents WHERE filename IN (?1, ?2) AND {VISUAL_DOCUMENTS}
             ORDER BY path"
        ))?;
        matches = statement
            .query_map(params![name, format!("{name}.excalidraw")], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<Result<Vec<(String, String)>, _>>()?;
        // A name written with its suffix names that kind only (a drawing
        // note's `.excalidraw.md` counts as `.excalidraw`).
        if let Some(suffix) = suffix {
            matches.retain(|(_, path)| {
                let path = path.to_ascii_lowercase();
                path.ends_with(suffix) || path.ends_with(&format!("{suffix}.md"))
            });
        }
        matches.retain(|(_, path)| visible(filter, path));
    }
    match matches.len() {
        1 => Ok(matches.into_iter().next().expect("one match")),
        0 => Err(CanvasQueryError::NotFound(reference.to_string())),
        _ => Err(CanvasQueryError::Ambiguous {
            reference: reference.to_string(),
            matches: matches.into_iter().map(|(_, path)| path).collect(),
        }),
    }
}

/// One canvas as the last scan indexed it. A canvas `filter` hides is not
/// found, and a file it hides reads as `missing`, as an absent one does.
///
/// # Errors
///
/// When the cache is missing, or no canvas or several match `reference`.
pub fn load_indexed_canvas(
    paths: &VaultPaths,
    reference: &str,
    filter: Option<&PermissionFilter>,
) -> Result<IndexedCanvas, CanvasQueryError> {
    let database = open_cache(paths)?;
    let connection = database.connection();
    let (id, path) = resolve_in(connection, reference, Some(CanvasKind::Canvas), filter)?;
    let error = connection
        .query_row(
            "SELECT message FROM diagnostics WHERE document_id = ?1 AND kind = 'parse_error'",
            [&id],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    let nodes = load_nodes(connection, &id)?;
    let previews = nodes
        .iter()
        .map(|node| (node.id.clone(), node.preview.clone()))
        .collect::<HashMap<_, _>>();
    let edges = load_edges(connection, &id, &previews)?;
    let refs = load_refs(connection, &id, &nodes, filter)?;
    Ok(IndexedCanvas {
        path,
        valid: error.is_none(),
        error,
        nodes,
        edges,
        refs,
    })
}

fn load_nodes(
    connection: &Connection,
    document_id: &str,
) -> Result<Vec<CanvasNodeRecord>, CanvasQueryError> {
    let mut statement = connection.prepare(
        "SELECT id, node_type, x, y, width, height, content, subpath, background, color,
             group_id
         FROM canvas_nodes WHERE canvas_document_id = ?1 ORDER BY position",
    )?;
    let rows = statement.query_map([document_id], |row| {
        let content: Option<String> = row.get(6)?;
        Ok(CanvasNodeRecord {
            id: row.get(0)?,
            node_type: row.get(1)?,
            x: row.get(2)?,
            y: row.get(3)?,
            width: row.get(4)?,
            height: row.get(5)?,
            preview: preview(content.as_deref().unwrap_or("")),
            content,
            subpath: row.get(7)?,
            background: row.get(8)?,
            color: row.get(9)?,
            group: row.get(10)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn load_edges(
    connection: &Connection,
    document_id: &str,
    previews: &HashMap<String, String>,
) -> Result<Vec<CanvasEdgeRecord>, CanvasQueryError> {
    let mut statement = connection.prepare(
        "SELECT id, from_node, to_node, from_side, to_side, from_end, to_end, label, color
         FROM canvas_edges WHERE canvas_document_id = ?1 ORDER BY position",
    )?;
    let rows = statement.query_map([document_id], |row| {
        let from_node: String = row.get(1)?;
        let to_node: String = row.get(2)?;
        Ok(CanvasEdgeRecord {
            id: row.get(0)?,
            from_preview: previews.get(&from_node).cloned().unwrap_or_default(),
            to_preview: previews.get(&to_node).cloned().unwrap_or_default(),
            from_node,
            to_node,
            from_side: row.get(3)?,
            to_side: row.get(4)?,
            from_end: row.get(5)?,
            to_end: row.get(6)?,
            label: row.get(7)?,
            color: row.get(8)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The nodes' file references with where each resolved: canvas references
/// resolve by exact path, so every reference to one target resolves alike.
fn load_refs(
    connection: &Connection,
    document_id: &str,
    nodes: &[CanvasNodeRecord],
    filter: Option<&PermissionFilter>,
) -> Result<Vec<CanvasRefRecord>, CanvasQueryError> {
    let mut statement = connection.prepare(
        "SELECT links.target_path_candidate, target.path
         FROM links LEFT JOIN documents AS target ON target.id = links.resolved_target_id
         WHERE links.source_document_id = ?1 AND links.link_kind = 'canvas_file_ref'",
    )?;
    let resolved = statement
        .query_map([document_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?
        .collect::<Result<HashMap<_, _>, _>>()?;
    let reference = |node: &CanvasNodeRecord, field, target: &String, subpath| {
        let resolved_path = resolved
            .get(target)
            .cloned()
            .flatten()
            .filter(|path| visible(filter, path));
        CanvasRefRecord {
            node_id: node.id.clone(),
            field,
            target: target.clone(),
            subpath,
            status: if resolved_path.is_some() {
                "found"
            } else {
                "missing"
            },
            resolved_path,
        }
    };
    Ok(nodes
        .iter()
        .filter_map(|node| match (node.node_type.as_str(), &node.content) {
            ("file", Some(file)) => Some(reference(node, "file", file, node.subpath.clone())),
            ("group", _) => node
                .background
                .as_ref()
                .map(|background| reference(node, "background", background, None)),
            _ => None,
        })
        .collect())
}

/// Counts, references, and the group structure of one indexed canvas.
///
/// # Errors
///
/// As [`load_indexed_canvas`].
pub fn summarize_canvas(
    paths: &VaultPaths,
    reference: &str,
    filter: Option<&PermissionFilter>,
) -> Result<CanvasSummary, CanvasQueryError> {
    let canvas = load_indexed_canvas(paths, reference, filter)?;
    let mut node_counts = BTreeMap::new();
    for node in &canvas.nodes {
        *node_counts.entry(node.node_type.clone()).or_default() += 1;
    }
    let groups = canvas
        .nodes
        .iter()
        .filter(|node| node.node_type == "group")
        .map(|group| CanvasGroupSummary {
            id: group.id.clone(),
            label: group.content.clone(),
            parent: group.group.clone(),
            children: canvas
                .nodes
                .iter()
                .filter(|node| node.group.as_ref() == Some(&group.id))
                .map(|node| node.id.clone())
                .collect(),
        })
        .collect();
    let refs_found = canvas
        .refs
        .iter()
        .filter(|reference| reference.status == "found")
        .count();
    Ok(CanvasSummary {
        path: canvas.path,
        valid: canvas.valid,
        error: canvas.error,
        node_counts,
        edge_count: canvas.edges.len(),
        refs_found,
        refs_missing: canvas.refs.len() - refs_found,
        refs: canvas.refs,
        groups,
    })
}

/// Checks a canvas file as written: whether it parses (an
/// `invalid_canvas` error otherwise), and warns of nodes overlapping
/// (groups aside, which hold nodes by overlapping them) and of file
/// references naming no vault file. `reference` names an indexed canvas
/// or a `.canvas` path in the vault. Files `filter` hides read as absent.
///
/// # Errors
///
/// When the canvas cannot be found or read.
pub fn validate_canvas(
    paths: &VaultPaths,
    reference: &str,
    filter: Option<&PermissionFilter>,
) -> Result<CanvasValidationReport, CanvasQueryError> {
    let path = written_path(paths, reference, Some(CanvasKind::Canvas), filter)?;
    let source =
        std::fs::read_to_string(paths.vault_root().join(&path)).map_err(CanvasQueryError::Io)?;
    let mut report = CanvasValidationReport {
        path,
        valid: true,
        errors: Vec::new(),
        warnings: Vec::new(),
    };
    let canvas = match parse_canvas(&source) {
        Ok(canvas) => canvas,
        Err(error) => {
            report.valid = false;
            report.errors.push(CanvasIssue {
                code: "invalid_canvas",
                message: error.to_string(),
                nodes: Vec::new(),
            });
            return Ok(report);
        }
    };
    let placed = canvas
        .nodes
        .iter()
        .filter(|node| !matches!(node, CanvasNode::Group { .. }))
        .collect::<Vec<_>>();
    for (index, left) in placed.iter().enumerate() {
        for right in &placed[index + 1..] {
            if left.rect().overlaps(&right.rect()) {
                report.warnings.push(CanvasIssue {
                    code: "overlapping_nodes",
                    message: format!("nodes `{}` and `{}` overlap", left.id(), right.id()),
                    nodes: vec![left.id().to_string(), right.id().to_string()],
                });
            }
        }
    }
    for reference in canvas.file_refs() {
        let target = reference.path.trim_start_matches('/');
        if !visible(filter, target) || !paths.vault_root().join(target).is_file() {
            report.warnings.push(CanvasIssue {
                code: "broken_canvas_ref",
                message: format!(
                    "node `{}` names a missing file: {target}",
                    reference.node_id
                ),
                nodes: vec![reference.node_id.to_string()],
            });
        }
    }
    Ok(report)
}

/// One drawing as the last scan indexed it; `filter` hides as
/// [`load_indexed_canvas`] does.
///
/// # Errors
///
/// When the cache is missing, or no drawing or several match `reference`.
pub fn load_indexed_drawing(
    paths: &VaultPaths,
    reference: &str,
    filter: Option<&PermissionFilter>,
) -> Result<IndexedDrawing, CanvasQueryError> {
    let database = open_cache(paths)?;
    let connection = database.connection();
    let (id, path) = resolve_in(connection, reference, Some(CanvasKind::Excalidraw), filter)?;
    let (format, error) = connection.query_row(
        "SELECT format, error FROM excalidraw_drawings WHERE document_id = ?1",
        [&id],
        |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
            ))
        },
    )?;
    let elements = load_elements(connection, &id)?;
    let refs = load_drawing_refs(connection, &id, &elements, filter)?;
    Ok(IndexedDrawing {
        path,
        format,
        valid: error.is_none(),
        error,
        elements,
        refs,
    })
}

/// Element counts, references, and text of one indexed drawing.
///
/// # Errors
///
/// As [`load_indexed_drawing`].
pub fn summarize_drawing(
    paths: &VaultPaths,
    reference: &str,
    filter: Option<&PermissionFilter>,
) -> Result<DrawingSummary, CanvasQueryError> {
    let drawing = load_indexed_drawing(paths, reference, filter)?;
    let mut element_counts = BTreeMap::new();
    for element in &drawing.elements {
        *element_counts
            .entry(element.element_type.clone())
            .or_default() += 1;
    }
    let refs_found = drawing
        .refs
        .iter()
        .filter(|reference| reference.status == "found")
        .count();
    Ok(DrawingSummary {
        path: drawing.path,
        kind: CanvasKind::Excalidraw,
        format: drawing.format,
        valid: drawing.valid,
        error: drawing.error,
        element_counts,
        refs_found,
        refs_missing: drawing.refs.len() - refs_found,
        refs: drawing.refs,
        text: drawing
            .elements
            .iter()
            .filter_map(|element| element.text.as_deref().map(preview))
            .filter(|text| !text.is_empty())
            .collect(),
    })
}

fn load_elements(
    connection: &Connection,
    document_id: &str,
) -> Result<Vec<DrawingElementRecord>, CanvasQueryError> {
    let mut statement = connection.prepare(
        "SELECT id, element_type, x, y, width, height, text, container_id, link, file_link,
             frame_id, start_id, end_id
         FROM excalidraw_elements WHERE drawing_document_id = ?1 ORDER BY position",
    )?;
    let rows = statement.query_map([document_id], |row| {
        let text: Option<String> = row.get(6)?;
        let link: Option<String> = row.get(8)?;
        let file: Option<String> = row.get(9)?;
        Ok(DrawingElementRecord {
            id: row.get(0)?,
            element_type: row.get(1)?,
            x: row.get(2)?,
            y: row.get(3)?,
            width: row.get(4)?,
            height: row.get(5)?,
            preview: preview(
                text.as_deref()
                    .or(link.as_deref())
                    .or(file.as_deref())
                    .unwrap_or(""),
            ),
            text,
            container: row.get(7)?,
            link,
            file,
            frame: row.get(10)?,
            start: row.get(11)?,
            end: row.get(12)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The vault target a reference's link text names (`[[Alpha#Goals]]` and
/// `[x](Alpha.md)` name `Alpha` and `Alpha.md`), or `None` for a URL or
/// text that is no link.
fn link_target(text: &str) -> Option<(String, Option<String>)> {
    let link = crate::parser::parse_document_fragment(text, &crate::VaultConfig::default(), 0)
        .links
        .into_iter()
        .next()?;
    if link.link_kind == crate::LinkKind::External {
        return None;
    }
    let subpath = link
        .target_heading
        .map(|heading| format!("#{heading}"))
        .or_else(|| link.target_block.map(|block| format!("#^{block}")));
    Some((link.target_path_candidate?, subpath))
}

/// The drawing's references with where each resolved: the scan made each
/// one a link of the drawing's document (or found the note's own link to
/// the same target), so the document's links tell.
fn load_drawing_refs(
    connection: &Connection,
    document_id: &str,
    elements: &[DrawingElementRecord],
    filter: Option<&PermissionFilter>,
) -> Result<Vec<CanvasRefRecord>, CanvasQueryError> {
    let mut statement = connection.prepare(
        "SELECT links.target_path_candidate, target.path
         FROM links LEFT JOIN documents AS target ON target.id = links.resolved_target_id
         WHERE links.source_document_id = ?1 AND links.target_path_candidate IS NOT NULL",
    )?;
    let mut resolved = HashMap::<String, Option<String>>::new();
    for row in statement.query_map([document_id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
    })? {
        let (target, path) = row?;
        let entry = resolved.entry(target).or_default();
        if entry.is_none() {
            *entry = path;
        }
    }
    let mut refs = Vec::new();
    for element in elements {
        for (field, text) in [("file", &element.file), ("link", &element.link)] {
            let Some((target, subpath)) = text.as_deref().and_then(link_target) else {
                continue;
            };
            let resolved_path = resolved
                .get(&target)
                .cloned()
                .flatten()
                .filter(|path| visible(filter, path));
            refs.push(CanvasRefRecord {
                node_id: element.id.clone(),
                field,
                target,
                subpath,
                status: if resolved_path.is_some() {
                    "found"
                } else {
                    "missing"
                },
                resolved_path,
            });
        }
    }
    Ok(refs)
}

/// Checks a drawing as written: whether its scene can be read (an
/// `invalid_drawing` error otherwise). `reference` names an indexed
/// drawing or a `.excalidraw` or `.excalidraw.md` path in the vault.
///
/// # Errors
///
/// When the drawing cannot be found or read.
pub fn validate_drawing(
    paths: &VaultPaths,
    reference: &str,
    filter: Option<&PermissionFilter>,
) -> Result<CanvasValidationReport, CanvasQueryError> {
    let path = written_path(paths, reference, Some(CanvasKind::Excalidraw), filter)?;
    let source =
        std::fs::read_to_string(paths.vault_root().join(&path)).map_err(CanvasQueryError::Io)?;
    let parsed = if path.to_ascii_lowercase().ends_with(".md") {
        crate::excalidraw::parse_excalidraw_markdown(&source)
    } else {
        crate::excalidraw::parse_excalidraw(&source)
    };
    let errors = parsed
        .err()
        .map(|error| CanvasIssue {
            code: "invalid_drawing",
            message: error.to_string(),
            nodes: Vec::new(),
        })
        .into_iter()
        .collect::<Vec<_>>();
    Ok(CanvasValidationReport {
        path,
        valid: errors.is_empty(),
        errors,
        warnings: Vec::new(),
    })
}

/// The file a validation reads: `reference` itself when it is a vault file
/// the reader may see, else the indexed document it names.
fn written_path(
    paths: &VaultPaths,
    reference: &str,
    expected: Option<CanvasKind>,
    filter: Option<&PermissionFilter>,
) -> Result<String, CanvasQueryError> {
    let direct = reference.trim_start_matches("./");
    if visible(filter, direct) && paths.vault_root().join(direct).is_file() {
        return Ok(direct.to_string());
    }
    let database = open_cache(paths)?;
    Ok(resolve_in(database.connection(), reference, expected, filter)?.1)
}

fn count(value: i64) -> usize {
    usize::try_from(value).unwrap_or(0)
}

fn preview(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= PREVIEW_CHARS {
        line
    } else {
        let mut short = line.chars().take(PREVIEW_CHARS - 1).collect::<String>();
        short.push('…');
        short
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{scan_vault, ScanMode};
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    fn fixture() -> (TempDir, VaultPaths) {
        fixture_vault("canvas")
    }

    fn fixture_vault(name: &str) -> (TempDir, VaultPaths) {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("vault");
        copy_dir(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../tests/fixtures/vaults")
                .join(name),
            &root,
        );
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        let paths = VaultPaths::new(&root);
        scan_vault(&paths, ScanMode::Full).unwrap();
        (temp, paths)
    }

    fn copy_dir(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_dir(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    #[test]
    fn lists_canvases_with_counts_and_validity() {
        let (_temp, paths) = fixture();
        let canvases = list_canvases(&paths, None).unwrap();
        assert_eq!(
            canvases,
            vec![
                CanvasListItem {
                    path: "Boards/Broken.canvas".to_string(),
                    kind: CanvasKind::Canvas,
                    nodes: 0,
                    edges: 0,
                    broken_refs: 0,
                    valid: false,
                },
                CanvasListItem {
                    path: "Boards/Plan.canvas".to_string(),
                    kind: CanvasKind::Canvas,
                    nodes: 6,
                    edges: 2,
                    broken_refs: 1,
                    valid: true,
                },
            ]
        );
    }

    #[test]
    fn canvases_resolve_by_path_stem_or_unique_name() {
        let (_temp, paths) = fixture();
        for reference in ["Boards/Plan.canvas", "Boards/Plan", "./Boards/Plan", "Plan"] {
            assert_eq!(
                resolve_canvas_path(&paths, reference, None).unwrap(),
                "Boards/Plan.canvas"
            );
        }
        fs::write(paths.vault_root().join("Plan.canvas"), "{}").unwrap();
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        assert!(matches!(
            resolve_canvas_path(&paths, "Plan.canvas", None),
            Ok(path) if path == "Plan.canvas"
        ));
        assert!(matches!(
            resolve_canvas_path(&paths, "Boards/Nope", None),
            Err(CanvasQueryError::NotFound(_))
        ));
        fs::create_dir_all(paths.vault_root().join("Other")).unwrap();
        fs::write(paths.vault_root().join("Other/Broken.canvas"), "{}").unwrap();
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        assert!(matches!(
            resolve_canvas_path(&paths, "Broken", None),
            Err(CanvasQueryError::Ambiguous { matches, .. }) if matches.len() == 2
        ));
    }

    #[test]
    fn summaries_count_nodes_and_resolve_references() {
        let (_temp, paths) = fixture();
        let summary = summarize_canvas(&paths, "Plan", None).unwrap();
        assert_eq!(
            summary.node_counts,
            BTreeMap::from([
                ("file".to_string(), 3),
                ("group".to_string(), 1),
                ("link".to_string(), 1),
                ("text".to_string(), 1),
            ])
        );
        assert_eq!((summary.refs_found, summary.refs_missing), (3, 1));
        assert_eq!(
            summary.groups,
            vec![CanvasGroupSummary {
                id: "research".to_string(),
                label: Some("Research".to_string()),
                parent: None,
                children: vec!["idea".to_string(), "alpha".to_string()],
            }]
        );
        let refs = summary
            .refs
            .iter()
            .map(|r| (r.node_id.as_str(), r.field, r.status))
            .collect::<Vec<_>>();
        assert_eq!(
            refs,
            vec![
                ("research", "background", "found"),
                ("alpha", "file", "found"),
                ("beta", "file", "found"),
                ("gone", "file", "missing"),
            ]
        );
        let broken = summarize_canvas(&paths, "Broken", None).unwrap();
        assert!(!broken.valid);
        assert!(broken.error.unwrap().contains("nodes[0]"));
    }

    #[test]
    fn hidden_canvases_and_files_read_as_missing() {
        use crate::permissions::{PathPermission, ResourceSpecifier};
        let (_temp, paths) = fixture();
        let filter = PermissionFilter::new(PathPermission {
            allow: vec![ResourceSpecifier::All],
            deny: vec![
                ResourceSpecifier::Note("Projects/Beta.md".to_string()),
                ResourceSpecifier::Note("Boards/Broken.canvas".to_string()),
            ],
        });
        let filter = Some(&filter);
        let summary = summarize_canvas(&paths, "Plan", filter).unwrap();
        assert_eq!((summary.refs_found, summary.refs_missing), (2, 2));
        let beta = summary.refs.iter().find(|r| r.node_id == "beta").unwrap();
        assert_eq!(
            (beta.status, beta.resolved_path.as_deref()),
            ("missing", None)
        );
        // A hidden canvas is not found, with the message a missing one gets.
        for reference in ["Broken", "Boards/Broken.canvas"] {
            let hidden = load_indexed_canvas(&paths, reference, filter).unwrap_err();
            assert_eq!(
                hidden.to_string(),
                format!("no indexed canvas or drawing matches `{reference}`")
            );
            assert!(validate_canvas(&paths, reference, filter).is_err());
        }
        let listed = list_canvases(&paths, filter).unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|item| (item.path.as_str(), item.broken_refs))
                .collect::<Vec<_>>(),
            vec![("Boards/Plan.canvas", 2)]
        );
        let report = validate_canvas(&paths, "Plan", filter).unwrap();
        assert_eq!(
            report
                .warnings
                .iter()
                .filter(|issue| issue.code == "broken_canvas_ref")
                .count(),
            2
        );
    }

    #[test]
    fn edges_carry_previews_of_their_nodes() {
        let (_temp, paths) = fixture();
        let canvas = load_indexed_canvas(&paths, "Plan", None).unwrap();
        assert_eq!(
            canvas.edges[0].from_preview,
            "Brainstorm about quokkas and their habitats"
        );
        assert_eq!(canvas.edges[0].to_preview, "Projects/Alpha.md");
        assert_eq!(canvas.edges[0].label.as_deref(), Some("informs"));
        assert_eq!(canvas.nodes[1].group.as_deref(), Some("research"));
        assert_eq!(preview(&"word ".repeat(30)).chars().count(), PREVIEW_CHARS);
    }

    #[test]
    fn validation_reports_errors_overlaps_and_missing_files() {
        let (_temp, paths) = fixture();
        let report = validate_canvas(&paths, "Boards/Plan.canvas", None).unwrap();
        assert!(report.valid);
        assert!(report.errors.is_empty());
        assert_eq!(
            report
                .warnings
                .iter()
                .map(|w| (w.code, w.nodes.clone()))
                .collect::<Vec<_>>(),
            vec![("broken_canvas_ref", vec!["gone".to_string()])]
        );
        let broken = validate_canvas(&paths, "Broken", None).unwrap();
        assert!(!broken.valid);
        assert_eq!(broken.errors[0].code, "invalid_canvas");

        // An unindexed file is read as written.
        fs::write(
            paths.vault_root().join("Fresh.canvas"),
            r#"{"nodes":[
                {"id":"a","type":"text","text":"a","x":0,"y":0,"width":100,"height":100},
                {"id":"b","type":"text","text":"b","x":50,"y":50,"width":100,"height":100},
                {"id":"g","type":"group","x":0,"y":0,"width":500,"height":500}
            ]}"#,
        )
        .unwrap();
        let fresh = validate_canvas(&paths, "Fresh.canvas", None).unwrap();
        assert_eq!(fresh.warnings.len(), 1);
        assert_eq!(fresh.warnings[0].code, "overlapping_nodes");
        assert_eq!(fresh.warnings[0].nodes, vec!["a", "b"]);
    }

    /// The `excalidraw` fixture with the `canvas` fixture's boards beside it.
    fn drawings() -> (TempDir, VaultPaths) {
        let (temp, paths) = fixture_vault("excalidraw");
        copy_dir(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/vaults/canvas/Boards"),
            &paths.vault_root().join("Boards"),
        );
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        (temp, paths)
    }

    #[test]
    fn lists_drawings_beside_canvases() {
        let (_temp, paths) = drawings();
        let listed = list_canvases(&paths, None)
            .unwrap()
            .into_iter()
            .map(|item| {
                (
                    item.path,
                    item.kind,
                    item.nodes,
                    item.edges,
                    item.broken_refs,
                    item.valid,
                )
            })
            .collect::<Vec<_>>();
        let row = |path: &str, kind, nodes, edges, broken, valid| {
            (path.to_string(), kind, nodes, edges, broken, valid)
        };
        assert_eq!(
            listed,
            vec![
                row("Boards/Broken.canvas", CanvasKind::Canvas, 0, 0, 0, false),
                row("Boards/Plan.canvas", CanvasKind::Canvas, 6, 2, 1, true),
                row(
                    "Drawings/Broken.excalidraw",
                    CanvasKind::Excalidraw,
                    0,
                    0,
                    0,
                    false
                ),
                row(
                    "Drawings/Hidden.excalidraw.md",
                    CanvasKind::Excalidraw,
                    1,
                    0,
                    0,
                    true
                ),
                row(
                    "Drawings/Map.excalidraw.md",
                    CanvasKind::Excalidraw,
                    6,
                    1,
                    1,
                    true
                ),
                row(
                    "Drawings/Sketch.excalidraw",
                    CanvasKind::Excalidraw,
                    3,
                    0,
                    0,
                    true
                ),
            ]
        );
    }

    #[test]
    fn drawings_resolve_by_path_stem_or_name_and_keep_to_their_kind() {
        let (_temp, paths) = drawings();
        for (reference, path) in [
            ("Drawings/Map.excalidraw.md", "Drawings/Map.excalidraw.md"),
            ("Drawings/Map", "Drawings/Map.excalidraw.md"),
            ("Map", "Drawings/Map.excalidraw.md"),
            ("Map.excalidraw", "Drawings/Map.excalidraw.md"),
            ("Sketch", "Drawings/Sketch.excalidraw"),
            ("Broken.excalidraw", "Drawings/Broken.excalidraw"),
            ("Broken.canvas", "Boards/Broken.canvas"),
        ] {
            assert_eq!(resolve_canvas_path(&paths, reference, None).unwrap(), path);
        }
        assert!(matches!(
            resolve_canvas_path(&paths, "Broken", None),
            Err(CanvasQueryError::Ambiguous { matches, .. }) if matches.len() == 2
        ));
        // Plain notes are neither.
        assert!(matches!(
            resolve_canvas_path(&paths, "Projects/Alpha", None),
            Err(CanvasQueryError::NotFound(_))
        ));
        assert!(matches!(
            load_indexed_canvas(&paths, "Map", None),
            Err(CanvasQueryError::WrongKind { .. })
        ));
        assert!(matches!(
            load_indexed_drawing(&paths, "Plan", None),
            Err(CanvasQueryError::WrongKind { .. })
        ));
    }

    #[test]
    fn drawing_summaries_count_elements_and_resolve_references() {
        let (_temp, paths) = drawings();
        let summary = summarize_drawing(&paths, "Map", None).unwrap();
        assert_eq!(summary.format.as_deref(), Some("compressed-json"));
        assert_eq!(summary.element_counts.len(), 6);
        assert_eq!(summary.text, vec!["Overview", "Quokka habitats"]);
        assert_eq!((summary.refs_found, summary.refs_missing), (2, 1));
        let refs = summary
            .refs
            .iter()
            .map(|r| {
                (
                    r.node_id.as_str(),
                    r.field,
                    r.target.as_str(),
                    r.resolved_path.as_deref(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            refs,
            vec![
                ("box", "link", "Alpha", Some("Projects/Alpha.md")),
                ("pic", "file", "backdrop.png", Some("Assets/backdrop.png")),
                ("lost", "link", "Gone", None),
            ]
        );
        // URLs are not vault references.
        let sketch = load_indexed_drawing(&paths, "Sketch", None).unwrap();
        assert_eq!(sketch.refs.len(), 1);
        assert_eq!(
            sketch.elements[2].link.as_deref(),
            Some("https://excalidraw.com")
        );
        assert_eq!(sketch.elements[0].preview, "kangaroo outline");
        let broken = summarize_drawing(&paths, "Drawings/Broken.excalidraw", None).unwrap();
        assert!(!broken.valid);
        assert!(broken.error.unwrap().contains("elements[0]"));
    }

    #[test]
    fn drawing_validation_reads_the_file_as_written() {
        let (_temp, paths) = drawings();
        assert!(validate_drawing(&paths, "Map", None).unwrap().valid);
        let broken = validate_drawing(&paths, "Drawings/Broken.excalidraw", None).unwrap();
        assert!(!broken.valid);
        assert_eq!(broken.errors[0].code, "invalid_drawing");
        fs::write(
            paths.vault_root().join("Fresh.excalidraw.md"),
            "---\nexcalidraw-plugin: parsed\n---\n# Text only\n",
        )
        .unwrap();
        let fresh = validate_drawing(&paths, "Fresh.excalidraw.md", None).unwrap();
        assert_eq!(
            fresh.errors[0].message,
            "no `## Drawing` json or compressed-json block"
        );
        assert!(matches!(
            validate_drawing(&paths, "Plan", None),
            Err(CanvasQueryError::WrongKind { .. })
        ));
    }
}
