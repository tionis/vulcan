use crate::output::{paginated_items, print_json, print_json_lines, ListOutputControls};
use crate::{
    selected_permission_guard, selected_read_permission_filter, CanvasCommand, Cli, CliError,
    OutputFormat,
};
use serde_json::Value;
use std::fmt::Write as _;
use vulcan_core::canvas_query::{
    list_canvases, load_indexed_canvas, resolve_canvas_path, summarize_canvas, validate_canvas,
    CanvasIssue, CanvasListItem, CanvasRefRecord, CanvasSummary, IndexedCanvas,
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
    match (command, path) {
        (Some(CanvasCommand::List), _) | (None, None) => {
            let filter = selected_read_permission_filter(cli, paths)?;
            let canvases = list_canvases(paths, filter.as_ref()).map_err(CliError::operation)?;
            print_canvas_list(cli.output, &canvases, list_controls)
        }
        (Some(CanvasCommand::Show { path }), _) => {
            let summary = summarize_canvas(paths, &readable(path)?).map_err(CliError::operation)?;
            print_canvas_summary(cli.output, &summary)
        }
        (None, Some(path)) => {
            let summary = summarize_canvas(paths, &readable(path)?).map_err(CliError::operation)?;
            print_canvas_summary(cli.output, &summary)
        }
        (Some(CanvasCommand::Nodes { path }), _) => {
            let canvas =
                load_indexed_canvas(paths, &readable(path)?).map_err(CliError::operation)?;
            print_canvas_nodes(cli.output, &canvas)
        }
        (Some(CanvasCommand::Edges { path }), _) => {
            let canvas =
                load_indexed_canvas(paths, &readable(path)?).map_err(CliError::operation)?;
            print_canvas_edges(cli.output, &canvas)
        }
        (Some(CanvasCommand::Refs { path }), _) => {
            let canvas =
                load_indexed_canvas(paths, &readable(path)?).map_err(CliError::operation)?;
            print_canvas_refs(cli.output, &canvas)
        }
        (Some(CanvasCommand::Validate { path }), _) => {
            // The file as written, indexed or not.
            let target = if paths.vault_root().join(path).is_file() {
                path.trim_start_matches("./").to_string()
            } else {
                resolve_canvas_path(paths, path).map_err(CliError::operation)?
            };
            selected_permission_guard(cli, paths)?
                .check_read_path(&target)
                .map_err(CliError::operation)?;
            let report = validate_canvas(paths, &target).map_err(CliError::operation)?;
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
                    "{} is not a valid canvas",
                    report.path
                )))
            }
        }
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
                let mut line = format!(
                    "- {} ({} node(s), {} edge(s))",
                    canvas.path, canvas.nodes, canvas.edges
                );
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

fn print_canvas_refs(output: OutputFormat, canvas: &IndexedCanvas) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            print_invalid(canvas);
            if canvas.refs.is_empty() {
                println!("No file references.");
            }
            for reference in &canvas.refs {
                print_ref(reference);
            }
            Ok(())
        }
        OutputFormat::Json => print_json(&serde_json::json!({
            "path": canvas.path,
            "valid": canvas.valid,
            "refs": canvas.refs,
        })),
    }
}
