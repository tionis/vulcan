use crate::commit::AutoCommitPolicy;
use crate::output::print_json;
use crate::{warn_auto_commit_if_needed, Cli, CliError, LintCommand, OutputFormat};
use std::io::Read as _;
use vulcan_app::language_check::{
    apply_language_suggestions, AcceptedSuggestion, ApplySuggestionsReport,
    ApplySuggestionsRequest, LanguageLintReport, LanguageLintRequest,
};
use vulcan_core::VaultPaths;

pub(crate) fn handle_lint_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &LintCommand,
) -> Result<(), CliError> {
    match command {
        LintCommand::Language {
            query,
            query_json,
            profile,
            language,
            picky,
            no_picky,
            disable_rules,
            disable_categories,
            exit_code,
        } => {
            let request = LanguageLintRequest {
                query: query.clone(),
                query_json: query_json.clone(),
                profile: profile.clone(),
                language: language.clone(),
                picky: if *picky {
                    Some(true)
                } else {
                    no_picky.then_some(false)
                },
                disabled_rules: disable_rules.clone(),
                disabled_categories: disable_categories.clone(),
                permission_profile: cli.permissions.clone(),
            };
            let report = lint_language(paths, &request)?;
            print_language_report(cli.output, &report)?;
            if !report.failures.is_empty() {
                return Err(CliError::reported_failure());
            }
            if *exit_code && report.summary.diagnostics > 0 {
                return Err(CliError::issues_reported());
            }
            Ok(())
        }
        LintCommand::Apply {
            report,
            accept,
            all,
            dry_run,
            no_commit,
        } => {
            let text = if report.as_os_str() == "-" {
                let mut text = String::new();
                std::io::stdin()
                    .read_to_string(&mut text)
                    .map_err(|error| {
                        CliError::operation(format!("failed to read stdin: {error}"))
                    })?;
                text
            } else {
                std::fs::read_to_string(report).map_err(|error| {
                    CliError::operation(format!("failed to read {}: {error}", report.display()))
                })?
            };
            let report: LanguageLintReport = serde_json::from_str(&text).map_err(|error| {
                CliError::operation(format!(
                    "the report is not `vulcan --output json lint language` output: {error}"
                ))
            })?;
            let accept = accept
                .iter()
                .map(|entry| parse_accept(entry))
                .collect::<Result<Vec<_>, _>>()?;
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let result = apply_language_suggestions(
                paths,
                &ApplySuggestionsRequest {
                    report,
                    accept,
                    all: *all,
                    dry_run: *dry_run,
                    permission_profile: cli.permissions.clone(),
                },
            )
            .map_err(CliError::from)?;
            if !dry_run && !result.changed_paths.is_empty() {
                auto_commit
                    .commit(
                        paths,
                        "lint-apply",
                        &result.changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
            }
            print_apply_report(cli.output, &result)
        }
    }
}

#[cfg(feature = "web")]
fn lint_language(
    paths: &VaultPaths,
    request: &LanguageLintRequest,
) -> Result<LanguageLintReport, CliError> {
    vulcan_app::language_check::lint_language(paths, request).map_err(CliError::from)
}

#[cfg(not(feature = "web"))]
fn lint_language(
    _paths: &VaultPaths,
    _request: &LanguageLintRequest,
) -> Result<LanguageLintReport, CliError> {
    Err(CliError::operation(
        "`lint language` requires a build with the `web` feature enabled",
    ))
}

fn parse_accept(entry: &str) -> Result<AcceptedSuggestion, CliError> {
    match entry.split_once('=') {
        None => Ok(AcceptedSuggestion {
            id: entry.trim().to_string(),
            replacement: None,
        }),
        Some((id, number)) => {
            let replacement = number.trim().parse::<usize>().map_err(|_| {
                CliError::operation(format!(
                    "`--accept {entry}`: the replacement must be a number, as in ID=2"
                ))
            })?;
            Ok(AcceptedSuggestion {
                id: id.trim().to_string(),
                replacement: Some(replacement),
            })
        }
    }
}

fn print_language_report(
    output: OutputFormat,
    report: &LanguageLintReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(report),
        OutputFormat::Human | OutputFormat::Markdown => {
            for file in &report.files {
                for diagnostic in &file.diagnostics {
                    let replacements = if diagnostic.replacements.is_empty() {
                        String::new()
                    } else {
                        format!(
                            " -> {}",
                            diagnostic
                                .replacements
                                .iter()
                                .enumerate()
                                .map(|(index, text)| format!("{}. {text}", index + 1))
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    };
                    println!(
                        "{}:{}:{}: {} [{}] \"{}\"{}{} ({})",
                        file.path,
                        diagnostic.line,
                        diagnostic.column,
                        diagnostic.message,
                        diagnostic.rule_id,
                        diagnostic.text,
                        replacements,
                        if diagnostic.fixable {
                            ""
                        } else {
                            " (not fixable)"
                        },
                        diagnostic.id
                    );
                }
            }
            for failure in &report.failures {
                println!(
                    "Failed {}:{}-{} after {} attempt{}: {}",
                    failure.path,
                    failure.start_line,
                    failure.end_line,
                    failure.attempts,
                    if failure.attempts == 1 { "" } else { "s" },
                    failure.message
                );
            }
            for skipped in &report.skipped {
                let reason = serde_json::to_value(skipped.reason)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_string))
                    .unwrap_or_default();
                println!("Skipped {} ({reason})", skipped.path);
            }
            for warning in &report.warnings {
                println!("Warning: {warning}");
            }
            let summary = &report.summary;
            println!(
                "{} issues ({} fixable) in {} of {} notes checked with {} in {} requests; {} failed, {} skipped",
                summary.diagnostics,
                summary.fixable,
                report.files.len(),
                summary.checked,
                report.endpoint,
                summary.requests,
                summary.failed,
                summary.skipped
            );
            Ok(())
        }
    }
}

fn print_apply_report(
    output: OutputFormat,
    report: &ApplySuggestionsReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(report),
        OutputFormat::Human | OutputFormat::Markdown => {
            let action = if report.dry_run {
                "Would apply"
            } else {
                "Applied"
            };
            for file in &report.files {
                for patch in &file.patches {
                    println!(
                        "{action} {}:{} {} -> {} ({})\n- {}\n+ {}",
                        file.path,
                        patch.line,
                        patch.before,
                        patch.after,
                        patch.id,
                        patch.line_before,
                        patch.line_after
                    );
                }
            }
            for rejected in &report.rejected {
                let reason = serde_json::to_value(rejected.reason)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_string))
                    .unwrap_or_default();
                println!(
                    "Refused {}:{} ({}): {reason}",
                    rejected.path, rejected.line, rejected.id
                );
            }
            println!(
                "{} suggestion{} {} in {} note{}, {} refused",
                report.applied,
                if report.applied == 1 { "" } else { "s" },
                if report.dry_run {
                    "would apply"
                } else {
                    "applied"
                },
                report.changed_paths.len(),
                if report.changed_paths.len() == 1 {
                    ""
                } else {
                    "s"
                },
                report.rejected.len()
            );
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_entries_take_an_optional_replacement_number() {
        assert_eq!(
            parse_accept("abc").unwrap(),
            AcceptedSuggestion {
                id: "abc".into(),
                replacement: None
            }
        );
        assert_eq!(parse_accept("abc=2").unwrap().replacement, Some(2));
        assert!(parse_accept("abc=two").is_err());
    }
}
