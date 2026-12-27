#![allow(clippy::too_many_lines)]

use crate::commit::AutoCommitPolicy;
use crate::output::print_json;
use crate::output::ListOutputControls;
use crate::resolve::resolve_note_argument;
use crate::{
    resolve_bulk_note_selection, selected_permission_guard, warn_auto_commit_if_needed,
    BulkNoteSelection, Cli, CliError, FolderNotePlacementArg, OutputFormat, RefactorCommand,
    SuggestCommand, SuggestLinkStatusArg,
};
use std::collections::HashSet;
use vulcan_app::browse::{move_note_with_profile, move_notes_journaled};
use vulcan_app::decomposition::{
    split_note, MissingFragmentPolicy, SplitNoteReport, SplitNoteRequest,
};
use vulcan_app::folder_notes::{
    convert_folder_notes, FolderNoteConversionReport, FolderNoteConversionRequest,
};
use vulcan_app::refactor::{
    bulk_replace_on_paths, link_mentions, merge_tags, rename_alias, rename_block_ref,
    rename_heading, rename_property,
};
use vulcan_core::{
    accept_link_suggestion, query_notes_with_filter, reject_link_suggestion, suggest_duplicates,
    suggest_links, suggest_mentions, FolderNotePlacement, FolderNotesConfig, LinkSuggestionStatus,
    NoteQuery, PermissionGuard, PluginEvent, VaultPaths,
};

pub(crate) fn dispatch_refactor_plugin_hooks(
    cli: &Cli,
    paths: &VaultPaths,
    action: &str,
    changed_paths: &[String],
) {
    let _ = crate::plugins::dispatch_plugin_event(
        paths,
        cli.permissions.as_deref(),
        PluginEvent::OnRefactor,
        &serde_json::json!({
            "kind": PluginEvent::OnRefactor,
            "action": action,
            "paths": changed_paths,
        }),
        cli.verbosity(),
    );
}

/// The tail every vault-mutating command shares, in the order
/// `docs/specs/mutation-coordination.md` ("Operations spanning several
/// capabilities") fixes: once the writes and their scan are done, reconcile
/// or report the generated navigation they changed (`navigation_before`, from
/// [`crate::commands::navigation::navigation_before_changes`], for commands
/// that add or remove files), then the optional auto-commit, which runs the
/// blocking `on_pre_commit` hook, then the post hook `on_refactor` with
/// `action`. Navigation problems never fail a write that already happened;
/// they are reported.
pub(crate) fn finish_mutation(
    cli: &Cli,
    paths: &VaultPaths,
    auto_commit: &AutoCommitPolicy,
    action: &str,
    changed_paths: &[String],
    navigation_before: Option<std::collections::BTreeSet<String>>,
) -> Result<(), CliError> {
    let mut changed = changed_paths.to_vec();
    if let Some(before) = navigation_before {
        if !changed.is_empty() {
            changed.extend(crate::commands::navigation::follow_up_changes(
                cli, paths, &before,
            ));
        }
    }
    if changed.is_empty() {
        return Ok(());
    }
    auto_commit
        .commit(
            paths,
            action,
            &changed,
            cli.permissions.as_deref(),
            cli.verbosity(),
        )
        .map_err(CliError::operation)?;
    dispatch_refactor_plugin_hooks(cli, paths, action, &changed);
    Ok(())
}

/// Runs `move` / `refactor move`: one pair from arguments, or a batch of
/// `source<TAB>destination` pairs from stdin. A batch checks every pair
/// before moving anything and applies them in order as one journaled
/// change: all land or none do, and the result is one auto-commit. A batch
/// that moves or rewrites an mdbase record goes one validated move at a
/// time instead, stopping at the first failure.
pub(crate) fn run_move_command(
    cli: &Cli,
    paths: &VaultPaths,
    source: Option<&str>,
    dest: Option<&str>,
    stdin: bool,
    dry_run: bool,
    no_commit: bool,
) -> Result<(), CliError> {
    let pairs = if stdin {
        if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
            return Err(CliError::operation(
                "`--stdin` requires tab-separated `source<TAB>destination` lines on stdin",
            ));
        }
        let mut buffer = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut buffer)
            .map_err(CliError::operation)?;
        parse_move_pairs(&buffer)?
    } else {
        match (source, dest) {
            (Some(source), Some(dest)) => vec![(source.to_string(), dest.to_string())],
            _ => {
                return Err(CliError::operation(
                    "move needs a source and a destination, or --stdin",
                ))
            }
        }
    };
    let guard = selected_permission_guard(cli, paths)?;
    for (source, dest) in &pairs {
        guard
            .check_refactor_path(source)
            .map_err(CliError::operation)?;
        guard
            .check_refactor_path(dest)
            .map_err(CliError::operation)?;
    }
    let auto_commit = AutoCommitPolicy::for_mutation(paths, no_commit);
    warn_auto_commit_if_needed(&auto_commit, cli.verbosity());

    let mut changed_paths = std::collections::BTreeSet::new();
    let mut moved = Vec::new();
    let mut failure = None;
    // A batch moves as one journaled change; `None` means it touches an
    // mdbase record and moves one validated pair at a time below.
    let journaled = if pairs.len() > 1 && !dry_run {
        move_notes_journaled(paths, &pairs, cli.permissions.as_deref()).map_err(|error| {
            let mut failure = CliError::from(error);
            failure.message = format!(
                "the batch of {} moves failed and nothing was moved: {}",
                pairs.len(),
                failure.message
            );
            failure
        })?
    } else {
        None
    };
    let one_at_a_time = if let Some(summaries) = journaled {
        for summary in &summaries {
            changed_paths.extend(crate::move_changed_files(summary));
            moved.push((
                summary.source_path.clone(),
                summary.destination_path.clone(),
            ));
            crate::print_move_summary(cli.output, summary)?;
        }
        &[][..]
    } else {
        pairs.as_slice()
    };
    for (index, (source, dest)) in one_at_a_time.iter().enumerate() {
        match move_note_with_profile(paths, source, dest, dry_run, cli.permissions.as_deref()) {
            Ok(summary) => {
                changed_paths.extend(crate::move_changed_files(&summary));
                moved.push((
                    summary.source_path.clone(),
                    summary.destination_path.clone(),
                ));
                crate::print_move_summary(cli.output, &summary)?;
            }
            Err(error) => {
                failure = Some(if pairs.len() == 1 {
                    CliError::from(error)
                } else {
                    CliError::operation(format!(
                        "move {} of {} ({source} -> {dest}) failed: {error}; \
                         {index} earlier move(s) {}",
                        index + 1,
                        pairs.len(),
                        if dry_run { "previewed" } else { "were applied" },
                    ))
                });
                break;
            }
        }
    }
    changed_paths.extend(crate::commands::navigation::follow_up_moves(
        cli, paths, &moved, dry_run,
    ));
    if !dry_run && !changed_paths.is_empty() {
        let changed_paths = changed_paths.into_iter().collect::<Vec<_>>();
        auto_commit
            .commit(
                paths,
                "move",
                &changed_paths,
                cli.permissions.as_deref(),
                cli.verbosity(),
            )
            .map_err(CliError::operation)?;
        dispatch_refactor_plugin_hooks(cli, paths, "move", &changed_paths);
    }
    failure.map_or(Ok(()), Err)
}

/// Parses `source<TAB>destination` lines. Blank lines are skipped; a
/// missing tab, an empty side, a repeated source, or a repeated destination
/// rejects the whole batch before anything moves.
pub(crate) fn parse_move_pairs(input: &str) -> Result<Vec<(String, String)>, CliError> {
    let mut sources = HashSet::new();
    let mut destinations = HashSet::new();
    let mut pairs = Vec::new();
    for (number, line) in input.lines().enumerate() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        let Some((source, dest)) = line.split_once('\t') else {
            return Err(CliError::operation(format!(
                "stdin line {}: expected `source<TAB>destination`",
                number + 1
            )));
        };
        let (source, dest) = (normalize_move_path(source), normalize_move_path(dest));
        if source.is_empty() || dest.is_empty() || dest.contains('\t') {
            return Err(CliError::operation(format!(
                "stdin line {}: expected one non-empty source and destination",
                number + 1
            )));
        }
        if !sources.insert(source.clone()) {
            return Err(CliError::operation(format!(
                "stdin line {}: {source} is moved more than once",
                number + 1
            )));
        }
        if !destinations.insert(dest.clone()) {
            return Err(CliError::operation(format!(
                "stdin line {}: {dest} is the destination of more than one move",
                number + 1
            )));
        }
        pairs.push((source, dest));
    }
    if pairs.is_empty() {
        return Err(CliError::operation("`--stdin` found no moves to apply"));
    }
    Ok(pairs)
}

fn normalize_move_path(path: &str) -> String {
    let path = path.trim();
    path.strip_prefix("./").unwrap_or(path).to_string()
}

pub(crate) fn handle_refactor_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &RefactorCommand,
    list_controls: &ListOutputControls,
    stdout_is_tty: bool,
    use_stdout_color: bool,
) -> Result<(), CliError> {
    match command {
        RefactorCommand::RenameAlias {
            note,
            old,
            new,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            selected_permission_guard(cli, paths)?
                .check_refactor_path(note)
                .map_err(CliError::operation)?;
            let report = rename_alias(paths, note, old, new, *dry_run, cli.permissions.as_deref())
                .map_err(CliError::from)?;
            if !dry_run {
                let changed_paths = crate::refactor_changed_files(&report);
                auto_commit
                    .commit(
                        paths,
                        "rename-alias",
                        &changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
                dispatch_refactor_plugin_hooks(cli, paths, "rename-alias", &changed_paths);
            }
            crate::print_refactor_report(cli.output, &report)
        }
        RefactorCommand::RenameHeading {
            note,
            old,
            new,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            selected_permission_guard(cli, paths)?
                .check_refactor_path(note)
                .map_err(CliError::operation)?;
            let report =
                rename_heading(paths, note, old, new, *dry_run, cli.permissions.as_deref())
                    .map_err(CliError::from)?;
            if !dry_run {
                let changed_paths = crate::refactor_changed_files(&report);
                auto_commit
                    .commit(
                        paths,
                        "rename-heading",
                        &changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
                dispatch_refactor_plugin_hooks(cli, paths, "rename-heading", &changed_paths);
            }
            crate::print_refactor_report(cli.output, &report)
        }
        RefactorCommand::RenameBlockRef {
            note,
            old,
            new,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            selected_permission_guard(cli, paths)?
                .check_refactor_path(note)
                .map_err(CliError::operation)?;
            let report =
                rename_block_ref(paths, note, old, new, *dry_run, cli.permissions.as_deref())
                    .map_err(CliError::from)?;
            if !dry_run {
                let changed_paths = crate::refactor_changed_files(&report);
                auto_commit
                    .commit(
                        paths,
                        "rename-block-ref",
                        &changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
                dispatch_refactor_plugin_hooks(cli, paths, "rename-block-ref", &changed_paths);
            }
            crate::print_refactor_report(cli.output, &report)
        }
        RefactorCommand::Relationships(crate::cli::RefactorRelationshipsCommand::Reconcile {
            query,
            query_json,
            direction,
            format,
            dry_run,
            no_commit,
        }) => {
            use vulcan_app::relationships::{
                reconcile_relationships, RelationshipFormat, RelationshipReconcileDirection,
                RelationshipReconcileRequest,
            };
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            if direction.is_some() {
                warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            }
            let filter = crate::selected_read_permission_filter(cli, paths)?;
            let request = RelationshipReconcileRequest {
                query: query.clone(),
                query_json: query_json.clone(),
                direction: direction.map(|direction| match direction {
                    crate::cli::RelationshipDirectionArg::AliasToFrontmatter => {
                        RelationshipReconcileDirection::AliasToFrontmatter
                    }
                    crate::cli::RelationshipDirectionArg::FrontmatterToAlias => {
                        RelationshipReconcileDirection::FrontmatterToAlias
                    }
                }),
                format: match format {
                    crate::cli::RelationshipFormatArg::Native => RelationshipFormat::Native,
                    crate::cli::RelationshipFormatArg::WikilinkTypes => {
                        RelationshipFormat::WikilinkTypes
                    }
                },
                dry_run: *dry_run,
                permission_profile: cli.permissions.clone(),
            };
            let report = reconcile_relationships(
                paths,
                &crate::load_vault_config(paths).config,
                &request,
                filter.as_ref(),
            )
            .map_err(CliError::operation)?;
            if !report.dry_run && !report.updated.is_empty() {
                auto_commit
                    .commit(
                        paths,
                        "relationships-reconcile",
                        &report.updated,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
                dispatch_refactor_plugin_hooks(
                    cli,
                    paths,
                    "relationships-reconcile",
                    &report.updated,
                );
            }
            print_relationship_reconcile_report(cli.output, &report)
        }
        RefactorCommand::RenameProperty {
            old,
            new,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let guard = selected_permission_guard(cli, paths)?;
            if !guard.refactor_filter().path_permission().is_unrestricted() {
                return Err(CliError::operation(
                    "permission denied: rename-property requires unrestricted refactor scope under the selected profile",
                ));
            }
            let report = rename_property(paths, old, new, *dry_run, cli.permissions.as_deref())
                .map_err(CliError::from)?;
            if !dry_run {
                let changed_paths = crate::refactor_changed_files(&report);
                auto_commit
                    .commit(
                        paths,
                        "rename-property",
                        &changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
                dispatch_refactor_plugin_hooks(cli, paths, "rename-property", &changed_paths);
            }
            crate::print_refactor_report(cli.output, &report)
        }
        RefactorCommand::MergeTags {
            source,
            dest,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let guard = selected_permission_guard(cli, paths)?;
            if !guard.refactor_filter().path_permission().is_unrestricted() {
                return Err(CliError::operation(
                    "permission denied: merge-tags requires unrestricted refactor scope under the selected profile",
                ));
            }
            let report = merge_tags(paths, source, dest, *dry_run, cli.permissions.as_deref())
                .map_err(CliError::from)?;
            if !dry_run {
                let changed_paths = crate::refactor_changed_files(&report);
                auto_commit
                    .commit(
                        paths,
                        "merge-tags",
                        &changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
                dispatch_refactor_plugin_hooks(cli, paths, "merge-tags", &changed_paths);
            }
            crate::print_refactor_report(cli.output, &report)
        }
        RefactorCommand::Rewrite {
            filters,
            stdin,
            find,
            replace,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let guard = selected_permission_guard(cli, paths)?;
            let selection = resolve_bulk_note_selection(filters, *stdin)?;
            let note_paths = match &selection {
                BulkNoteSelection::Filters(filters) => query_notes_with_filter(
                    paths,
                    &NoteQuery {
                        filters: filters.clone(),
                        sort_by: None,
                        sort_descending: false,
                    },
                    Some(&guard.read_filter()),
                )
                .map_err(CliError::operation)?
                .notes
                .into_iter()
                .map(|note| note.document_path)
                .collect::<Vec<_>>(),
                BulkNoteSelection::Paths(note_paths) => note_paths.clone(),
            };
            for path in &note_paths {
                guard
                    .check_refactor_path(path)
                    .map_err(CliError::operation)?;
            }
            let report = bulk_replace_on_paths(
                paths,
                &note_paths,
                find,
                replace,
                *dry_run,
                cli.permissions.as_deref(),
            )
            .map_err(CliError::from)?;
            if !dry_run {
                let changed_paths = crate::refactor_changed_files(&report);
                auto_commit
                    .commit(
                        paths,
                        "rewrite",
                        &changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
                dispatch_refactor_plugin_hooks(cli, paths, "rewrite", &changed_paths);
            }
            crate::print_refactor_report(cli.output, &report)
        }
        RefactorCommand::Move {
            source,
            dest,
            stdin,
            dry_run,
            no_commit,
        } => run_move_command(
            cli,
            paths,
            source.as_deref(),
            dest.as_deref(),
            *stdin,
            *dry_run,
            *no_commit,
        ),
        RefactorCommand::SplitNote {
            source,
            destination,
            from_level,
            through_level,
            keep_source,
            preserve_missing_fragments,
            no_navigation,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let guard = selected_permission_guard(cli, paths)?;
            if !guard.refactor_filter().path_permission().is_unrestricted() {
                return Err(CliError::operation(
                    "permission denied: split-note requires unrestricted refactor scope because it may rewrite inbound links",
                ));
            }
            let report = split_note(
                paths,
                &SplitNoteRequest {
                    source: source.clone(),
                    destination: destination.clone(),
                    from_level: *from_level,
                    through_level: through_level.unwrap_or(*from_level),
                    keep_source: *keep_source,
                    missing_fragment_policy: if *preserve_missing_fragments {
                        MissingFragmentPolicy::Preserve
                    } else {
                        MissingFragmentPolicy::Error
                    },
                    navigation: !*no_navigation,
                    dry_run: *dry_run,
                    permission_profile: cli.permissions.clone(),
                },
            )
            .map_err(CliError::from)?;
            if !dry_run {
                auto_commit
                    .commit(
                        paths,
                        "split-note",
                        &report.changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
                dispatch_refactor_plugin_hooks(cli, paths, "split-note", &report.changed_paths);
            }
            print_split_note_report(cli.output, &report)
        }
        RefactorCommand::FolderNotes {
            from_placement,
            from_name,
            to_placement,
            to_name,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let guard = selected_permission_guard(cli, paths)?;
            if !guard.refactor_filter().path_permission().is_unrestricted() {
                return Err(CliError::operation(
                    "permission denied: folder-note conversion requires unrestricted refactor scope under the selected profile",
                ));
            }
            let source = from_placement
                .zip(from_name.as_ref())
                .map(|(placement, name)| FolderNotesConfig {
                    placement: core_folder_note_placement(placement),
                    name: name.clone(),
                });
            let report = convert_folder_notes(
                paths,
                &FolderNoteConversionRequest {
                    source,
                    destination: FolderNotesConfig {
                        placement: core_folder_note_placement(*to_placement),
                        name: to_name.clone(),
                    },
                    dry_run: *dry_run,
                    permission_profile: cli.permissions.clone(),
                },
            )
            .map_err(CliError::from)?;
            let moved = report
                .moves
                .iter()
                .map(|entry| (entry.source_path.clone(), entry.destination_path.clone()))
                .collect::<Vec<_>>();
            let mut changed_paths = report.changed_paths.clone();
            changed_paths.extend(crate::commands::navigation::follow_up_moves(
                cli, paths, &moved, *dry_run,
            ));
            if !dry_run {
                auto_commit
                    .commit(
                        paths,
                        "folder-notes",
                        &changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
                dispatch_refactor_plugin_hooks(cli, paths, "folder-notes", &changed_paths);
            }
            print_folder_note_conversion(cli.output, &report)
        }
        RefactorCommand::LinkMentions {
            note,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let guard = selected_permission_guard(cli, paths)?;
            if !guard.refactor_filter().path_permission().is_unrestricted() {
                return Err(CliError::operation(
                    "permission denied: link-mentions requires unrestricted refactor scope under the selected profile",
                ));
            }
            let report =
                link_mentions(paths, note.as_deref(), *dry_run, cli.permissions.as_deref())
                    .map_err(CliError::from)?;
            if !dry_run {
                let changed_paths = crate::refactor_changed_files(&report);
                auto_commit
                    .commit(
                        paths,
                        "link-mentions",
                        &changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
                dispatch_refactor_plugin_hooks(cli, paths, "link-mentions", &changed_paths);
            }
            crate::print_refactor_report(cli.output, &report)
        }
        RefactorCommand::LinkTitles {
            query,
            query_json,
            overwrite,
            urls,
            autolinks,
            no_autolinks,
            no_bare_urls,
            dry_run,
            no_commit,
        } => {
            #[cfg(not(feature = "web"))]
            {
                let _ = (
                    query,
                    query_json,
                    overwrite,
                    urls,
                    autolinks,
                    no_autolinks,
                    no_bare_urls,
                    dry_run,
                    no_commit,
                );
                Err(CliError::operation(
                    "`refactor link-titles` requires a build with the `web` feature enabled",
                ))
            }
            #[cfg(feature = "web")]
            {
                let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
                warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
                let request = vulcan_app::link_titles::LinkTitlesRequest {
                    query: query.clone(),
                    query_json: query_json.clone(),
                    overwrite: *overwrite,
                    bare_urls: no_bare_urls.then_some(false),
                    autolinks: if *autolinks {
                        Some(true)
                    } else {
                        no_autolinks.then_some(false)
                    },
                    urls: urls.clone(),
                    dry_run: *dry_run,
                    permission_profile: cli.permissions.clone(),
                };
                let report = vulcan_app::link_titles::refactor_link_titles(paths, &request)
                    .map_err(CliError::from)?;
                if !dry_run && !report.changed_paths.is_empty() {
                    auto_commit
                        .commit(
                            paths,
                            "link-titles",
                            &report.changed_paths,
                            cli.permissions.as_deref(),
                            cli.verbosity(),
                        )
                        .map_err(CliError::operation)?;
                    dispatch_refactor_plugin_hooks(
                        cli,
                        paths,
                        "link-titles",
                        &report.changed_paths,
                    );
                }
                print_link_titles_report(cli.output, &report)
            }
        }
        RefactorCommand::Suggest { command } => handle_suggest_command(
            cli,
            paths,
            command,
            false,
            list_controls,
            stdout_is_tty,
            use_stdout_color,
        ),
    }
}

#[cfg(feature = "web")]
fn print_link_titles_report(
    output: OutputFormat,
    report: &vulcan_app::link_titles::LinkTitlesReport,
) -> Result<(), CliError> {
    use vulcan_app::link_titles::LinkTitleFetchStatus;
    match output {
        OutputFormat::Json => print_json(report),
        OutputFormat::Human | OutputFormat::Markdown => {
            let action = if report.dry_run {
                "Would title"
            } else {
                "Titled"
            };
            for file in &report.files {
                for change in &file.changes {
                    println!(
                        "{action} {}:{} {} -> {}",
                        file.path, change.line, change.before, change.after
                    );
                }
            }
            for fetch in &report.fetches {
                if fetch.status != LinkTitleFetchStatus::Titled {
                    println!(
                        "Failed {} ({} link{}): {}",
                        fetch.url,
                        fetch.links,
                        if fetch.links == 1 { "" } else { "s" },
                        fetch.error.as_deref().unwrap_or("no title")
                    );
                }
            }
            for skip in &report.skipped {
                let reason = serde_json::to_value(skip.reason)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_string))
                    .unwrap_or_default();
                println!(
                    "Skipped {}:{} {} ({reason})",
                    skip.path, skip.line, skip.url
                );
            }
            let summary = &report.summary;
            println!(
                "{} links in {} notes: {} titled, {} of {} URLs failed, {} skipped",
                summary.links,
                summary.notes,
                summary.titled,
                summary.failed,
                summary.urls,
                summary.skipped
            );
            Ok(())
        }
    }
}

fn core_folder_note_placement(value: FolderNotePlacementArg) -> FolderNotePlacement {
    match value {
        FolderNotePlacementArg::Inside => FolderNotePlacement::Inside,
        FolderNotePlacementArg::Outside => FolderNotePlacement::Outside,
    }
}

fn print_folder_note_conversion(
    output: OutputFormat,
    report: &FolderNoteConversionReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(report),
        OutputFormat::Human | OutputFormat::Markdown => {
            let action = if report.dry_run {
                "Would move"
            } else {
                "Moved"
            };
            for entry in &report.moves {
                println!(
                    "{action} {} -> {} ({})",
                    entry.source_path, entry.destination_path, entry.folder
                );
            }
            if report.moves.is_empty() {
                println!("No folder notes needed moving.");
            }
            if report.config_updated {
                println!(
                    "{} folder-note config: {}",
                    if report.dry_run {
                        "Would update"
                    } else {
                        "Updated"
                    },
                    report.config_path.display()
                );
            }
            Ok(())
        }
    }
}

fn print_split_note_report(output: OutputFormat, report: &SplitNoteReport) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(report),
        OutputFormat::Human | OutputFormat::Markdown => {
            let action = if report.dry_run {
                "Would create"
            } else {
                "Created"
            };
            println!(
                "{} note tree from {} at {} ({} notes)",
                if report.dry_run {
                    "Planned"
                } else {
                    "Materialized"
                },
                report.source_path,
                report.destination_root,
                report.notes.len()
            );
            for note in &report.notes {
                println!("{action} {} ({})", note.path, note.title);
            }
            let rewrite_count = report
                .rewritten_files
                .iter()
                .map(|file| file.changes.len())
                .sum::<usize>();
            if rewrite_count > 0 {
                println!(
                    "{} {rewrite_count} link(s) across {} file(s).",
                    if report.dry_run {
                        "Would rewrite"
                    } else {
                        "Rewrote"
                    },
                    report.rewritten_files.len()
                );
            }
            if report.source_retained {
                println!("Retained source note {}.", report.source_path);
            } else if report.dry_run {
                println!("Would replace source note {}.", report.source_path);
            } else {
                println!("Replaced source note {}.", report.source_path);
            }
            for diagnostic in &report.diagnostics {
                println!("Warning [{}]: {}", diagnostic.code, diagnostic.message);
            }
            Ok(())
        }
    }
}

pub(crate) fn handle_suggest_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &SuggestCommand,
    interactive_note_selection: bool,
    list_controls: &ListOutputControls,
    stdout_is_tty: bool,
    use_stdout_color: bool,
) -> Result<(), CliError> {
    match command {
        SuggestCommand::Links {
            note,
            min_score,
            accept,
            reject,
            status,
            accepted,
            apply,
            dry_run,
            export,
        } => {
            let export = crate::resolve_cli_export(export)?;
            if *accepted && status.is_some() {
                return Err(CliError::operation(
                    "`suggest links` accepts either --accepted or --status, not both",
                ));
            }
            if let Some(id) = accept {
                let suggestion = accept_link_suggestion(paths, id).map_err(CliError::operation)?;
                return crate::print_link_suggestions_report(
                    cli.output,
                    &vulcan_core::LinkSuggestionsReport {
                        suggestions: vec![suggestion],
                    },
                    list_controls,
                    stdout_is_tty,
                    use_stdout_color,
                    export.as_ref(),
                );
            }
            if let Some(id) = reject {
                let suggestion = reject_link_suggestion(paths, id).map_err(CliError::operation)?;
                return crate::print_link_suggestions_report(
                    cli.output,
                    &vulcan_core::LinkSuggestionsReport {
                        suggestions: vec![suggestion],
                    },
                    list_controls,
                    stdout_is_tty,
                    use_stdout_color,
                    export.as_ref(),
                );
            }
            let note = if note.is_some() || interactive_note_selection {
                Some(resolve_note_argument(
                    paths,
                    note.as_deref(),
                    interactive_note_selection,
                    "note",
                )?)
            } else {
                None
            };
            let status = if *accepted {
                Some(LinkSuggestionStatus::Accepted)
            } else if *apply {
                Some(LinkSuggestionStatus::Pending)
            } else {
                status.map(|status| match status {
                    SuggestLinkStatusArg::Pending => LinkSuggestionStatus::Pending,
                    SuggestLinkStatusArg::Accepted => LinkSuggestionStatus::Accepted,
                    SuggestLinkStatusArg::Rejected => LinkSuggestionStatus::Rejected,
                })
            };
            let min_score = min_score.parse::<f64>().map_err(|error| {
                CliError::operation(format!("invalid --min-score `{min_score}`: {error}"))
            })?;
            let mut report = suggest_links(
                paths,
                note.as_deref(),
                list_controls.limit,
                min_score,
                status,
            )
            .map_err(CliError::operation)?;
            if *apply && !*dry_run {
                let mut accepted = Vec::new();
                for suggestion in &report.suggestions {
                    accepted.push(
                        accept_link_suggestion(paths, &suggestion.id)
                            .map_err(CliError::operation)?,
                    );
                }
                report = vulcan_core::LinkSuggestionsReport {
                    suggestions: accepted,
                };
            }
            crate::print_link_suggestions_report(
                cli.output,
                &report,
                list_controls,
                stdout_is_tty,
                use_stdout_color,
                export.as_ref(),
            )
        }
        SuggestCommand::Mentions { note, export } => {
            let note = if note.is_some() || interactive_note_selection {
                Some(resolve_note_argument(
                    paths,
                    note.as_deref(),
                    interactive_note_selection,
                    "note",
                )?)
            } else {
                None
            };
            let report = suggest_mentions(paths, note.as_deref()).map_err(CliError::operation)?;
            let export = crate::resolve_cli_export(export)?;
            crate::print_mention_suggestions_report(
                cli.output,
                &report,
                list_controls,
                stdout_is_tty,
                use_stdout_color,
                export.as_ref(),
            )
        }
        SuggestCommand::Duplicates { export } => {
            let report = suggest_duplicates(paths).map_err(CliError::operation)?;
            let export = crate::resolve_cli_export(export)?;
            crate::print_duplicate_suggestions_report(
                cli.output,
                &report,
                list_controls,
                stdout_is_tty,
                use_stdout_color,
                export.as_ref(),
            )
        }
    }
}

fn print_relationship_reconcile_report(
    output: OutputFormat,
    report: &vulcan_app::relationships::RelationshipReconcileReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(report),
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.notes.is_empty() {
                println!("Alias annotations and frontmatter relationships agree.");
                return Ok(());
            }
            for note in &report.notes {
                println!("{}", note.path);
                for addition in &note.additions {
                    let verb = if report.dry_run { "would add" } else { "added" };
                    println!(
                        "  + {verb} {} `{}` -> {}: {}",
                        addition.form, addition.relationship, addition.target, addition.text
                    );
                }
                for conflict in &note.conflicts {
                    println!("  ! {}: {}", conflict.code, conflict.message);
                }
            }
            if report.direction.is_none() && report.summary.conflicts > 0 {
                println!(
                    "Nothing written; pass --direction alias-to-frontmatter or frontmatter-to-alias to add what one side lacks."
                );
            }
            Ok(())
        }
    }
}
