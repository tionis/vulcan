use crate::output::{paginated_items, print_json, print_json_lines, ListOutputControls};
use crate::{selected_permission_guard, CanvasCommand, Cli, CliError, OutputFormat};
use serde_json::Value;
use std::fmt::Write as _;
use vulcan_app::canvas::{canvas_report, list_canvases, CanvasReport, CanvasView};
use vulcan_core::canvas_query::{
    CanvasIssue, CanvasKind, CanvasListItem, CanvasRefRecord, CanvasSummary, DrawingSummary,
    IndexedCanvas, IndexedDrawing,
};
use vulcan_core::VaultPaths;

pub(crate) fn handle_canvas_command(
    cli: &Cli,
    paths: &VaultPaths,
    path: Option<&str>,
    command: Option<&CanvasCommand>,
    list_controls: &ListOutputControls,
) -> Result<(), CliError> {
    let guard = selected_permission_guard(cli, paths)?;
    let (reference, view) = match (command, path) {
        (Some(CanvasCommand::Show { path }), _) => (path.as_str(), CanvasView::Summary),
        (None, Some(path)) => (path, CanvasView::Summary),
        (Some(CanvasCommand::Nodes { path }), _) => (path.as_str(), CanvasView::Nodes),
        (Some(CanvasCommand::Edges { path }), _) => (path.as_str(), CanvasView::Edges),
        (Some(CanvasCommand::Refs { path }), _) => (path.as_str(), CanvasView::Refs),
        (Some(CanvasCommand::Validate { path }), _) => (path.as_str(), CanvasView::Validate),
        (Some(CanvasCommand::List) | None, _) => {
            let canvases = list_canvases(paths, &guard).map_err(CliError::operation)?;
            return print_canvas_list(cli.output, &canvases, list_controls);
        }
    };
    let report = canvas_report(paths, &guard, reference, view).map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        print_json(&report.to_json())?;
    } else {
        match &report {
            CanvasReport::CanvasSummary(summary) => print_canvas_summary(summary),
            CanvasReport::DrawingSummary(summary) => print_drawing_summary(summary),
            CanvasReport::CanvasNodes(canvas) => print_canvas_nodes(canvas),
            CanvasReport::DrawingElements(drawing) => print_drawing_elements(drawing),
            CanvasReport::CanvasEdges(canvas) => print_canvas_edges(canvas),
            CanvasReport::CanvasRefs(canvas) => {
                print_refs(&canvas.path, canvas.error.as_deref(), &canvas.refs);
            }
            CanvasReport::DrawingRefs(drawing) => {
                print_refs(&drawing.path, drawing.error.as_deref(), &drawing.refs);
            }
            CanvasReport::Validation { report, .. } => {
                println!(
                    "{}: {}",
                    report.path,
                    if report.valid { "valid" } else { "invalid" }
                );
                print_issues("Error", &report.errors);
                print_issues("Warning", &report.warnings);
            }
        }
    }
    match report {
        CanvasReport::Validation { report, drawing } if !report.valid => {
            Err(CliError::issues(format!(
                "{} is not a valid {}",
                report.path,
                if drawing { "drawing" } else { "canvas" }
            )))
        }
        _ => Ok(()),
    }
}

fn print_issues(kind: &str, issues: &[CanvasIssue]) {
    for issue in issues {
        println!("- {kind} [{}]: {}", issue.code, issue.message);
    }
}

fn print_canvas_list(
    output: OutputFormat,
    canvases: &[CanvasListItem],
    list_controls: &ListOutputControls,
) -> Result<(), CliError> {
    let visible = paginated_items(canvases, list_controls);
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if visible.is_empty() {
                println!("No indexed canvases.");
            }
            for canvas in visible {
                let mut line = match canvas.kind {
                    CanvasKind::Canvas => format!(
                        "- {} ({} node(s), {} edge(s))",
                        canvas.path, canvas.nodes, canvas.edges
                    ),
                    CanvasKind::Excalidraw => format!(
                        "- {} (excalidraw, {} element(s))",
                        canvas.path, canvas.nodes
                    ),
                };
                if canvas.broken_refs > 0 {
                    let _ = write!(line, ", {} broken reference(s)", canvas.broken_refs);
                }
                if !canvas.valid {
                    line.push_str(", invalid");
                }
                println!("{line}");
            }
            Ok(())
        }
        OutputFormat::Json => print_json_lines(
            visible
                .iter()
                .map(|canvas| serde_json::to_value(canvas).unwrap_or(Value::Null))
                .collect(),
            list_controls.fields.as_deref(),
        ),
    }
}

fn print_canvas_summary(summary: &CanvasSummary) {
    println!("{}", summary.path);
    if let Some(error) = &summary.error {
        println!("Invalid: {error}");
        return;
    }
    let counts = summary
        .node_counts
        .iter()
        .map(|(kind, count)| format!("{count} {kind}"))
        .collect::<Vec<_>>();
    println!(
        "Nodes: {}",
        if counts.is_empty() {
            "none".to_string()
        } else {
            counts.join(", ")
        }
    );
    println!("Edges: {}", summary.edge_count);
    println!(
        "File references: {} found, {} missing",
        summary.refs_found, summary.refs_missing
    );
    for reference in &summary.refs {
        print_ref(reference);
    }
    for group in &summary.groups {
        println!(
            "Group {}{}: {}",
            group.id,
            group
                .label
                .as_ref()
                .map_or_else(String::new, |label| format!(" ({label})")),
            if group.children.is_empty() {
                "empty".to_string()
            } else {
                group.children.join(", ")
            }
        );
    }
}

fn print_drawing_summary(summary: &DrawingSummary) {
    println!(
        "{} (excalidraw{})",
        summary.path,
        summary
            .format
            .as_ref()
            .map_or_else(String::new, |format| format!(", {format}"))
    );
    if let Some(error) = &summary.error {
        println!("Invalid: {error}");
        return;
    }
    let counts = summary
        .element_counts
        .iter()
        .map(|(kind, count)| format!("{count} {kind}"))
        .collect::<Vec<_>>();
    println!(
        "Elements: {}",
        if counts.is_empty() {
            "none".to_string()
        } else {
            counts.join(", ")
        }
    );
    println!(
        "File references: {} found, {} missing",
        summary.refs_found, summary.refs_missing
    );
    for reference in &summary.refs {
        print_ref(reference);
    }
    if !summary.text.is_empty() {
        println!("Text:");
        for text in &summary.text {
            println!("- {text}");
        }
    }
}

fn print_drawing_elements(drawing: &IndexedDrawing) {
    if let Some(error) = &drawing.error {
        println!("{} is invalid: {error}", drawing.path);
    }
    for element in &drawing.elements {
        let mut line = format!(
            "- {} [{}] at ({}, {}) {}x{}",
            element.id, element.element_type, element.x, element.y, element.width, element.height
        );
        if let Some(frame) = &element.frame {
            let _ = write!(line, " in {frame}");
        }
        if let (Some(start), Some(end)) = (&element.start, &element.end) {
            let _ = write!(line, " {start} --> {end}");
        }
        if let Some(container) = &element.container {
            let _ = write!(line, " on {container}");
        }
        if !element.preview.is_empty() {
            let _ = write!(line, ": {}", element.preview);
        }
        println!("{line}");
    }
}

fn print_ref(reference: &CanvasRefRecord) {
    println!(
        "- [{}] {}{} ({} `{}`)",
        reference.status,
        reference.target,
        reference.subpath.as_deref().unwrap_or(""),
        reference.field,
        reference.node_id
    );
}

fn print_invalid(canvas: &IndexedCanvas) {
    if let Some(error) = &canvas.error {
        println!("{} is invalid: {error}", canvas.path);
    }
}

fn print_canvas_nodes(canvas: &IndexedCanvas) {
    print_invalid(canvas);
    for node in &canvas.nodes {
        println!(
            "- {} [{}] at ({}, {}) {}x{}{}: {}",
            node.id,
            node.node_type,
            node.x,
            node.y,
            node.width,
            node.height,
            node.group
                .as_ref()
                .map_or_else(String::new, |group| format!(" in {group}")),
            node.preview
        );
    }
}

fn print_canvas_edges(canvas: &IndexedCanvas) {
    print_invalid(canvas);
    for edge in &canvas.edges {
        let arrow = match (edge.from_end.as_str(), edge.to_end.as_str()) {
            ("arrow", "arrow") => "<->",
            ("arrow", _) => "<--",
            (_, "arrow") => "-->",
            _ => "---",
        };
        println!(
            "- {}: {} ({}) {arrow} {} ({}){}",
            edge.id,
            edge.from_node,
            edge.from_preview,
            edge.to_node,
            edge.to_preview,
            edge.label
                .as_ref()
                .map_or_else(String::new, |label| format!(" \"{label}\""))
        );
    }
}

fn print_refs(path: &str, error: Option<&str>, refs: &[CanvasRefRecord]) {
    if let Some(error) = error {
        println!("{path} is invalid: {error}");
    }
    if refs.is_empty() {
        println!("No file references.");
    }
    for reference in refs {
        print_ref(reference);
    }
}
