use crate::output::{paginated_items, print_json, print_json_lines, ListOutputControls};
use crate::{
    selected_permission_guard, selected_read_permission_filter, CanvasCommand, Cli, CliError,
    OutputFormat,
};
use serde_json::Value;
use std::fmt::Write as _;
use vulcan_core::canvas_query::{
    list_canvases, load_indexed_canvas, load_indexed_drawing, resolve_canvas_path,
    summarize_canvas, summarize_drawing, validate_canvas, validate_drawing, CanvasIssue,
    CanvasKind, CanvasListItem, CanvasRefRecord, CanvasSummary, DrawingSummary, IndexedCanvas,
    IndexedDrawing,
};
use vulcan_core::{PermissionGuard as _, VaultPaths};

pub(crate) fn handle_canvas_command(
    cli: &Cli,
    paths: &VaultPaths,
    path: Option<&str>,
    command: Option<&CanvasCommand>,
    list_controls: &ListOutputControls,
) -> Result<(), CliError> {
    let readable = |reference: &str| -> Result<String, CliError> {
        let path = resolve_canvas_path(paths, reference).map_err(CliError::operation)?;
        selected_permission_guard(cli, paths)?
            .check_read_path(&path)
            .map_err(CliError::operation)?;
        Ok(path)
    };
    let shown = match (command, path) {
        (Some(CanvasCommand::Show { path }), _) => Some(path.as_str()),
        (None, path) => path,
        _ => None,
    };
    if let Some(path) = shown {
        let path = readable(path)?;
        if CanvasKind::of_path(&path) == CanvasKind::Excalidraw {
            let summary = summarize_drawing(paths, &path).map_err(CliError::operation)?;
            return print_drawing_summary(cli.output, &summary);
        }
        let summary = summarize_canvas(paths, &path).map_err(CliError::operation)?;
        return print_canvas_summary(cli.output, &summary);
    }
    match (command, path) {
        (Some(CanvasCommand::List | CanvasCommand::Show { .. }) | None, _) => {
            let filter = selected_read_permission_filter(cli, paths)?;
            let canvases = list_canvases(paths, filter.as_ref()).map_err(CliError::operation)?;
            print_canvas_list(cli.output, &canvases, list_controls)
        }
        (Some(CanvasCommand::Nodes { path }), _) => {
            let path = readable(path)?;
            if CanvasKind::of_path(&path) == CanvasKind::Excalidraw {
                let drawing = load_indexed_drawing(paths, &path).map_err(CliError::operation)?;
                return print_drawing_elements(cli.output, &drawing);
            }
            let canvas = load_indexed_canvas(paths, &path).map_err(CliError::operation)?;
            print_canvas_nodes(cli.output, &canvas)
        }
        (Some(CanvasCommand::Edges { path }), _) => {
            let path = readable(path)?;
            if CanvasKind::of_path(&path) == CanvasKind::Excalidraw {
                return Err(CliError::operation(format!(
                    "{path} is an Excalidraw drawing, which has no edges; \
                     `vulcan canvas nodes` lists its arrows with the elements they join"
                )));
            }
            let canvas = load_indexed_canvas(paths, &path).map_err(CliError::operation)?;
            print_canvas_edges(cli.output, &canvas)
        }
        (Some(CanvasCommand::Refs { path }), _) => {
            let path = readable(path)?;
            if CanvasKind::of_path(&path) == CanvasKind::Excalidraw {
                let drawing = load_indexed_drawing(paths, &path).map_err(CliError::operation)?;
                return print_refs(
                    cli.output,
                    &drawing.path,
                    drawing.valid,
                    drawing.error.as_deref(),
                    &drawing.refs,
                );
            }
            let canvas = load_indexed_canvas(paths, &path).map_err(CliError::operation)?;
            print_refs(
                cli.output,
                &canvas.path,
                canvas.valid,
                canvas.error.as_deref(),
                &canvas.refs,
            )
        }
        (Some(CanvasCommand::Validate { path }), _) => validate(cli, paths, path),
    }
}

/// `vulcan canvas validate`: the file as written, indexed or not.
fn validate(cli: &Cli, paths: &VaultPaths, path: &str) -> Result<(), CliError> {
    let target = if paths.vault_root().join(path).is_file() {
        path.trim_start_matches("./").to_string()
    } else {
        resolve_canvas_path(paths, path).map_err(CliError::operation)?
    };
    selected_permission_guard(cli, paths)?
        .check_read_path(&target)
        .map_err(CliError::operation)?;
    let drawing = CanvasKind::of_path(&target) == CanvasKind::Excalidraw;
    let report = if drawing {
        validate_drawing(paths, &target)
    } else {
        validate_canvas(paths, &target)
    }
    .map_err(CliError::operation)?;
    match cli.output {
        OutputFormat::Human | OutputFormat::Markdown => {
            println!(
                "{}: {}",
                report.path,
                if report.valid { "valid" } else { "invalid" }
            );
            print_issues("Error", &report.errors);
            print_issues("Warning", &report.warnings);
        }
        OutputFormat::Json => print_json(&report)?,
    }
    if report.valid {
        Ok(())
    } else {
        Err(CliError::issues(format!(
            "{} is not a valid {}",
            report.path,
            if drawing { "drawing" } else { "canvas" }
        )))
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

fn print_canvas_summary(output: OutputFormat, summary: &CanvasSummary) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            println!("{}", summary.path);
            if let Some(error) = &summary.error {
                println!("Invalid: {error}");
                return Ok(());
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
            Ok(())
        }
        OutputFormat::Json => print_json(summary),
    }
}

fn print_drawing_summary(output: OutputFormat, summary: &DrawingSummary) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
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
                return Ok(());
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
            Ok(())
        }
        OutputFormat::Json => print_json(summary),
    }
}

fn print_drawing_elements(output: OutputFormat, drawing: &IndexedDrawing) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if let Some(error) = &drawing.error {
                println!("{} is invalid: {error}", drawing.path);
            }
            for element in &drawing.elements {
                let mut line = format!(
                    "- {} [{}] at ({}, {}) {}x{}",
                    element.id,
                    element.element_type,
                    element.x,
                    element.y,
                    element.width,
                    element.height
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
            Ok(())
        }
        OutputFormat::Json => print_json(&serde_json::json!({
            "path": drawing.path,
            "valid": drawing.valid,
            "elements": drawing.elements,
        })),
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

fn print_canvas_nodes(output: OutputFormat, canvas: &IndexedCanvas) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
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
            Ok(())
        }
        OutputFormat::Json => print_json(&serde_json::json!({
            "path": canvas.path,
            "valid": canvas.valid,
            "nodes": canvas.nodes,
        })),
    }
}

fn print_canvas_edges(output: OutputFormat, canvas: &IndexedCanvas) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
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
            Ok(())
        }
        OutputFormat::Json => print_json(&serde_json::json!({
            "path": canvas.path,
            "valid": canvas.valid,
            "edges": canvas.edges,
        })),
    }
}

fn print_refs(
    output: OutputFormat,
    path: &str,
    valid: bool,
    error: Option<&str>,
    refs: &[CanvasRefRecord],
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if let Some(error) = error {
                println!("{path} is invalid: {error}");
            }
            if refs.is_empty() {
                println!("No file references.");
            }
            for reference in refs {
                print_ref(reference);
            }
            Ok(())
        }
        OutputFormat::Json => print_json(&serde_json::json!({
            "path": path,
            "valid": valid,
            "refs": refs,
        })),
    }
}
