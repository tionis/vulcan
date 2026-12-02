//! `vulcan hedgedoc`: create HedgeDoc notes from vault notes and find the
//! HedgeDoc note a vault note is bound to.

use vulcan_core::{load_vault_config, VaultConfig, VaultPaths};

use crate::{Cli, CliError, HedgedocCommand};

fn load_config(paths: &VaultPaths) -> Result<VaultConfig, CliError> {
    let loaded = load_vault_config(paths);
    if let Some(diagnostic) = loaded.diagnostics.first() {
        return Err(CliError::operation(format!(
            "fix the configuration first: {}",
            diagnostic.message
        )));
    }
    Ok(loaded.config)
}

#[cfg(not(feature = "web"))]
pub(crate) fn handle_hedgedoc_command(
    _cli: &Cli,
    paths: &VaultPaths,
    _command: &HedgedocCommand,
) -> Result<(), CliError> {
    load_config(paths)?;
    Err(CliError::operation(
        "HedgeDoc support needs a Vulcan built with the `web` feature",
    ))
}

#[cfg(feature = "web")]
pub(crate) fn handle_hedgedoc_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &HedgedocCommand,
) -> Result<(), CliError> {
    use crate::output::print_json;
    use crate::{AutoCommitPolicy, OutputFormat};
    use vulcan_app::hedgedoc::notes::{create_note, note_link, resolve_target, CreateNoteRequest};

    let config = load_config(paths)?;
    match command {
        HedgedocCommand::Create {
            note,
            route_name: route,
            profile,
            alias,
            permission,
            dry_run,
            no_commit,
        } => {
            let target = resolve_target(&config, route.as_deref(), profile.as_deref())
                .map_err(CliError::operation)?;
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            let report = create_note(
                paths,
                &target,
                &CreateNoteRequest {
                    note,
                    alias: alias.as_deref(),
                    permission: permission.as_deref(),
                    permissions: cli.permissions.as_deref(),
                    dry_run: *dry_run,
                },
            )
            .map_err(CliError::operation)?;
            if !report.changed_paths.is_empty() {
                auto_commit
                    .commit(
                        paths,
                        "hedgedoc create",
                        &report.changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
            }
            if cli.output == OutputFormat::Json {
                return print_json(&report);
            }
            match &report.note_url {
                Some(url) => println!("created {url} and bound {} to it", report.path),
                None => println!(
                    "would create a HedgeDoc note on {} from {} and bind it with `{}`",
                    report.server_url, report.path, report.property
                ),
            }
            Ok(())
        }
        HedgedocCommand::Open {
            note,
            route_name: route,
            profile,
            browser,
        } => {
            let target = resolve_target(&config, route.as_deref(), profile.as_deref())
                .map_err(CliError::operation)?;
            let link = note_link(paths, &target, cli.permissions.as_deref(), note)
                .map_err(CliError::operation)?;
            if *browser && !vulcan_app::sync_forge::open_in_browser(&link.note_url) {
                eprintln!("could not start a browser; open the URL yourself");
            }
            if cli.output == OutputFormat::Json {
                return print_json(&link);
            }
            println!("{}", link.note_url);
            Ok(())
        }
    }
}
