//! `vulcan tasks log` and `vulcan tasks thread`: a task note's log and the
//! hub threads that reference it (`docs/specs/hub-attention.md` §6.2).

use vulcan_app::commit::AutoCommitPolicy;
use vulcan_app::hub::tasks::TaskLogPost;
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
            thread,
            actor,
            target,
            dry_run,
            no_commit,
        } => run_log(
            cli,
            paths,
            guard,
            &TaskLogRequest {
                task: task.clone(),
                text: text.clone(),
                dry_run: *dry_run,
            },
            TaskLogPost::when(*post, thread.as_deref()),
            (actor, target),
            *no_commit,
        ),
        TasksCommand::Thread {
            task,
            list,
            actor,
            target,
        } => run_thread(cli, paths, task, *list, actor, target),
        _ => unreachable!("task_hub serves `tasks log` and `tasks thread`"),
    }
}

/// `vulcan tasks log`: the line, and with `post` (naming the thread when
/// given) the post to the task's thread, picked before the line is written
/// so a call that must name a thread writes nothing.
fn run_log(
    cli: &Cli,
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    request: &TaskLogRequest,
    post: TaskLogPost<'_>,
    (actor, target): (&crate::cli::HubActorArgs, &crate::cli::HubRemoteArgs),
    no_commit: bool,
) -> Result<(), CliError> {
    let auto_commit = AutoCommitPolicy::for_mutation(paths, no_commit);
    let planned = apply_task_log_with_guard(
        paths,
        &TaskLogRequest {
            dry_run: true,
            ..request.clone()
        },
        Some(guard),
    )
    .map_err(CliError::operation)?;
    // A hub that cannot be reached only skips the post; a thread to name
    // refuses the whole call.
    let hub = match post {
        TaskLogPost::No => None,
        TaskLogPost::To(thread) => {
            let config = vulcan_core::load_vault_config(paths).config.hub;
            match hub_client(cli, paths, &config, actor, target) {
                Err(error) => Some(Err(error.to_string())),
                Ok(client) => match client.task_post_target(&planned.task, thread) {
                    Ok(target) => Some(Ok((client, target))),
                    Err(error @ vulcan_app::hub::HubError::Argument { .. }) => {
                        return Err(CliError::operation(error))
                    }
                    Err(error) => Some(Err(hub_error(error).to_string())),
                },
            }
        }
    };
    let report = if request.dry_run {
        planned
    } else {
        let report =
            apply_task_log_with_guard(paths, request, Some(guard)).map_err(CliError::operation)?;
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
        report
    };
    // The line is written: a post that fails is reported, not an error
    // that would suggest logging again.
    let (posted, post_skipped) = match hub {
        _ if request.dry_run => (None, None),
        None => (None, None),
        Some(Err(reason)) => (None, Some(reason)),
        Some(Ok((_, None))) => (
            None,
            Some(vulcan_app::hub::tasks::NO_LOG_THREAD.to_string()),
        ),
        Some(Ok((client, Some(thread)))) => {
            match client.post_task_log(&report.task, &request.text, Some(&thread.id)) {
                Ok(Some(outcome)) => (Some(outcome), None),
                Ok(None) => (
                    None,
                    Some(vulcan_app::hub::tasks::NO_LOG_THREAD.to_string()),
                ),
                Err(error) => (None, Some(hub_error(error).to_string())),
            }
        }
    };
    let audience = posted
        .as_ref()
        .map(|outcome| vulcan_app::hub::tasks::audience(&outcome.thread));
    if cli.output == OutputFormat::Json {
        let mut value = serde_json::to_value(&report).map_err(CliError::operation)?;
        if let Some(outcome) = &posted {
            value["post"] = serde_json::to_value(outcome).map_err(CliError::operation)?;
            value["audience"] = serde_json::to_value(&audience).map_err(CliError::operation)?;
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
        println!(
            "Posted to thread {}, seen by {}",
            outcome.thread.id,
            audience.unwrap_or_default().join(", ")
        );
    }
    if let Some(reason) = post_skipped {
        println!("Not posted: {reason}");
    }
    Ok(())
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
