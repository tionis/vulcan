use crate::commit::AutoCommitPolicy;
use crate::output::print_json;
use crate::{
    selected_read_permission_filter, warn_auto_commit_if_needed, Cli, CliError, NavigationCommand,
    NavigationFormatArg, OutputFormat,
};
use vulcan_app::navigation::{
    plan_navigation, reconcile_navigation, NavigationFormat, NavigationReport, NavigationRequest,
};
use vulcan_core::navigation::NavigationStatus;
use vulcan_core::VaultPaths;

fn request(
    cli: &Cli,
    query: Option<&String>,
    query_json: Option<&String>,
    format: NavigationFormatArg,
    dry_run: bool,
) -> NavigationRequest {
    NavigationRequest {
        query: query.cloned(),
        query_json: query_json.cloned(),
        format: match format {
            NavigationFormatArg::Waypoint => NavigationFormat::Waypoint,
        },
        dry_run,
        permission_profile: cli.permissions.clone(),
    }
}

pub(crate) fn handle_navigation_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &NavigationCommand,
) -> Result<(), CliError> {
    let filter = selected_read_permission_filter(cli, paths)?;
    match command {
        NavigationCommand::Plan {
            query,
            query_json,
            format,
        } => {
            let report = plan_navigation(
                paths,
                &request(cli, query.as_ref(), query_json.as_ref(), *format, true),
                filter.as_ref(),
            )
            .map_err(CliError::operation)?;
            print_navigation_report(cli.output, &report, false)
        }
        NavigationCommand::Reconcile {
            query,
            query_json,
            format,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let report = reconcile_navigation(
                paths,
                &request(cli, query.as_ref(), query_json.as_ref(), *format, *dry_run),
                filter.as_ref(),
            )
            .map_err(CliError::operation)?;
            if !dry_run && !report.updated.is_empty() {
                auto_commit
                    .commit(
                        paths,
                        "navigation-reconcile",
                        &report.updated,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
            }
            print_navigation_report(cli.output, &report, true)
        }
    }
}

fn status_label(status: &NavigationStatus) -> &'static str {
    match status {
        NavigationStatus::Current => "current",
        NavigationStatus::Stale => "stale",
        NavigationStatus::Pending => "pending",
        NavigationStatus::Invalid => "invalid",
    }
}

fn print_navigation_report(
    output: OutputFormat,
    report: &NavigationReport,
    reconcile: bool,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(report),
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.notes.is_empty() {
                println!("No notes with generated navigation.");
                return Ok(());
            }
            for note in &report.notes {
                println!(
                    "{} {} ({})",
                    status_label(&note.status),
                    note.path,
                    note.kind.as_str()
                );
                for problem in &note.problems {
                    println!("  {}: {}", problem.code, problem.message);
                }
            }
            let summary = &report.summary;
            println!(
                "{} current, {} stale, {} pending, {} invalid",
                summary.current, summary.stale, summary.pending, summary.invalid
            );
            if reconcile {
                let verb = if report.dry_run {
                    "Would update"
                } else {
                    "Updated"
                };
                for path in &report.updated {
                    println!("{verb} {path}");
                }
                if report.updated.is_empty() {
                    println!("Every generated region is current.");
                }
            }
            Ok(())
        }
    }
}
