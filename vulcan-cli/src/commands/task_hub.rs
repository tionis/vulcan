//! `vulcan tasks log` and `vulcan tasks thread`: a task note's log and the
//! hub threads that reference it (`docs/specs/hub-attention.md` §6.2).

use vulcan_app::commit::AutoCommitPolicy;
use vulcan_app::tasks::{apply_task_log_with_guard, TaskLogRequest};
use vulcan_core::{ProfilePermissionGuard, VaultPaths};

use crate::cli::{Cli, TasksCommand};
use crate::commands::hub::{hub_client, hub_error, print_thread, print_thread_line};
use crate::output::print_json;
use crate::{CliError, OutputFormat};

pub(crate) fn run(
    cli: &Cli,
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    command: &TasksCommand,
) -> Result<(), CliError> {
    match command {
        TasksCommand::Log {
            task,
            text,
            post,
            actor,
            target,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            let report = apply_task_log_with_guard(
                paths,
                &TaskLogRequest {
                    task: task.clone(),
                    text: text.clone(),
                    dry_run: *dry_run,
                },
                Some(guard),
            )
            .map_err(CliError::operation)?;
            if !*dry_run {
                vulcan_app::scan::refresh_cache_for_paths(paths, &report.changed_paths)
                    .map_err(CliError::operation)?;
                auto_commit
                    .commit(
                        paths,
                        "tasks log",
                        &report.changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
            }
            // The line is written: a post that fails is reported, not an
            // error that would suggest logging again.
            let (posted, post_skipped) = if *post && !*dry_run {
                let config = vulcan_core::load_vault_config(paths).config.hub;
                match hub_client(cli, paths, &config, actor, target)
                    .and_then(|client| client.post_task_log(&report.task, text).map_err(hub_error))
                {
                    Ok(Some(outcome)) => (Some(outcome), None),
                    Ok(None) => (
                        None,
                        Some("no hub thread you can see references this task".to_string()),
                    ),
                    Err(error) => (None, Some(error.to_string())),
                }
            } else {
                (None, None)
            };
            if cli.output == OutputFormat::Json {
                let mut value = serde_json::to_value(&report).map_err(CliError::operation)?;
                if let Some(outcome) = &posted {
                    value["post"] = serde_json::to_value(outcome).map_err(CliError::operation)?;
                }
                if let Some(reason) = &post_skipped {
                    value["post_skipped"] = serde_json::Value::String(reason.clone());
                }
                return print_json(&value);
            }
            let verb = if report.dry_run {
                "Would log"
            } else {
                "Logged"
            };
            println!("{verb} to {}: {}", report.path, report.line);
            if let Some(outcome) = posted {
                println!("Posted to thread {}", outcome.thread.id);
            }
            if let Some(reason) = post_skipped {
                println!("Not posted: {reason}");
            }
            Ok(())
        }
        TasksCommand::Thread {
            task,
            list,
            actor,
            target,
        } => run_thread(cli, paths, task, *list, actor, target),
        _ => unreachable!("task_hub serves `tasks log` and `tasks thread`"),
    }
}

/// `vulcan tasks thread`: the threads referencing a task, and the newest.
fn run_thread(
    cli: &Cli,
    paths: &VaultPaths,
    task: &str,
    list: bool,
    actor: &crate::cli::HubActorArgs,
    target: &crate::cli::HubRemoteArgs,
) -> Result<(), CliError> {
    let config = vulcan_core::load_vault_config(paths).config.hub;
    let client = hub_client(cli, paths, &config, actor, target)?;
    let listed = client.task_threads(task).map_err(hub_error)?;
    let newest = listed
        .threads
        .first()
        .map(|thread| thread.thread.id.clone());
    let page = match (&newest, list) {
        (Some(id), false) => Some(client.thread(id, None, 50).map_err(hub_error)?),
        _ => None,
    };
    if cli.output == OutputFormat::Json {
        return print_json(&serde_json::json!({
            "task": listed.task,
            "threads": listed.threads,
            "open": page,
        }));
    }
    println!("Task: {}", listed.task.label());
    if listed.threads.is_empty() {
        println!("No thread you can see references this task.");
        return Ok(());
    }
    for thread in &listed.threads {
        print_thread_line(&thread.thread);
    }
    if let Some(page) = page {
        println!();
        print_thread(&page);
    }
    Ok(())
}
