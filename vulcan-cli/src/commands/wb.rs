//! `vulcan wb`: the worldbuilding model over an mdbase collection.

use crate::output::print_json;
use crate::{selected_permission_guard, Cli, CliError, OutputFormat, WbCommand};
use serde_json::Value;
use vulcan_app::worldbuilding::{
    build_wb_check_report_since, build_wb_explanation, refresh_wb_sort_derived, wb_read_scope,
    WbCheckReport, WbRefreshReport, WbRefreshRequest,
};
use vulcan_core::worldbuilding::check::{WbExplainRequest, WbExplanation, WbLabels, WbSeverity};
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
        WbCommand::Check { path, since } => {
            let report =
                build_wb_check_report_since(paths, path.as_deref(), filter, since.as_deref())?;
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
        WbCommand::Refresh {
            path,
            dry_run,
            no_commit,
        } => {
            let report = refresh_wb_sort_derived(
                paths,
                &WbRefreshRequest {
                    path: path.as_deref(),
                    filter,
                    permission_profile: cli.permissions.as_deref(),
                    hides_gm_notes: scope.hides_gm_notes,
                    dry_run: *dry_run,
                    no_commit: *no_commit,
                },
            )?;
            print_refresh(cli.output, &report)?;
            if report.skipped.is_empty() {
                Ok(())
            } else {
                Err(CliError::issues(format!(
                    "{} note(s) could not be refreshed",
                    report.skipped.len()
                )))
            }
        }
        WbCommand::Explain {
            note,
            at,
            op,
            frame,
            field,
            branch,
            players,
            canon_floor,
            lang,
            prepared,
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
                prepared: *prepared,
                frame: frame.clone(),
            };
            let explanation = build_wb_explanation(paths, &request, filter)?;
            if cli.output == OutputFormat::Json {
                return print_json(&explanation);
            }
            let lang = lang
                .clone()
                .or_else(|| explanation.content_lang.clone())
                .unwrap_or_else(|| "en".to_string());
            print_explanation(&explanation, at, &lang);
            Ok(())
        }
    }
}

/// Labels from the pack in one language.
struct Labels<'a> {
    labels: &'a WbLabels,
    lang: &'a str,
}

impl Labels<'_> {
    fn get(&self, group: &str, code: &str) -> String {
        self.labels.label(group, code, self.lang, &[])
    }

    fn with(&self, group: &str, code: &str, params: &[(&str, &str)]) -> String {
        self.labels.label(group, code, self.lang, params)
    }
}

/// A value or a status as one line of text, statuses as the pack's labels
/// (core's `answerText`).
fn answer_text(answer: &Value, labels: &Labels<'_>) -> String {
    let compact = |value: &Value| match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    let shown = |value: &Value| {
        if let Some(shape) = value.get("shape").and_then(Value::as_str) {
            // An outline or line (C75): its kind, label and point count.
            let points = value["points"].as_array().map_or(0, Vec::len);
            let label = value["label"]
                .as_str()
                .map_or_default(|label| format!(" \"{label}\""));
            let frame = value["frame"].as_str().unwrap_or("?");
            format!("{shape}{label} in {frame}, {points} points")
        } else if value.get("within").is_some() || value.get("frame").is_some() {
            place_text(value)
        } else {
            compact(value)
        }
    };
    let Some(status) = answer.get("status").and_then(Value::as_str) else {
        return compact(answer);
    };
    match status {
        "value" => {
            let value = shown(&answer["value"]);
            if answer["approximate"] == Value::Bool(true) {
                format!("{value} ({})", labels.get("status", "approximate"))
            } else {
                value
            }
        }
        "possibly" => {
            let readings: Vec<String> = answer["readings"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|reading| shown(&reading["value"]))
                .collect();
            let n = readings.len().to_string();
            format!(
                "{} ({})",
                readings.join(" / "),
                labels.with("status", "possibly", &[("n", &n)])
            )
        }
        "unknown" => {
            let why = answer["why"]
                .as_str()
                .map_or_else(String::new, |why| labels.get("why", why));
            labels.with("status", "unknown", &[("why", &why)])
        }
        "unsupported" => {
            let what = answer.get("what").map_or_else(String::new, compact);
            labels.with("status", "unsupported", &[("what", &what)])
        }
        "by_branch" => {
            let branches: Vec<String> = answer["answers"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(branch, answer)| format!("{branch}: {}", answer_text(answer, labels)))
                .collect();
            format!(
                "{} ({})",
                branches.join("; "),
                labels.get("status", "by_branch")
            )
        }
        other => labels.get("status", other),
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

/// A source: note and key, then layer, canon and stance as labels.
fn source_text(source: &Value, labels: &Labels<'_>) -> String {
    let field = |key: &str| source.get(key).and_then(Value::as_str);
    let key = field("key").map_or_else(String::new, |key| format!(" [{key}]"));
    let label =
        |group: &str, key: &str, default: &str| labels.get(group, field(key).unwrap_or(default));
    let by = field("by").map_or_else(String::new, |by| format!(": {by}"));
    format!(
        "{}{key} ({}, {}, {}{by})",
        field("note").unwrap_or("?"),
        label("layer", "layer", "?"),
        label("canon", "canon", "?"),
        label("stance", "stance", "truth"),
    )
}

/// The trace's lines (core's `traceRows`): a mark, the item, why it
/// closed, and its outcome.
fn trace_lines(trace: &Value, labels: &Labels<'_>) -> Vec<String> {
    if trace.get("visible") == Some(&Value::Bool(false)) {
        return Vec::new();
    }
    let line = |track: Option<&str>, item: &Value| {
        let outcome = item["outcome"].as_str().unwrap_or_default();
        let mark = match outcome {
            "chosen" | "reading" => '●',
            "retracted" | "replaced" => '✕',
            "claim" | "variant" => '┄',
            _ => '○',
        };
        let prefix = track.map_or_else(String::new, |name| format!("{name}: "));
        let source = item
            .get("source")
            .map_or_else(String::new, |source| source_text(source, labels));
        let closed = item["closed"].as_str().map_or_else(String::new, |closed| {
            format!(" ({})", labels.get("closed", closed))
        });
        let by = item
            .get("by")
            .filter(|by| by.is_object())
            .map_or_else(String::new, |by| format!(" {}", source_text(by, labels)));
        format!(
            "{mark} {prefix}{source}{closed} → {}{by}",
            labels.get("outcome", outcome)
        )
    };
    if let Some(items) = trace.get("items").and_then(Value::as_array) {
        return items.iter().map(|item| line(None, item)).collect();
    }
    if trace.get("from").is_some() || trace.get("to").is_some() {
        // An `exists` trace: the edges of the span and where they come from.
        return ["from", "to"]
            .into_iter()
            .map(|edge| {
                let Some(found) = trace.get(edge).filter(|found| found.is_object()) else {
                    return format!("{edge}: –");
                };
                let value = &found["value"];
                let shown = value
                    .get("display")
                    .and_then(Value::as_str)
                    .map_or_else(|| time_text(value), str::to_string);
                let source = found.get("source").map_or_else(String::new, |source| {
                    format!(", {}", source_text(source, labels))
                });
                format!("{edge}: {shown}{source}")
            })
            .collect();
    }
    trace
        .get("tracks")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .flat_map(|(track, items)| {
            items
                .as_array()
                .into_iter()
                .flatten()
                .map(move |item| (track.as_str(), item))
        })
        .map(|(track, item)| line(Some(track), item))
        .collect()
}

fn print_explanation(explanation: &WbExplanation, at: &str, lang: &str) {
    let labels = Labels {
        labels: &explanation.labels,
        lang,
    };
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
                println!("  {track}: {}", answer_text(answer, &labels));
            }
        }
    } else {
        println!("  {}", answer_text(answer, &labels));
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
                    println!("  {}: {}", claim_text(value), source_text(source, &labels));
                }
                None => println!("  {}", source_text(item, &labels)),
            }
        }
    }
    let trace = trace_lines(&result["trace"], &labels);
    if !trace.is_empty() {
        println!("trace:");
        for line in trace {
            println!("  {line}");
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

fn print_refresh(output: OutputFormat, report: &WbRefreshReport) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(report);
    }
    for change in &report.changes {
        let before = change
            .before
            .map_or_else(|| "missing".to_string(), |before| before.to_string());
        println!(
            "{} {}.sort_derived: {before} -> {}",
            change.path, change.at, change.after
        );
    }
    for skip in &report.skipped {
        println!("{}: not refreshed: {}", skip.path, skip.reason);
    }
    let verb = if report.dry_run {
        "would be refreshed"
    } else {
        "refreshed"
    };
    println!(
        "{} value(s) in {} note(s) {verb}",
        report.changes.len(),
        report.changed_paths.len()
    );
    Ok(())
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
