//! Reading indexed canvases: listing them, their nodes, edges, and file
//! references from the cache, and checking one canvas file as written.
//!
//! The cache holds what the last scan read (`canvas_nodes`,
//! `canvas_edges`, and `canvas_file_ref` links); [`validate_canvas`]
//! reads the file itself, so it also judges a canvas changed since.

use crate::canvas::{parse_canvas, CanvasNode};
use crate::{CacheDatabase, PermissionFilter, VaultPaths};
use rusqlite::{params, Connection, OptionalExtension};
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
    Io(std::io::Error),
    Sqlite(rusqlite::Error),
}

impl fmt::Display for CanvasQueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CacheMissing => write!(f, "the cache is missing; run `vulcan scan` first"),
            Self::NotFound(reference) => write!(f, "no indexed canvas matches `{reference}`"),
            Self::Ambiguous { reference, matches } => write!(
                f,
                "`{reference}` matches several canvases: {}",
                matches.join(", ")
            ),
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

/// One canvas in [`list_canvases`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CanvasListItem {
    pub path: String,
    pub nodes: usize,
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

/// One problem [`validate_canvas`] found. `code` is stable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CanvasIssue {
    /// `invalid_canvas`, `overlapping_nodes`, or `broken_canvas_ref`.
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

/// Every indexed canvas the filter lets the reader see, by path.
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
            nodes: count(row.get(1)?),
            edges: count(row.get(2)?),
            broken_refs: count(row.get(3)?),
            valid: row.get(4)?,
        })
    })?;
    let mut canvases = Vec::new();
    for row in rows {
        let item = row?;
        if filter.is_none_or(|filter| filter.is_allowed(&item.path)) {
            canvases.push(item);
        }
    }
    Ok(canvases)
}

/// The indexed canvas `reference` names: its path, the path without
/// `.canvas`, or a file name that only one canvas has.
///
/// # Errors
///
/// When the cache is missing, or no canvas or several match.
pub fn resolve_canvas_path(
    paths: &VaultPaths,
    reference: &str,
) -> Result<String, CanvasQueryError> {
    let database = open_cache(paths)?;
    resolve_in(database.connection(), reference).map(|(_, path)| path)
}

fn resolve_in(
    connection: &Connection,
    reference: &str,
) -> Result<(String, String), CanvasQueryError> {
    let reference = reference.trim_start_matches("./");
    let with_extension = if reference.to_ascii_lowercase().ends_with(".canvas") {
        reference.to_string()
    } else {
        format!("{reference}.canvas")
    };
    let exact = connection
        .query_row(
            "SELECT id, path FROM documents WHERE extension = 'canvas' AND path IN (?1, ?2)",
            params![reference, with_extension],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some(found) = exact {
        return Ok(found);
    }
    let name = with_extension
        .rsplit_once('/')
        .map_or(with_extension.as_str(), |(_, name)| name);
    let stem = &name[..name.len() - ".canvas".len()];
    let mut statement = connection.prepare(
        "SELECT id, path FROM documents WHERE extension = 'canvas' AND filename = ?1
         ORDER BY path",
    )?;
    let matches = statement
        .query_map([stem], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<Vec<(String, String)>, _>>()?;
    match matches.len() {
        1 => Ok(matches.into_iter().next().expect("one match")),
        0 => Err(CanvasQueryError::NotFound(reference.to_string())),
        _ => Err(CanvasQueryError::Ambiguous {
            reference: reference.to_string(),
            matches: matches.into_iter().map(|(_, path)| path).collect(),
        }),
    }
}

/// One canvas as the last scan indexed it.
///
/// # Errors
///
/// When the cache is missing, or no canvas or several match `reference`.
pub fn load_indexed_canvas(
    paths: &VaultPaths,
    reference: &str,
) -> Result<IndexedCanvas, CanvasQueryError> {
    let database = open_cache(paths)?;
    let connection = database.connection();
    let (id, path) = resolve_in(connection, reference)?;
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
    let refs = load_refs(connection, &id, &nodes)?;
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
        let resolved_path = resolved.get(target).cloned().flatten();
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
) -> Result<CanvasSummary, CanvasQueryError> {
    let canvas = load_indexed_canvas(paths, reference)?;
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
/// or a `.canvas` path in the vault.
///
/// # Errors
///
/// When the canvas cannot be found or read.
pub fn validate_canvas(
    paths: &VaultPaths,
    reference: &str,
) -> Result<CanvasValidationReport, CanvasQueryError> {
    let path = if paths.vault_root().join(reference).is_file() {
        reference.trim_start_matches("./").to_string()
    } else {
        resolve_canvas_path(paths, reference)?
    };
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
        if !paths.vault_root().join(target).is_file() {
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
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("vault");
        copy_dir(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/vaults/canvas"),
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
                    nodes: 0,
                    edges: 0,
                    broken_refs: 0,
                    valid: false,
                },
                CanvasListItem {
                    path: "Boards/Plan.canvas".to_string(),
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
                resolve_canvas_path(&paths, reference).unwrap(),
                "Boards/Plan.canvas"
            );
        }
        fs::write(paths.vault_root().join("Plan.canvas"), "{}").unwrap();
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        assert!(matches!(
            resolve_canvas_path(&paths, "Plan.canvas"),
            Ok(path) if path == "Plan.canvas"
        ));
        assert!(matches!(
            resolve_canvas_path(&paths, "Boards/Nope"),
            Err(CanvasQueryError::NotFound(_))
        ));
        fs::create_dir_all(paths.vault_root().join("Other")).unwrap();
        fs::write(paths.vault_root().join("Other/Broken.canvas"), "{}").unwrap();
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        assert!(matches!(
            resolve_canvas_path(&paths, "Broken"),
            Err(CanvasQueryError::Ambiguous { matches, .. }) if matches.len() == 2
        ));
    }

    #[test]
    fn summaries_count_nodes_and_resolve_references() {
        let (_temp, paths) = fixture();
        let summary = summarize_canvas(&paths, "Plan").unwrap();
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
        let broken = summarize_canvas(&paths, "Broken").unwrap();
        assert!(!broken.valid);
        assert!(broken.error.unwrap().contains("nodes[0]"));
    }

    #[test]
    fn edges_carry_previews_of_their_nodes() {
        let (_temp, paths) = fixture();
        let canvas = load_indexed_canvas(&paths, "Plan").unwrap();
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
        let report = validate_canvas(&paths, "Boards/Plan.canvas").unwrap();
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
        let broken = validate_canvas(&paths, "Broken").unwrap();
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
        let fresh = validate_canvas(&paths, "Fresh.canvas").unwrap();
        assert_eq!(fresh.warnings.len(), 1);
        assert_eq!(fresh.warnings[0].code, "overlapping_nodes");
        assert_eq!(fresh.warnings[0].nodes, vec!["a", "b"]);
    }
}
