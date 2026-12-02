//! `vulcan integration binding`: frontmatter bindings between notes and
//! remote objects (`vulcan.bindings`).

use vulcan_app::bindings::{
    add_binding, list_bindings, remove_binding, show_bindings, validate_bindings,
};
use vulcan_core::bindings::{BindingRelation, ExternalBinding};
use vulcan_core::{VaultConfig, VaultPaths};

use crate::output::print_json;
use crate::{
    refactor_changed_files, selected_read_permission_filter, AutoCommitPolicy, Cli, CliError,
    IntegrationBindingCommand, OutputFormat,
};

pub(crate) fn handle_binding_command(
    cli: &Cli,
    paths: &VaultPaths,
    config: &VaultConfig,
    command: &IntegrationBindingCommand,
) -> Result<(), CliError> {
    let filter = selected_read_permission_filter(cli, paths)?;
    match command {
        IntegrationBindingCommand::List { route_name, note } => {
            let notes = list_bindings(
                paths,
                filter.as_ref(),
                route_name.as_deref(),
                note.as_deref(),
            )
            .map_err(CliError::operation)?;
            print_bindings(cli.output, &notes)
        }
        IntegrationBindingCommand::Show { note } => {
            let view =
                show_bindings(paths, config, filter.as_ref(), note).map_err(CliError::operation)?;
            print_note_bindings(cli.output, &view)
        }
        IntegrationBindingCommand::Migrate {
            route_name,
            keep_property,
            dry_run,
            no_commit,
        } => migrate(
            cli,
            paths,
            config,
            route_name,
            *keep_property,
            *dry_run,
            *no_commit,
        ),
        IntegrationBindingCommand::Validate => validate(cli, paths, config, filter.as_ref()),
        IntegrationBindingCommand::Add {
            note,
            route_name: route,
            remote_id,
            relation,
            remote_type,
            recurrence_id,
            dry_run,
            no_commit,
        } => {
            let binding = binding_from_args(
                config,
                route,
                remote_id,
                relation,
                remote_type.as_deref(),
                recurrence_id.as_deref(),
            );
            write(cli, paths, "binding add", *dry_run, *no_commit, || {
                add_binding(
                    paths,
                    config,
                    note,
                    &binding,
                    *dry_run,
                    cli.permissions.as_deref(),
                )
            })
        }
        IntegrationBindingCommand::Remove {
            note,
            route_name: route,
            remote_id,
            recurrence_id,
            dry_run,
            no_commit,
        } => write(cli, paths, "binding remove", *dry_run, *no_commit, || {
            remove_binding(
                paths,
                note,
                route,
                remote_id,
                recurrence_id.as_deref(),
                *dry_run,
                cli.permissions.as_deref(),
            )
        }),
    }
}

fn validate(
    cli: &Cli,
    paths: &VaultPaths,
    config: &VaultConfig,
    filter: Option<&vulcan_core::permissions::PermissionFilter>,
) -> Result<(), CliError> {
    let report = validate_bindings(paths, config, filter).map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        print_json(&report)?;
    } else if report.diagnostics.is_empty() {
        println!(
            "{} binding(s) in {} note(s) are valid.",
            report.binding_count, report.note_count
        );
    } else {
        for diagnostic in &report.diagnostics {
            let index = diagnostic
                .index
                .map_or_else(String::new, |index| format!("[{index}]"));
            println!(
                "{:?}\t{}{index}\t{}",
                diagnostic.severity, diagnostic.path, diagnostic.message
            );
        }
    }
    if report.valid {
        Ok(())
    } else {
        Err(CliError::issues("binding validation failed"))
    }
}

fn migrate(
    cli: &Cli,
    paths: &VaultPaths,
    config: &VaultConfig,
    route: &str,
    keep_property: bool,
    dry_run: bool,
    no_commit: bool,
) -> Result<(), CliError> {
    let auto_commit = AutoCommitPolicy::for_mutation(paths, no_commit);
    let report = vulcan_app::hedgedoc::migrate::migrate_bindings(
        paths,
        config,
        &vulcan_app::hedgedoc::migrate::MigrateRequest {
            route,
            keep_property,
            dry_run,
            permissions: cli.permissions.as_deref(),
        },
    )
    .map_err(CliError::operation)?;
    if !report.changed_paths.is_empty() {
        auto_commit
            .commit(
                paths,
                "binding migrate",
                &report.changed_paths,
                cli.permissions.as_deref(),
                cli.verbosity(),
            )
            .map_err(CliError::operation)?;
    }
    if cli.output == OutputFormat::Json {
        return print_json(&report);
    }
    let verb = if dry_run { "would migrate" } else { "migrated" };
    for note in &report.migrated {
        println!("{verb}\t{}\t{}", note.path, note.note_url);
    }
    for skipped in &report.skipped {
        println!("skipped\t{}\t{}", skipped.path, skipped.message);
    }
    println!(
        "{} note(s) {verb} to route `{}`{}",
        report.migrated.len(),
        report.route,
        if keep_property {
            format!(", keeping `{}`", report.property)
        } else {
            String::new()
        }
    );
    Ok(())
}

fn write(
    cli: &Cli,
    paths: &VaultPaths,
    action: &str,
    dry_run: bool,
    no_commit: bool,
    run: impl FnOnce() -> Result<vulcan_core::refactor::RefactorReport, vulcan_app::AppError>,
) -> Result<(), CliError> {
    let auto_commit = AutoCommitPolicy::for_mutation(paths, no_commit);
    let report = run().map_err(CliError::operation)?;
    if !dry_run {
        auto_commit
            .commit(
                paths,
                action,
                &refactor_changed_files(&report),
                cli.permissions.as_deref(),
                cli.verbosity(),
            )
            .map_err(CliError::operation)?;
    }
    if cli.output == OutputFormat::Json {
        return print_json(&report);
    }
    if report.files.is_empty() {
        println!("Nothing to change.");
    }
    for file in &report.files {
        let verb = if dry_run { "would update" } else { "updated" };
        println!("{verb} {}", file.path);
    }
    Ok(())
}

/// The binding `integration binding add` describes. A reference-source
/// route implies the remote type (`event` or `contact`).
fn binding_from_args(
    config: &VaultConfig,
    route: &str,
    remote_id: &str,
    relation: &str,
    remote_type: Option<&str>,
    recurrence_id: Option<&str>,
) -> ExternalBinding {
    let relation = match relation {
        "publication" => BindingRelation::Publication,
        "import" => BindingRelation::Import,
        "mirror" => BindingRelation::Mirror,
        "proxy" => BindingRelation::Proxy,
        _ => BindingRelation::Reference,
    };
    let implied = config
        .integrations
        .routes
        .get(route)
        .filter(|route| route.connector.is_reference_source())
        .map(|route| {
            if route.connector == vulcan_core::config::IntegrationConnectorConfig::Carddav {
                "contact"
            } else {
                "event"
            }
        });
    ExternalBinding {
        route: route.to_string(),
        remote_id: remote_id.to_string(),
        remote_type: remote_type.or(implied).map(str::to_string),
        relation,
        recurrence_id: recurrence_id.map(str::to_string),
    }
}

fn print_bindings(
    output: OutputFormat,
    notes: &[vulcan_core::bindings::NoteBindings],
) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(&notes);
    }
    if notes.is_empty() {
        println!("No bindings.");
    }
    for note in notes {
        for binding in &note.bindings {
            let occurrence = binding
                .recurrence_id
                .as_deref()
                .map_or_else(String::new, |id| format!(" @ {id}"));
            println!(
                "{}\t{}\t{}\t{}{occurrence}",
                note.path,
                binding.relation.as_str(),
                binding.route,
                binding.remote_id
            );
        }
    }
    Ok(())
}

fn print_note_bindings(
    output: OutputFormat,
    view: &vulcan_app::bindings::NoteBindingsView,
) -> Result<(), CliError> {
    if output == OutputFormat::Json {
        return print_json(view);
    }
    println!("{}", view.path);
    if view.bindings.is_empty() && view.hedgedoc.is_empty() {
        println!("  no bindings");
    }
    for binding in &view.bindings {
        println!(
            "  {}\t{}\t{}",
            binding.relation.as_str(),
            binding.route,
            binding.remote_id
        );
    }
    for hedgedoc in &view.hedgedoc {
        match (&hedgedoc.note_url, &hedgedoc.problem) {
            (Some(url), _) => {
                let routes = hedgedoc
                    .routes
                    .iter()
                    .map(|route| {
                        format!(
                            "{}{}",
                            route.route,
                            if route.tracked {
                                " (synced)"
                            } else {
                                " (not synced yet)"
                            }
                        )
                    })
                    .collect::<Vec<_>>();
                println!(
                    "  hedgedoc\t{}\t{url}\t{}",
                    hedgedoc.property,
                    if routes.is_empty() {
                        "no route".to_string()
                    } else {
                        routes.join(", ")
                    }
                );
            }
            (None, problem) => println!(
                "  hedgedoc\t{}\tinvalid: {}",
                hedgedoc.property,
                problem.as_deref().unwrap_or("")
            ),
        }
    }
    for diagnostic in &view.diagnostics {
        println!("  {:?}: {}", diagnostic.severity, diagnostic.message);
    }
    Ok(())
}
