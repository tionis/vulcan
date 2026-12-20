//! `vulcan wb`: the worldbuilding model over an mdbase collection.

use crate::output::print_json;
use crate::{selected_read_permission_filter, Cli, CliError, OutputFormat, WbCommand};
use vulcan_app::worldbuilding::{build_wb_check_report, WbCheckReport};
use vulcan_core::worldbuilding::check::WbSeverity;
use vulcan_core::VaultPaths;

pub(crate) fn handle_wb_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &WbCommand,
) -> Result<(), CliError> {
    let filter = selected_read_permission_filter(cli, paths)?;
    match command {
        WbCommand::Check { path } => {
            let report = build_wb_check_report(paths, path.as_deref(), filter.as_ref())?;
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
