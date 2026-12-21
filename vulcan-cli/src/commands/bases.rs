#![allow(clippy::too_many_lines)]

use crate::bases_tui;
use crate::commit::AutoCommitPolicy;
use crate::output::{
    markdown_table_header_lines, markdown_table_row, paginated_items, print_json, print_json_lines,
    print_selected_human_fields, render_human_value, ListOutputControls,
};
use crate::{
    export_rows, print_markdown_output, warn_auto_commit_if_needed, AnsiPalette, BasesCommand,
    BasesCreateReport, Cli, CliError, OutputFormat, ResolvedExport,
};
use serde_json::Value;
use std::io::{self, IsTerminal};
use vulcan_app::browse::evaluate_base_file_with_guard;
use vulcan_core::{
    bases_view_add, bases_view_delete, bases_view_edit, bases_view_rename, BaseViewGroupBy,
    BaseViewPatch, BaseViewSpec, BasesEvalReport, BasesViewEditReport, PermissionGuard, VaultPaths,
};

pub(crate) fn print_bases_report(
    output: OutputFormat,
    report: &BasesEvalReport,
    list_controls: &ListOutputControls,
    stdout_is_tty: bool,
    use_color: bool,
    export: Option<&ResolvedExport>,
) -> Result<(), CliError> {
    // JSON carries the full `wb` object; human output, `--fields` and CSV
    // its flat columns (spec 11.2).
    let rows = bases_rows(report, output != OutputFormat::Json);
    let visible_rows = paginated_items(&rows, list_controls);
    let export_rows_all = bases_rows(
        report,
        export.is_some_and(|export| export.format == crate::SavedExportFormat::Csv),
    );
    let export_rows_visible = paginated_items(&export_rows_all, list_controls);
    let palette = AnsiPalette::new(use_color);

    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if output == OutputFormat::Human && stdout_is_tty {
                println!(
                    "{} {}",
                    palette.cyan("Bases eval"),
                    palette.bold(&report.file)
                );
            }
            if rows.is_empty() {
                println!("No bases rows.");
            } else if let Some(fields) = list_controls.fields.as_deref() {
                for row in visible_rows {
                    print_selected_human_fields(row, fields);
                }
            } else {
                print_markdown_output(
                    output,
                    &render_bases_markdown(report, list_controls),
                    stdout_is_tty,
                    use_color,
                )?;
            }
            for view in &report.views {
                if let Some(plan) = view.plan.as_ref() {
                    println!(
                        "{} {}",
                        palette.cyan("Query plan:"),
                        view.name.as_deref().unwrap_or("(unnamed view)")
                    );
                    for line in crate::render_query_plan_lines(plan) {
                        println!("  {line}");
                    }
                }
            }

            export_rows(export_rows_visible, list_controls.fields.as_deref(), export)?;
            Ok(())
        }
        OutputFormat::Json => {
            export_rows(export_rows_visible, list_controls.fields.as_deref(), export)?;
            if list_controls.fields.is_some() {
                print_json_lines(visible_rows.to_vec(), list_controls.fields.as_deref())
            } else {
                print_json(report)
            }
        }
    }
}

pub(crate) fn print_bases_view_edit_report(
    output: OutputFormat,
    report: &BasesViewEditReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.dry_run {
                println!("Dry run: {}", report.action);
            } else {
                println!("{}", report.action);
            }
            println!(
                "{} views, {} diagnostics",
                report.eval.views.len(),
                report.eval.diagnostics.len()
            );
            for diag in &report.eval.diagnostics {
                let path = diag.path.as_deref().unwrap_or("(root)");
                let level = if diag.severity.is_info() {
                    "note"
                } else {
                    "warning"
                };
                println!("  {level} [{path}]: {}", diag.message);
            }
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

pub(crate) fn print_bases_create_report(
    output: OutputFormat,
    report: &BasesCreateReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.dry_run {
                println!("Would create {} from {}.", report.path, report.file);
            } else {
                println!("Created {} from {}.", report.path, report.file);
            }

            let view = report
                .view_name
                .as_deref()
                .map_or_else(|| format!("#{}", report.view_index + 1), ToOwned::to_owned);
            println!("View: {view}");
            println!(
                "Folder: {}",
                report.folder.as_deref().unwrap_or("<vault root>")
            );
            println!(
                "Template: {}",
                report.template.as_deref().unwrap_or("<none>")
            );

            if report.properties.is_empty() {
                println!("Properties: <none>");
            } else {
                println!("Properties:");
                for (key, value) in &report.properties {
                    println!("  {key}: {}", render_human_value(value));
                }
            }

            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

/// The flat worldbuilding columns of a row (spec 11.2): the `exists`
/// status, the direct container's name and the converted span start.
pub(crate) const WB_FLAT_COLUMNS: [&str; 3] = ["wb.exists", "wb.within", "wb.sort"];

fn wb_flat(wb: &Value, column: &str) -> Value {
    match column {
        "wb.exists" => wb["exists"]["status"].clone(),
        "wb.within" => wb["position"]["within_chain"]
            .get(0)
            .cloned()
            .unwrap_or(Value::Null),
        "wb.sort" if wb["sort"]["status"] == "value" => {
            let value = &wb["sort"]["value"];
            value
                .get("core")
                .filter(|core| !core.is_null())
                .or_else(|| value.get("lo"))
                .cloned()
                .unwrap_or(Value::Null)
        }
        _ => Value::Null,
    }
}

/// One flat record per row; `flat_wb` puts the worldbuilding answers in
/// their flat columns instead of the full `wb` object.
pub(crate) fn bases_rows(report: &BasesEvalReport, flat_wb: bool) -> Vec<Value> {
    report
        .views
        .iter()
        .flat_map(|view| {
            view.rows.iter().map(move |row| {
                let mut record = serde_json::json!({
                    "file": report.file,
                    "view_name": view.name,
                    "view_type": view.view_type,
                    "filters": view.filters,
                    "sort_by": view.sort_by,
                    "sort_descending": view.sort_descending,
                    "columns": view.columns,
                    "group_by": view.group_by,
                    "group_value": row.group_value,
                    "document_path": row.document_path,
                    "file_name": row.file_name,
                    "file_ext": row.file_ext,
                    "file_mtime": row.file_mtime,
                    "properties": row.properties,
                    "formulas": row.formulas,
                    "cells": row.cells,
                });
                if let Some(wb) = &row.wb {
                    if flat_wb {
                        for column in WB_FLAT_COLUMNS {
                            record[column] = wb_flat(wb, column);
                        }
                    } else {
                        record["wb"] = wb.clone();
                    }
                }
                record
            })
        })
        .collect()
}

pub(crate) fn render_bases_markdown(
    report: &BasesEvalReport,
    list_controls: &ListOutputControls,
) -> String {
    let mut row_index = 0_usize;
    let mut printed_any = false;
    let end = list_controls.limit.map_or(usize::MAX, |limit| {
        list_controls.offset.saturating_add(limit)
    });
    let mut sections = Vec::new();

    for view in &report.views {
        let mut visible_rows = Vec::new();
        for row in &view.rows {
            if row_index < list_controls.offset {
                row_index += 1;
                continue;
            }
            if row_index >= end {
                break;
            }
            visible_rows.push(row);
            row_index += 1;
        }

        if !visible_rows.is_empty() {
            sections.push(render_bases_view_markdown(view, &visible_rows));
            printed_any = true;
        }

        if row_index >= end {
            break;
        }
    }

    if !printed_any {
        sections.push("No bases rows.".to_string());
    }

    if !report.diagnostics.is_empty() {
        let mut diagnostics = vec!["## Diagnostics".to_string()];
        diagnostics.extend(report.diagnostics.iter().map(|diagnostic| {
            let note = if diagnostic.severity.is_info() {
                "note: "
            } else {
                ""
            };
            if let Some(path) = diagnostic.path.as_deref() {
                format!("- {note}{path}: {}", diagnostic.message)
            } else {
                format!("- {note}{}", diagnostic.message)
            }
        }));
        sections.push(diagnostics.join("\n"));
    }

    sections.join("\n\n")
}

fn render_bases_view_markdown(
    view: &vulcan_core::BasesEvaluatedView,
    rows: &[&vulcan_core::BasesRow],
) -> String {
    let visible_rows = rows.len();
    let name = view.name.as_deref().unwrap_or("view");
    let row_summary = if visible_rows == view.rows.len() {
        format!("{} rows", view.rows.len())
    } else {
        format!("{visible_rows} of {} rows", view.rows.len())
    };
    let mut lines = vec![format!("## {name} ({row_summary})")];
    if !view.columns.is_empty() {
        let columns = view
            .columns
            .iter()
            .map(|column| column.display_name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("Columns: {columns}"));
    }
    if let Some(group_by) = view.group_by.as_ref() {
        lines.push(format!(
            "Grouped by: {}{}",
            group_by.display_name,
            if group_by.descending { " (desc)" } else { "" }
        ));
    }
    if let Some(figure) = view.text_figure() {
        lines.push(format!("```text\n{figure}```"));
    }
    lines.push(render_bases_table_markdown(view, rows));
    lines.join("\n\n")
}

fn render_bases_table_markdown(
    view: &vulcan_core::BasesEvaluatedView,
    rows: &[&vulcan_core::BasesRow],
) -> String {
    let group_key = view
        .group_by
        .as_ref()
        .map(|group_by| group_by.property.as_str());
    let mut columns = view
        .columns
        .iter()
        .filter(|column| Some(column.key.as_str()) != group_key)
        .collect::<Vec<_>>();
    if columns.is_empty() {
        columns = view.columns.iter().collect();
    }
    let wb_columns: Vec<vulcan_core::BasesColumn> = if view.rows.iter().any(|row| row.wb.is_some())
    {
        WB_FLAT_COLUMNS
            .iter()
            .map(|key| vulcan_core::BasesColumn {
                key: (*key).to_string(),
                display_name: (*key).to_string(),
            })
            .collect()
    } else {
        Vec::new()
    };
    columns.extend(wb_columns.iter());

    let mut sections = Vec::new();
    if view.group_by.is_some() {
        let mut start = 0_usize;
        while start < rows.len() {
            let group_name = bases_group_name(rows[start]);
            let mut end = start + 1;
            while end < rows.len() && bases_group_name(rows[end]) == group_name {
                end += 1;
            }

            let group_rows = &rows[start..end];
            sections.push(format!(
                "### Group: {group_name} ({} rows)\n\n{}",
                group_rows.len(),
                render_bases_table_block_markdown(&columns, group_rows)
            ));
            start = end;
        }
    } else {
        sections.push(render_bases_table_block_markdown(&columns, rows));
    }
    sections.join("\n\n")
}

fn render_bases_table_block_markdown(
    columns: &[&vulcan_core::BasesColumn],
    rows: &[&vulcan_core::BasesRow],
) -> String {
    let headers = columns
        .iter()
        .map(|column| column.display_name.clone())
        .collect::<Vec<_>>();
    let column_count = headers.len();
    if column_count == 0 {
        return String::new();
    }

    let [header, separator] = markdown_table_header_lines(&headers, column_count);
    let mut lines = vec![header, separator];

    lines.extend(rows.iter().map(|row| {
        markdown_table_row(
            columns
                .iter()
                .map(|column| bases_cell_text(row, &column.key)),
            column_count,
        )
    }));
    lines.join("\n")
}

fn bases_group_name(row: &vulcan_core::BasesRow) -> String {
    row.group_value
        .as_ref()
        .map(render_human_value)
        .filter(|value| !value.is_empty() && value != "null")
        .unwrap_or_else(|| "Ungrouped".to_string())
}

fn bases_cell_text(row: &vulcan_core::BasesRow, key: &str) -> String {
    bases_value_for_key(row, key)
        .filter(|value| !value.is_null())
        .map(|value| render_human_value(&value))
        .filter(|value| !value.is_empty() && value != "null")
        .unwrap_or_else(|| "-".to_string())
}

fn bases_value_for_key(row: &vulcan_core::BasesRow, key: &str) -> Option<Value> {
    if WB_FLAT_COLUMNS.contains(&key) {
        return row.wb.as_ref().map(|wb| wb_flat(wb, key));
    }
    if let Some(value) = row.cells.get(key) {
        return Some(value.clone());
    }
    if let Some(value) = row.formulas.get(key) {
        return Some(value.clone());
    }

    match key {
        "file.path" => Some(Value::String(row.document_path.clone())),
        "file.name" => Some(Value::String(row.file_name.clone())),
        "file.ext" => Some(Value::String(row.file_ext.clone())),
        "file.mtime" => Some(Value::Number(row.file_mtime.into())),
        property => row.properties.get(property).cloned(),
    }
}

fn parse_view_options(options: &[String]) -> Result<Vec<vulcan_core::bases::ViewOption>, CliError> {
    options
        .iter()
        .map(|option| vulcan_core::parse_view_option(option))
        .collect::<Result<Vec<_>, _>>()
        .map_err(CliError::operation)
}

/// The vault path of a `.base` argument. A vault-relative path wins; a path
/// relative to the current directory, or an absolute one, inside the vault
/// is turned into its vault path, as note commands accept.
fn vault_base_path(paths: &VaultPaths, file: &str) -> String {
    if std::path::Path::new(file).is_relative() && paths.vault_root().join(file).is_file() {
        return file.to_string();
    }
    std::env::current_dir()
        .ok()
        .map(|current| current.join(file))
        .filter(|candidate| candidate.is_file())
        .and_then(|candidate| std::fs::canonicalize(candidate).ok())
        .and_then(|absolute| paths.resolve_relative_to_vault(&absolute))
        .map_or_else(
            || file.to_string(),
            |relative| relative.to_string_lossy().replace('\\', "/"),
        )
}

pub(crate) fn handle_bases_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &BasesCommand,
    list_controls: &ListOutputControls,
    stdout_is_tty: bool,
    use_stdout_color: bool,
) -> Result<(), CliError> {
    match command {
        BasesCommand::Eval {
            file,
            explain,
            at,
            timeline,
            players,
            export,
        } => {
            let file = &vault_base_path(paths, file);
            let guard = crate::selected_permission_guard(cli, paths)?;
            let report = vulcan_app::worldbuilding::evaluate_base_file_with_wb(
                paths,
                file,
                &guard,
                *explain,
                &vulcan_app::worldbuilding::WbBasesOptions {
                    at: at.clone(),
                    timeline: timeline.clone(),
                    players: *players,
                },
            )
            .map_err(CliError::operation)?;
            let export = crate::resolve_cli_export(export)?;
            print_bases_report(
                cli.output,
                &report,
                list_controls,
                stdout_is_tty,
                use_stdout_color,
                export.as_ref(),
            )?;
            Ok(())
        }
        BasesCommand::Create {
            file,
            title,
            dry_run,
            no_commit,
        } => {
            let file = &vault_base_path(paths, file);
            let guard = crate::selected_permission_guard(cli, paths)?;
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let report = crate::create_note_from_bases_view(
                paths,
                file,
                0,
                title.as_deref(),
                *dry_run,
                Some(&guard),
            )?;
            if !*dry_run {
                crate::refresh_after_write(paths, std::slice::from_ref(&report.path))?;
                auto_commit
                    .commit(
                        paths,
                        "bases-create",
                        std::slice::from_ref(&report.path),
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
            }
            print_bases_create_report(cli.output, &report)
        }
        BasesCommand::Tui { file } => {
            let file = &vault_base_path(paths, file);
            let guard = crate::selected_permission_guard(cli, paths)?;
            let report =
                evaluate_base_file_with_guard(paths, file, &guard).map_err(CliError::operation)?;
            if cli.output == OutputFormat::Human && stdout_is_tty && io::stdin().is_terminal() {
                bases_tui::run_bases_tui(paths, file, &report, Some(guard))
                    .map_err(CliError::operation)
            } else {
                print_bases_report(
                    cli.output,
                    &report,
                    list_controls,
                    stdout_is_tty,
                    use_stdout_color,
                    None,
                )
            }
        }
        BasesCommand::ViewAdd {
            file,
            name,
            filters,
            column,
            sort,
            sort_desc,
            group_by,
            group_desc,
            view_type,
            options,
            dry_run,
            no_commit,
        } => {
            let file = &vault_base_path(paths, file);
            let options = parse_view_options(options)?;
            crate::selected_permission_guard(cli, paths)?
                .check_write_path(file)
                .map_err(CliError::operation)?;
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let spec = BaseViewSpec {
                name: Some(name.clone()),
                view_type: view_type.clone(),
                options,
                filters: filters.clone(),
                sort_by: sort.clone(),
                sort_descending: *sort_desc,
                columns: column.clone(),
                group_by: group_by.as_deref().map(|property| BaseViewGroupBy {
                    property: property.to_string(),
                    descending: *group_desc,
                }),
            };
            let report =
                bases_view_add(paths, file, spec, *dry_run).map_err(CliError::operation)?;
            if !*dry_run {
                auto_commit
                    .commit(
                        paths,
                        "bases-view-add",
                        std::slice::from_ref(file),
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
            }
            print_bases_view_edit_report(cli.output, &report)
        }
        BasesCommand::ViewDelete {
            file,
            name,
            dry_run,
            no_commit,
        } => {
            let file = &vault_base_path(paths, file);
            crate::selected_permission_guard(cli, paths)?
                .check_write_path(file)
                .map_err(CliError::operation)?;
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let report =
                bases_view_delete(paths, file, name, *dry_run).map_err(CliError::operation)?;
            if !*dry_run {
                auto_commit
                    .commit(
                        paths,
                        "bases-view-delete",
                        std::slice::from_ref(file),
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
            }
            print_bases_view_edit_report(cli.output, &report)
        }
        BasesCommand::ViewRename {
            file,
            old_name,
            new_name,
            dry_run,
            no_commit,
        } => {
            let file = &vault_base_path(paths, file);
            crate::selected_permission_guard(cli, paths)?
                .check_write_path(file)
                .map_err(CliError::operation)?;
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let report = bases_view_rename(paths, file, old_name, new_name, *dry_run)
                .map_err(CliError::operation)?;
            if !*dry_run {
                auto_commit
                    .commit(
                        paths,
                        "bases-view-rename",
                        std::slice::from_ref(file),
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
            }
            print_bases_view_edit_report(cli.output, &report)
        }
        BasesCommand::ViewEdit {
            file,
            name,
            add_filters,
            remove_filters,
            column,
            sort,
            sort_desc,
            group_by,
            group_desc,
            view_type,
            options,
            unset,
            dry_run,
            no_commit,
        } => {
            let file = &vault_base_path(paths, file);
            let set_options = parse_view_options(options)?;
            let unset_options = unset
                .iter()
                .map(|key| vulcan_core::check_view_option_key(key))
                .collect::<Result<Vec<_>, _>>()
                .map_err(CliError::operation)?;
            crate::selected_permission_guard(cli, paths)?
                .check_write_path(file)
                .map_err(CliError::operation)?;
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let patch = BaseViewPatch {
                set_type: view_type.clone(),
                set_options,
                unset_options,
                add_filters: add_filters.clone(),
                remove_filters: remove_filters.clone(),
                set_columns: if column.is_empty() {
                    None
                } else {
                    Some(column.clone())
                },
                set_sort: sort.as_deref().map(|value| {
                    if value.is_empty() {
                        None
                    } else {
                        Some(value.to_string())
                    }
                }),
                set_sort_descending: if sort.is_some() {
                    Some(*sort_desc)
                } else {
                    None
                },
                set_group_by: group_by.as_deref().map(|property| {
                    if property.is_empty() {
                        None
                    } else {
                        Some(BaseViewGroupBy {
                            property: property.to_string(),
                            descending: *group_desc,
                        })
                    }
                }),
                ..Default::default()
            };
            let report =
                bases_view_edit(paths, file, name, patch, *dry_run).map_err(CliError::operation)?;
            if !*dry_run {
                auto_commit
                    .commit(
                        paths,
                        "bases-view-edit",
                        std::slice::from_ref(file),
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
            }
            print_bases_view_edit_report(cli.output, &report)
        }
    }
}
