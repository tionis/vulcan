use crate::commit::AutoCommitPolicy;
use crate::output::print_json;
use crate::{
    selected_read_permission_filter, warn_auto_commit_if_needed, AssetsCommand, Cli, CliError,
    OutputFormat,
};
use vulcan_app::assets::{localize_assets, AssetLocalizeReport, AssetLocalizeRequest, AssetStatus};
use vulcan_core::VaultPaths;

pub(crate) fn handle_assets_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &AssetsCommand,
) -> Result<(), CliError> {
    let filter = selected_read_permission_filter(cli, paths)?;
    match command {
        AssetsCommand::Localize {
            query,
            query_json,
            credentials,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let report = localize_assets(
                paths,
                &AssetLocalizeRequest {
                    query: query.clone(),
                    query_json: query_json.clone(),
                    dry_run: *dry_run,
                    credentials: credentials.clone(),
                    permission_profile: cli.permissions.clone(),
                },
                filter.as_ref(),
            )
            .map_err(CliError::operation)?;
            if !dry_run && (!report.updated.is_empty() || !report.written.is_empty()) {
                let mut changed = report.written.clone();
                changed.extend(report.updated.iter().cloned());
                auto_commit
                    .commit(
                        paths,
                        "assets-localize",
                        &changed,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
            }
            print_localize_report(cli.output, &report)
        }
    }
}

fn status_label(status: AssetStatus, dry_run: bool) -> &'static str {
    match (status, dry_run) {
        (AssetStatus::WouldDownload, _) => "would download",
        (AssetStatus::Planned, true) => "would write",
        (AssetStatus::Planned | AssetStatus::Written, _) => "wrote",
        (AssetStatus::Reused, _) => "reused",
        (AssetStatus::Failed, _) => "failed",
    }
}

fn print_localize_report(
    output: OutputFormat,
    report: &AssetLocalizeReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(report),
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.assets.is_empty() {
                println!("No remote or data images to localize.");
                return Ok(());
            }
            for asset in &report.assets {
                let target = asset
                    .path
                    .clone()
                    .unwrap_or_else(|| format!("{}/", asset.folder));
                println!(
                    "{} {} -> {}",
                    status_label(asset.status, report.dry_run),
                    asset.source,
                    target
                );
                if let Some(error) = &asset.error {
                    println!("  {}: {}", error.code, error.message);
                }
            }
            for diagnostic in &report.diagnostics {
                println!("warning: {}: {}", diagnostic.code, diagnostic.message);
            }
            let verb = if report.dry_run {
                "Would update"
            } else {
                "Updated"
            };
            for path in &report.updated {
                println!("{verb} {path}");
            }
            let summary = &report.summary;
            println!(
                "{} assets in {} notes: {} written, {} reused, {} failed",
                summary.assets, summary.notes, summary.written, summary.reused, summary.failed
            );
            Ok(())
        }
    }
}
