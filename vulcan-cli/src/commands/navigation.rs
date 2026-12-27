use crate::commit::AutoCommitPolicy;
use crate::output::print_json;
use crate::{
    selected_read_permission_filter, warn_auto_commit_if_needed, Cli, CliError, NavigationCommand,
    NavigationFormatArg, OutputFormat,
};
use std::collections::BTreeSet;
use vulcan_app::navigation::{
    follow_up_navigation_moves, navigation_change_impact, navigation_move_impact,
    navigation_not_current, plan_navigation, reconcile_navigation, NavigationFormat,
    NavigationMoveImpact, NavigationReport, NavigationRequest,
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
            if !dry_run {
                crate::commands::refactor::finish_mutation(
                    cli,
                    paths,
                    &auto_commit,
                    "navigation-reconcile",
                    &report.updated,
                    None,
                )?;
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

/// After moves (source, destination) ran or were previewed: find the
/// generated navigation they leave stale, reconcile it when
/// `[navigation] on_change = "reconcile"` (applied moves only), and report the
/// rest on stderr. Returns the notes reconciled, for the move's commit.
/// Navigation problems never fail a move that already happened; they are
/// reported instead.
pub(crate) fn follow_up_moves(
    cli: &Cli,
    paths: &VaultPaths,
    moves: &[(String, String)],
    dry_run: bool,
) -> Vec<String> {
    let result = navigation_move_impact(paths, moves, !dry_run).and_then(|impact| {
        if dry_run {
            Ok(impact)
        } else {
            follow_up_navigation_moves(paths, impact, cli.permissions.as_deref())
        }
    });
    report_follow_up(result, dry_run, "the move")
}

/// Before a command that adds or removes files writes anything: the notes
/// whose generated navigation is already not current, for
/// [`follow_up_changes`]. `None` on dry runs, which do not follow up, and
/// when navigation cannot be read (reported as a warning).
pub(crate) fn navigation_before_changes(
    paths: &VaultPaths,
    dry_run: bool,
) -> Option<BTreeSet<String>> {
    if dry_run {
        return None;
    }
    match navigation_not_current(paths) {
        Ok(before) => Some(before),
        Err(error) => {
            eprintln!("warning: could not read generated navigation: {error}");
            None
        }
    }
}

/// After a command added or removed files and refreshed the cache: reconcile
/// the generated navigation it left stale when
/// `[navigation] on_change = "reconcile"`, and report the rest on stderr.
/// Returns the notes reconciled, for the command's commit.
pub(crate) fn follow_up_changes(
    cli: &Cli,
    paths: &VaultPaths,
    before: &BTreeSet<String>,
) -> Vec<String> {
    let result = navigation_change_impact(paths, before)
        .and_then(|impact| follow_up_navigation_moves(paths, impact, cli.permissions.as_deref()));
    report_follow_up(result, false, "the change")
}

fn report_follow_up(
    result: Result<NavigationMoveImpact, vulcan_app::AppError>,
    dry_run: bool,
    what: &str,
) -> Vec<String> {
    match result {
        Ok(impact) => {
            let pending = impact
                .affected
                .iter()
                .filter(|path| !impact.reconciled.contains(path))
                .cloned()
                .collect::<Vec<_>>();
            if !impact.reconciled.is_empty() {
                eprintln!(
                    "Reconciled generated navigation: {}",
                    impact.reconciled.join(", ")
                );
            }
            if !pending.is_empty() {
                eprintln!(
                    "Generated navigation {} stale: {}; run `vulcan navigation reconcile`",
                    if dry_run { "would become" } else { "is now" },
                    pending.join(", ")
                );
            }
            impact.reconciled
        }
        Err(error) => {
            eprintln!("warning: could not check generated navigation after {what}: {error}");
            Vec::new()
        }
    }
}
