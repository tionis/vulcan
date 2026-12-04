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

/// `hedgedoc create` in text: what was (or would be) created, and links
/// HedgeDoc cannot follow.
#[cfg(feature = "web")]
fn print_created(report: &vulcan_app::hedgedoc::notes::CreateNoteReport) {
    match &report.note_url {
        Some(url) => println!("created {url} and bound {} to it", report.path),
        None => println!(
            "would create a HedgeDoc note on {} from {} and bind it with `{}`",
            report.server_url, report.path, report.property
        ),
    }
    for transfer in &report.transfers {
        match (&transfer.url, &transfer.message) {
            (_, Some(message)) => eprintln!("warning: {} not uploaded: {message}", transfer.path),
            (Some(url), None) => println!("uploaded {} as {url}", transfer.path),
            (None, None) => println!("would upload {}", transfer.path),
        }
    }
    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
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
            print_created(&report);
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
        HedgedocCommand::Share {
            note,
            route_name: route,
            profile,
            duration,
            daemon: true,
        } => share_in_daemon(
            cli,
            paths,
            note,
            route.as_deref(),
            profile.as_deref(),
            *duration,
        ),
        HedgedocCommand::Share {
            note,
            route_name: route,
            profile,
            duration,
            daemon: false,
        } => {
            let target = resolve_target(&config, route.as_deref(), profile.as_deref())
                .map_err(CliError::operation)?;
            share(cli, paths, &target, note, *duration)
        }
        HedgedocCommand::Sessions => list_sessions(cli, paths),
        HedgedocCommand::Stop { note, wait } => stop_session(cli, paths, note, *wait),
    }
}

#[cfg(feature = "web")]
fn list_sessions(cli: &Cli, paths: &VaultPaths) -> Result<(), CliError> {
    use crate::output::print_json;
    use crate::OutputFormat;

    let sessions = vulcan_app::integrations::sessions::active_sessions(paths)
        .map_err(CliError::operation)?
        .into_iter()
        .filter(|session| session.connector == "hedgedoc")
        .collect::<Vec<_>>();
    if cli.output == OutputFormat::Json {
        return print_json(&sessions);
    }
    if sessions.is_empty() {
        println!("No live sessions.");
    }
    for session in &sessions {
        println!(
            "{}\t{}\t{} (pid {})",
            session.path, session.remote_url, session.holder, session.pid
        );
    }
    Ok(())
}

#[cfg(feature = "web")]
fn stop_session(cli: &Cli, paths: &VaultPaths, note: &str, wait: u64) -> Result<(), CliError> {
    use crate::output::print_json;
    use crate::OutputFormat;

    let report = vulcan_app::hedgedoc::live::stop_session(
        paths,
        cli.permissions.as_deref(),
        note,
        std::time::Duration::from_secs(wait),
    )
    .map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        return print_json(&report);
    }
    if report.stopped {
        println!("stopped the live session on {}", report.path);
        Ok(())
    } else {
        Err(CliError::operation(format!(
            "asked the live session on {} to stop, but it still holds the note after {wait}s",
            report.path
        )))
    }
}

/// Asks the running daemon to hold the session.
#[cfg(feature = "web")]
fn share_in_daemon(
    cli: &Cli,
    paths: &VaultPaths,
    note: &str,
    route: Option<&str>,
    profile: Option<&str>,
    duration: Option<u64>,
) -> Result<(), CliError> {
    use crate::output::print_json;
    use crate::OutputFormat;

    if cli.permissions.is_some() {
        return Err(CliError::operation(
            "`--daemon` sessions run under the vault registration's permission profile; drop `--permissions`",
        ));
    }
    let context = vulcan_daemon::process::DaemonProcessContext::user_default()
        .map_err(CliError::operation)?;
    let started = vulcan_daemon::process::request_hedgedoc_share(
        &context,
        paths.vault_root(),
        &serde_json::json!({
            "note": note,
            "route": route,
            "profile": profile,
            "duration_seconds": duration,
        }),
    )
    .map_err(CliError::operation)?;
    if cli.output == OutputFormat::Json {
        return print_json(&started);
    }
    println!(
        "the daemon is sharing {} at {}; `vulcan hedgedoc stop {}` ends it",
        started["path"].as_str().unwrap_or(note),
        started["note_url"].as_str().unwrap_or_default(),
        started["path"].as_str().unwrap_or(note),
    );
    Ok(())
}

/// Runs a live session in the foreground: the first Ctrl-C stops it after
/// sending pending edits, a second drops the connection at once.
#[cfg(feature = "web")]
fn share(
    cli: &Cli,
    paths: &VaultPaths,
    target: &vulcan_app::hedgedoc::notes::HedgeDocTarget<'_>,
    note: &str,
    duration: Option<u64>,
) -> Result<(), CliError> {
    use crate::output::print_json;
    use crate::OutputFormat;
    use vulcan_app::hedgedoc::live::{share_note, ShareEvent, ShareRequest, ShareStop};

    let stop = ShareStop::new();
    {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            runtime.block_on(async {
                if tokio::signal::ctrl_c().await.is_ok() {
                    stop.stop();
                }
                if tokio::signal::ctrl_c().await.is_ok() {
                    stop.abort();
                }
            });
        });
    }
    if let Some(seconds) = duration {
        let stop = stop.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(seconds));
            stop.stop();
        });
    }
    let json = cli.output == OutputFormat::Json;
    let mut on_event = |event: &ShareEvent| {
        if json {
            if let Ok(line) = serde_json::to_string(event) {
                println!("{line}");
            }
            return;
        }
        match event {
            ShareEvent::Started { path, note_url, .. } => {
                println!("sharing {path} at {note_url} (Ctrl-C to stop)");
            }
            ShareEvent::Pulled { merged, .. } => println!(
                "pulled HedgeDoc edits{}",
                if *merged { ", merged with yours" } else { "" }
            ),
            ShareEvent::Pushed { merged, .. } => println!(
                "sent your edits{}",
                if *merged { ", merged with others'" } else { "" }
            ),
            ShareEvent::Disconnected { message } => {
                eprintln!("disconnected ({message}); reconnecting");
            }
            ShareEvent::Resynced { .. } => println!("reconnected"),
        }
    };
    let summary = share_note(
        paths,
        target,
        &ShareRequest {
            note,
            permissions: cli.permissions.as_deref(),
            holder: "cli",
        },
        &stop,
        &mut on_event,
    )
    .map_err(CliError::operation)?;
    if json {
        let mut line = serde_json::to_value(&summary).map_err(CliError::operation)?;
        line["event"] = serde_json::Value::String("ended".into());
        return print_json(&line);
    }
    println!(
        "{} the live session on {}: {} pull(s), {} push(es)",
        summary.ended, summary.path, summary.pulled, summary.pushed
    );
    Ok(())
}
