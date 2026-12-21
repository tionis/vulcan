//! `vulcan wb`: the worldbuilding model over an mdbase collection.

use crate::output::print_json;
use crate::{selected_permission_guard, Cli, CliError, OutputFormat, WbCommand};
use serde_json::Value;
use vulcan_app::worldbuilding::{
    build_wb_check_report, build_wb_explanation, wb_read_scope, WbCheckReport,
};
use vulcan_core::worldbuilding::check::{WbExplainRequest, WbExplanation, WbSeverity};
use vulcan_core::worldbuilding::overlay::Audience;
use vulcan_core::VaultPaths;

pub(crate) fn handle_wb_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &WbCommand,
) -> Result<(), CliError> {
    let scope = wb_read_scope(paths, &selected_permission_guard(cli, paths)?)?;
    let filter = (!scope.filter.path_permission().is_unrestricted()
        || scope.filter.has_readable_notes())
    .then_some(&scope.filter);
    match command {
        WbCommand::Check { path } => {
            let report = build_wb_check_report(paths, path.as_deref(), filter)?;
            print_check(cli.output, &report)?;
            if report.valid {
                Ok(())
            } else {
                Err(CliError::issues(format!(
                    "{} worldbuilding error(s) found",
                    report.errors
                )))
            }
        }
        WbCommand::Explain {
            note,
            at,
            op,
            field,
            branch,
            players,
            canon_floor,
        } => {
            let request = WbExplainRequest {
                note: note.clone(),
                op: op.clone(),
                at: at.clone(),
                field: field.clone(),
                branch: branch.clone(),
                // A profile that cannot read every GM note gets the
                // players' view: a GM view would be missing them.
                audience: if *players || scope.hides_gm_notes {
                    Audience::Players
                } else {
                    Audience::Gm
                },
                canon_floor: canon_floor.clone(),
            };
            let explanation = build_wb_explanation(paths, &request, filter)?;
            if cli.output == OutputFormat::Json {
                return print_json(&explanation);
            }
            print_explanation(&explanation, at);
            Ok(())
        }
    }
}

/// A value or a status as one line of text.
fn answer_text(answer: &Value) -> String {
    let compact = |value: &Value| match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    match answer.get("status").and_then(Value::as_str) {
        Some("value") => {
            let approximate = if answer["approximate"] == Value::Bool(true) {
                " (approximate)"
            } else {
                ""
            };
            let value = &answer["value"];
            let shown = if value.get("within").is_some() || value.get("frame").is_some() {
                place_text(value)
            } else {
                compact(value)
            };
            format!("{shown}{approximate}")
        }
        Some(status) => match answer.get("why").or_else(|| answer.get("what")) {
            Some(why) => format!("{status} ({})", compact(why)),
            None => status.to_string(),
        },
        None => compact(answer),
    }
}

/// A place (C28): the frame and its coordinates, then the containers.
fn place_text(place: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(frame) = place.get("frame").and_then(Value::as_str) {
        let number = |key: &str| place.get(key).filter(|value| value.is_number());
        let at = match (number("x"), number("y"), number("lat"), number("lon")) {
            (Some(x), Some(y), _, _) => format!(" at {x}, {y}"),
            (_, _, Some(lat), Some(lon)) => format!(" at {lat}, {lon}"),
            _ => String::new(),
        };
        parts.push(format!("{frame}{at}"));
    }
    let within: Vec<&str> = place
        .get("within")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !within.is_empty() {
        parts.push(format!("within {}", within.join(", ")));
    }
    if parts.is_empty() {
        "nowhere known".to_string()
    } else {
        parts.join(", ")
    }
}

/// A time value briefly: its `t`, `ca.` when approximate.
fn time_text(value: &Value) -> String {
    match (value.get("kind").and_then(Value::as_str), value.get("t")) {
        (Some("exact"), Some(t)) => t.to_string(),
        (Some("approx"), Some(t)) => format!("ca. {t}"),
        _ => value.to_string(),
    }
}

/// A claimed value: span edges as `from … to …`, anything else as is.
fn claim_text(value: &Value) -> String {
    let edges: Vec<String> = ["from", "to"]
        .into_iter()
        .filter_map(|edge| value.get(edge).map(|t| format!("{edge} {}", time_text(t))))
        .collect();
    match value {
        Value::String(text) => text.clone(),
        Value::Object(_) if !edges.is_empty() => edges.join(" "),
        other => other.to_string(),
    }
}

fn source_text(source: &Value) -> String {
    let field = |key: &str| source.get(key).and_then(Value::as_str);
    let key = field("key").map_or_else(String::new, |key| format!(" [{key}]"));
    let by = field("by").map_or_else(String::new, |by| format!(", by {by}"));
    format!(
        "{}{key} ({}, {}, {}{by})",
        field("note").unwrap_or("?"),
        field("layer").unwrap_or("?"),
        field("canon").unwrap_or("?"),
        field("stance").unwrap_or("truth"),
    )
}

fn print_explanation(explanation: &WbExplanation, at: &str) {
    let result = &explanation.result;
    let view = match explanation.view.audience {
        Audience::Players => "players",
        Audience::Gm => "gm",
        Audience::Private => "private",
    };
    let timeline = explanation.timeline.as_deref().unwrap_or("implicit");
    let question = match (explanation.query.op.as_str(), &explanation.query.field) {
        ("value", Some(field)) => format!("value of {field}"),
        ("value", None) => "value of status".to_string(),
        (op, _) => op.to_string(),
    };
    println!(
        "{} {question} at {at} (timeline {timeline}, {view} view)",
        explanation.path
    );
    let answer = &result["answer"];
    if explanation.query.op == "position" && answer.get("status").is_none() {
        if let Some(tracks) = answer.as_object() {
            for (track, answer) in tracks {
                println!("  {track}: {}", answer_text(answer));
            }
        }
    } else {
        println!("  {}", answer_text(answer));
    }
    for (title, key) in [("sources", "sources"), ("claims", "claims")] {
        let items = result[key].as_array().map_or(&[][..], Vec::as_slice);
        if items.is_empty() {
            continue;
        }
        println!("{title}:");
        for item in items {
            match item.get("source") {
                Some(source) => {
                    let value = item.get("value").unwrap_or(&Value::Null);
                    println!("  {}: {}", claim_text(value), source_text(source));
                }
                None => println!("  {}", source_text(item)),
            }
        }
    }
    for (title, key) in [("suggestions", "suggestions"), ("warnings", "warnings")] {
        let items = result[key].as_array().map_or(&[][..], Vec::as_slice);
        if items.is_empty() {
            continue;
        }
        println!("{title}:");
        for item in items {
            println!("  {item}");
        }
    }
}

fn print_check(output: OutputFormat, report: &WbCheckReport) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(report);
    }
    for diagnostic in &report.diagnostics {
        let severity = match diagnostic.severity {
            WbSeverity::Error => "error",
            WbSeverity::Warning => "warning",
        };
        let at = if diagnostic.at.is_empty() {
            String::new()
        } else {
            format!(" {}", diagnostic.at)
        };
        let label = diagnostic
            .label
            .as_deref()
            .map_or_else(String::new, |label| format!(" ({label})"));
        println!(
            "{}{at}{label}: {severity} {}: {}",
            diagnostic.path, diagnostic.code, diagnostic.message
        );
    }
    println!(
        "{} notes checked against pack {}: {} error(s), {} warning(s)",
        report.notes, report.pack, report.errors, report.warnings
    );
    Ok(())
}
