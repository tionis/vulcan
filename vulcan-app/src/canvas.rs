//! Canvases and Excalidraw drawings as `vulcan canvas` and the daemon's
//! `/{id}/canvas` routes report them (roadmap 18.4, 18.7, 18.8.2).
//!
//! Everything is read under the caller's permission guard: a canvas or
//! drawing the guard hides is not found, with the message a missing one
//! gets, and a file it names that the guard hides reads as `missing`, so
//! neither the answer nor its counts reveal which hidden files exist.

use serde::Serialize;
use serde_json::{json, Value};
use vulcan_core::canvas_query::{
    self, CanvasKind, CanvasListItem, CanvasQueryError, CanvasSummary, CanvasValidationReport,
    DrawingSummary, IndexedCanvas, IndexedDrawing,
};
use vulcan_core::{PermissionFilter, PermissionGuard, VaultPaths};

/// What to report about one canvas or drawing, one per `vulcan canvas`
/// subcommand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanvasView {
    /// Counts, references, and groups (or a drawing's text).
    Summary,
    /// A canvas's nodes or a drawing's elements.
    Nodes,
    /// A canvas's edges; drawings have none.
    Edges,
    /// The vault files it names and whether the reader finds them.
    Refs,
    /// The file as written, indexed or not.
    Validate,
}

impl CanvasView {
    /// The view a name (`summary`, `nodes`, `edges`, `refs`, `validate`)
    /// selects.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "summary" => Self::Summary,
            "nodes" => Self::Nodes,
            "edges" => Self::Edges,
            "refs" => Self::Refs,
            "validate" => Self::Validate,
            _ => return None,
        })
    }
}

/// One canvas or drawing reported in a [`CanvasView`].
#[derive(Debug, Clone, PartialEq)]
pub enum CanvasReport {
    CanvasSummary(CanvasSummary),
    DrawingSummary(DrawingSummary),
    CanvasNodes(IndexedCanvas),
    DrawingElements(IndexedDrawing),
    CanvasEdges(IndexedCanvas),
    CanvasRefs(IndexedCanvas),
    DrawingRefs(IndexedDrawing),
    Validation {
        report: CanvasValidationReport,
        drawing: bool,
    },
}

impl CanvasReport {
    /// The report as `vulcan canvas --output json` prints it.
    #[must_use]
    pub fn to_json(&self) -> Value {
        match self {
            Self::CanvasSummary(summary) => value(summary),
            Self::DrawingSummary(summary) => value(summary),
            Self::CanvasNodes(canvas) => json!({
                "path": canvas.path,
                "valid": canvas.valid,
                "nodes": canvas.nodes,
            }),
            Self::DrawingElements(drawing) => json!({
                "path": drawing.path,
                "valid": drawing.valid,
                "elements": drawing.elements,
            }),
            Self::CanvasEdges(canvas) => json!({
                "path": canvas.path,
                "valid": canvas.valid,
                "edges": canvas.edges,
            }),
            Self::CanvasRefs(canvas) => json!({
                "path": canvas.path,
                "valid": canvas.valid,
                "refs": canvas.refs,
            }),
            Self::DrawingRefs(drawing) => json!({
                "path": drawing.path,
                "valid": drawing.valid,
                "refs": drawing.refs,
            }),
            Self::Validation { report, .. } => value(report),
        }
    }
}

fn value(value: &impl Serialize) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// Why a canvas could not be reported.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CanvasError {
    /// `not_found` (also for hidden canvases), `ambiguous`,
    /// `wrong_kind`, `cache_missing`, or `failed`.
    pub code: &'static str,
    pub message: String,
}

impl std::fmt::Display for CanvasError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CanvasError {}

impl From<CanvasQueryError> for CanvasError {
    fn from(error: CanvasQueryError) -> Self {
        let code = match &error {
            CanvasQueryError::NotFound(_) => "not_found",
            CanvasQueryError::Ambiguous { .. } => "ambiguous",
            CanvasQueryError::WrongKind { .. } => "wrong_kind",
            CanvasQueryError::CacheMissing => "cache_missing",
            CanvasQueryError::Io(_) | CanvasQueryError::Sqlite(_) => "failed",
        };
        Self {
            code,
            message: error.to_string(),
        }
    }
}

impl CanvasError {
    fn failed(error: impl std::fmt::Display) -> Self {
        Self {
            code: "failed",
            message: error.to_string(),
        }
    }
}

/// The read filter `guard` imposes, if it restricts anything, with its
/// notes resolved against the index so `tag:` rules hold.
fn read_filter(
    paths: &VaultPaths,
    guard: &impl PermissionGuard,
) -> Result<Option<PermissionFilter>, CanvasError> {
    let filter = guard.read_filter();
    let permission = filter.path_permission();
    if permission.is_unrestricted() {
        return Ok(None);
    }
    if !permission.mentions_tags() {
        return Ok(Some(filter));
    }
    let notes = vulcan_core::properties::load_readable_note_paths(paths, &filter)
        .map_err(CanvasError::failed)?;
    Ok(Some(filter.with_readable_notes(notes)))
}

/// Every indexed canvas and drawing `guard` lets the reader see, by path.
///
/// # Errors
///
/// When the cache is missing or cannot be read.
pub fn list_canvases(
    paths: &VaultPaths,
    guard: &impl PermissionGuard,
) -> Result<Vec<CanvasListItem>, CanvasError> {
    let filter = read_filter(paths, guard)?;
    Ok(canvas_query::list_canvases(paths, filter.as_ref())?)
}

/// One canvas or drawing that `reference` names (a path, the path without
/// its extension, or a unique name), reported in `view`.
///
/// # Errors
///
/// When nothing the reader may see matches `reference` (`not_found`),
/// several do (`ambiguous`), a drawing is asked for its edges
/// (`wrong_kind`), or the cache cannot be read.
pub fn canvas_report(
    paths: &VaultPaths,
    guard: &impl PermissionGuard,
    reference: &str,
    view: CanvasView,
) -> Result<CanvasReport, CanvasError> {
    let filter = read_filter(paths, guard)?;
    let filter = filter.as_ref();
    if view == CanvasView::Validate {
        return validate(paths, reference, filter);
    }
    let path = canvas_query::resolve_canvas_path(paths, reference, filter)?;
    let drawing = CanvasKind::of_path(&path) == CanvasKind::Excalidraw;
    Ok(match (view, drawing) {
        (CanvasView::Summary, false) => {
            CanvasReport::CanvasSummary(canvas_query::summarize_canvas(paths, &path, filter)?)
        }
        (CanvasView::Summary, true) => {
            CanvasReport::DrawingSummary(canvas_query::summarize_drawing(paths, &path, filter)?)
        }
        (CanvasView::Nodes, false) => {
            CanvasReport::CanvasNodes(canvas_query::load_indexed_canvas(paths, &path, filter)?)
        }
        (CanvasView::Nodes, true) => {
            CanvasReport::DrawingElements(canvas_query::load_indexed_drawing(paths, &path, filter)?)
        }
        (CanvasView::Edges, false) => {
            CanvasReport::CanvasEdges(canvas_query::load_indexed_canvas(paths, &path, filter)?)
        }
        (CanvasView::Edges, true) => {
            return Err(CanvasError {
                code: "wrong_kind",
                message: format!(
                    "{path} is an Excalidraw drawing, which has no edges; \
                     `vulcan canvas nodes` lists its arrows with the elements they join"
                ),
            })
        }
        (CanvasView::Refs, false) => {
            CanvasReport::CanvasRefs(canvas_query::load_indexed_canvas(paths, &path, filter)?)
        }
        (CanvasView::Refs, true) => {
            CanvasReport::DrawingRefs(canvas_query::load_indexed_drawing(paths, &path, filter)?)
        }
        (CanvasView::Validate, _) => return validate(paths, reference, filter),
    })
}

/// `vulcan canvas validate`: the file as written, read as a drawing or a
/// canvas by its name.
fn validate(
    paths: &VaultPaths,
    reference: &str,
    filter: Option<&PermissionFilter>,
) -> Result<CanvasReport, CanvasError> {
    let direct = reference.trim_start_matches("./");
    let path = if paths.vault_root().join(direct).is_file() {
        direct.to_string()
    } else {
        canvas_query::resolve_canvas_path(paths, reference, filter)?
    };
    let drawing = CanvasKind::of_path(&path) == CanvasKind::Excalidraw;
    let report = if drawing {
        canvas_query::validate_drawing(paths, reference, filter)
    } else {
        canvas_query::validate_canvas(paths, reference, filter)
    }?;
    Ok(CanvasReport::Validation { report, drawing })
}
