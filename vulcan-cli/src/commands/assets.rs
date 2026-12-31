use crate::commands::navigation::navigation_before_changes;
use crate::commands::refactor::finish_mutation;
use crate::commit::AutoCommitPolicy;
use crate::output::print_json;
use crate::{
    selected_read_permission_filter, warn_auto_commit_if_needed, AssetsCommand, Cli, CliError,
    OutputFormat,
};
use std::collections::BTreeSet;
use vulcan_app::assets::convert::{
    convert_assets, AssetConvertReport, AssetConvertRequest, ConvertFormat, ConvertStatus,
};
use vulcan_app::assets::maintenance::{
    dedupe_assets, find_duplicate_assets, orphan_assets, AssetMaintenanceRequest,
    DuplicateAssetGroup, TrashedAsset,
};
use vulcan_app::assets::{localize_assets, AssetLocalizeReport, AssetLocalizeRequest, AssetStatus};
use vulcan_core::VaultPaths;

#[allow(clippy::too_many_lines)]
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
            let navigation_before = navigation_before_changes(paths, *dry_run);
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
            if !dry_run {
                let mut changed = report.written.clone();
                changed.extend(report.updated.iter().cloned());
                finish_mutation(
                    cli,
                    paths,
                    &auto_commit,
                    "assets-localize",
                    &changed,
                    navigation_before,
                )?;
            }
            print_localize_report(cli.output, &report)
        }
        AssetsCommand::Duplicates => {
            let report =
                find_duplicate_assets(paths, filter.as_ref()).map_err(CliError::operation)?;
            match cli.output {
                OutputFormat::Json => print_json(&report),
                OutputFormat::Human | OutputFormat::Markdown => {
                    if report.groups.is_empty() {
                        println!("No duplicate attachments.");
                    }
                    print_groups(&report.groups);
                    if !report.groups.is_empty() {
                        println!(
                            "{} groups; {} bytes in duplicates",
                            report.groups.len(),
                            report.reclaimable_bytes
                        );
                    }
                    Ok(())
                }
            }
        }
        AssetsCommand::Dedupe { dry_run, no_commit } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let navigation_before = navigation_before_changes(paths, *dry_run);
            let report = dedupe_assets(
                paths,
                &AssetMaintenanceRequest {
                    dry_run: *dry_run,
                    permission_profile: cli.permissions.clone(),
                },
                filter.as_ref(),
            )
            .map_err(CliError::operation)?;
            if !dry_run {
                commit_changes(
                    cli,
                    paths,
                    &auto_commit,
                    "assets-dedupe",
                    &report.updated,
                    &report.trashed,
                    navigation_before,
                )?;
            }
            match cli.output {
                OutputFormat::Json => print_json(&report),
                OutputFormat::Human | OutputFormat::Markdown => {
                    if report.groups.is_empty() {
                        println!("No duplicate attachments.");
                        return Ok(());
                    }
                    print_groups(&report.groups);
                    let (update, trash) = if report.dry_run {
                        ("Would update", "Would move")
                    } else {
                        ("Updated", "Moved")
                    };
                    for path in &report.updated {
                        println!("{update} {path}");
                    }
                    for trashed in &report.trashed {
                        println!("{trash} {} -> {}", trashed.path, trashed.trash_path);
                    }
                    for skipped in &report.skipped {
                        println!("Kept {}: {}", skipped.path, skipped.reason);
                    }
                    Ok(())
                }
            }
        }
        AssetsCommand::Convert {
            paths: selected,
            to,
            from,
            quality,
            trash_originals,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let navigation_before = navigation_before_changes(paths, *dry_run);
            let to = ConvertFormat::parse(to)
                .ok_or_else(|| CliError::operation(format!("unknown format `{to}`")))?;
            let report = convert_assets(
                paths,
                &AssetConvertRequest {
                    paths: selected.clone(),
                    to,
                    from: from.clone(),
                    quality: *quality,
                    trash_originals: *trash_originals,
                    dry_run: *dry_run,
                    permission_profile: cli.permissions.clone(),
                },
                filter.as_ref(),
            )
            .map_err(CliError::operation)?;
            if !dry_run {
                let mut changed = report.written.clone();
                changed.extend(report.updated.iter().cloned());
                commit_changes(
                    cli,
                    paths,
                    &auto_commit,
                    "assets-convert",
                    &changed,
                    &report.trashed,
                    navigation_before,
                )?;
            }
            print_convert_report(cli.output, &report)
        }
        AssetsCommand::Orphans {
            trash,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            if *trash {
                warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            }
            let navigation_before = navigation_before_changes(paths, *dry_run || !*trash);
            let report = orphan_assets(
                paths,
                &AssetMaintenanceRequest {
                    dry_run: *dry_run,
                    permission_profile: cli.permissions.clone(),
                },
                *trash,
                filter.as_ref(),
            )
            .map_err(CliError::operation)?;
            if *trash && !dry_run {
                commit_changes(
                    cli,
                    paths,
                    &auto_commit,
                    "assets-orphans",
                    &[],
                    &report.trashed,
                    navigation_before,
                )?;
            }
            match cli.output {
                OutputFormat::Json => print_json(&report),
                OutputFormat::Human | OutputFormat::Markdown => {
                    if report.orphans.is_empty() {
                        println!("No orphaned attachments.");
                        return Ok(());
                    }
                    if report.trashed.is_empty() {
                        for path in &report.orphans {
                            println!("{path}");
                        }
                    }
                    let verb = if report.dry_run {
                        "Would move"
                    } else {
                        "Moved"
                    };
                    for trashed in &report.trashed {
                        println!("{verb} {} -> {}", trashed.path, trashed.trash_path);
                    }
                    Ok(())
                }
            }
        }
    }
}

fn commit_changes(
    cli: &Cli,
    paths: &VaultPaths,
    auto_commit: &AutoCommitPolicy,
    action: &str,
    updated: &[String],
    trashed: &[TrashedAsset],
    navigation_before: Option<BTreeSet<String>>,
) -> Result<(), CliError> {
    // The removals are committed; the copies in `.trash/` are not.
    let mut changed = updated.to_vec();
    changed.extend(trashed.iter().map(|asset| asset.path.clone()));
    finish_mutation(cli, paths, auto_commit, action, &changed, navigation_before)
}

fn print_convert_report(output: OutputFormat, report: &AssetConvertReport) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(report),
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.assets.is_empty() {
                println!("No image attachments to convert.");
                return Ok(());
            }
            for asset in &report.assets {
                let label = match (asset.status, report.dry_run) {
                    (ConvertStatus::Planned, _) => "would convert",
                    (ConvertStatus::Converted, _) => "converted",
                    (ConvertStatus::Reused, _) => "reused",
                    (ConvertStatus::Failed, _) => "failed",
                };
                match (&asset.target, asset.target_bytes) {
                    (Some(target), Some(bytes)) => println!(
                        "{label} {} ({} bytes) -> {target} ({bytes} bytes)",
                        asset.source, asset.source_bytes
                    ),
                    _ => println!("{label} {}", asset.source),
                }
                for diagnostic in &asset.diagnostics {
                    println!("  warning: {}: {}", diagnostic.code, diagnostic.message);
                }
                if let Some(error) = &asset.error {
                    println!("  {}: {}", error.code, error.message);
                }
                if let Some(reason) = &asset.kept {
                    println!("  kept the original: {reason}");
                }
            }
            let (update, trash) = if report.dry_run {
                ("Would update", "Would move")
            } else {
                ("Updated", "Moved")
            };
            for path in &report.updated {
                println!("{update} {path}");
            }
            for trashed in &report.trashed {
                println!("{trash} {} -> {}", trashed.path, trashed.trash_path);
            }
            Ok(())
        }
    }
}

fn print_groups(groups: &[DuplicateAssetGroup]) {
    for group in groups {
        println!("keep {} ({} bytes)", group.keep, group.bytes);
        for duplicate in &group.duplicates {
            println!(
                "  duplicate {} ({} references)",
                duplicate,
                group.references.get(duplicate).copied().unwrap_or_default()
            );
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
