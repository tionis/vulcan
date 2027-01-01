//! `vulcan data-template`: render and check data templates, and the data
//! they read (`docs/design/knap.md` §6).

use std::fs;
use std::io::{self, IsTerminal, Read};
use std::path::Path;

use crate::output::print_json;
use crate::{CliError, DataTemplateCommand, OutputFormat};
use vulcan_app::data_templates::{
    check_data_template_command, render_data_template_command, DataTemplateCommandReport,
};
use vulcan_core::VaultPaths;

pub(crate) fn handle_data_template_command(
    output: OutputFormat,
    paths: &VaultPaths,
    command: &DataTemplateCommand,
    permission_profile: Option<&str>,
) -> Result<(), CliError> {
    match command {
        DataTemplateCommand::Render { template, data } => {
            let data = read_data_argument(data.as_deref())?;
            let report = render_data_template_command(
                paths,
                &template_reference(template),
                &data,
                permission_profile,
            )?;
            print_render_report(output, &report)?;
            finish(&report)
        }
        DataTemplateCommand::Check { template } => {
            let report = check_data_template_command(
                paths,
                &template_reference(template),
                permission_profile,
            )?;
            print_check_report(output, &report)?;
            finish(&report)
        }
    }
}

/// A template named by a path that exists from the current directory is
/// passed on as an absolute path; anything else is a vault path or a name in
/// the `[data_templates]` folder.
pub(crate) fn template_reference(template: &str) -> String {
    let path = Path::new(template);
    if !path.is_absolute() && path.is_file() {
        if let Ok(absolute) = fs::canonicalize(path) {
            return absolute.to_string_lossy().into_owned();
        }
    }
    template.to_owned()
}

/// Reads `--data FILE|-`: the file, stdin for `-`, or no data.
pub(crate) fn read_data_argument(data: Option<&str>) -> Result<String, CliError> {
    match data {
        None => Ok(String::new()),
        Some("-") => {
            if io::stdin().is_terminal() {
                return Err(CliError::operation(
                    "`--data -` reads JSON data from stdin, but stdin is a terminal",
                ));
            }
            let mut buffer = String::new();
            io::stdin()
                .read_to_string(&mut buffer)
                .map_err(CliError::operation)?;
            Ok(buffer)
        }
        Some(path) => fs::read_to_string(path)
            .map_err(|error| CliError::operation(format!("cannot read data file {path}: {error}"))),
    }
}

fn finish(report: &DataTemplateCommandReport) -> Result<(), CliError> {
    if report.report.is_ok() {
        Ok(())
    } else {
        Err(CliError::issues_reported())
    }
}

fn print_render_report(
    output: OutputFormat,
    report: &DataTemplateCommandReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(report),
        OutputFormat::Human | OutputFormat::Markdown => {
            print!("{}", report.report.output);
            if !report.report.output.is_empty() && !report.report.output.ends_with('\n') {
                println!();
            }
            print_diagnostics(report);
            Ok(())
        }
    }
}

fn print_check_report(
    output: OutputFormat,
    report: &DataTemplateCommandReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(report),
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.report.is_ok() {
                println!("{}: no errors", report.template);
            }
            print_diagnostics(report);
            Ok(())
        }
    }
}

fn print_diagnostics(report: &DataTemplateCommandReport) {
    for error in &report.report.errors {
        eprintln!(
            "error: {}:{}:{}: {} {}",
            report.template,
            error.line,
            error.column,
            error.code.as_str(),
            error.message
        );
    }
    for warning in &report.report.warnings {
        eprintln!(
            "warning: {}:{}:{}: {} ({}) {}",
            report.template,
            warning.line,
            warning.column,
            warning.code.as_str(),
            warning.filter,
            warning.message
        );
    }
}
