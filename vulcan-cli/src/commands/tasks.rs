#![allow(clippy::too_many_lines)]

use crate::commit::AutoCommitPolicy;
use crate::editor::open_in_editor;
use crate::output::{print_json, render_human_value, ListOutputControls};
use crate::{
    print_bases_report, print_edit_report, refresh_after_write, resolve_cli_export,
    run_incremental_scan, warn_auto_commit_if_needed, Cli, CliError, EditReport, OutputFormat,
    TasksCommand, TasksListSourceArg, TasksPomodoroCommand, TasksReminderCommand,
    TasksTrackCommand, TasksTrackSummaryPeriodArg, TasksViewCommand,
};
use serde_json::Value;
use vulcan_app::tasks::{
    apply_task_add_with_guard, apply_task_archive_with_guard, apply_task_complete_with_guard,
    apply_task_convert_with_guard, apply_task_create_with_guard,
    apply_task_pomodoro_start_with_guard, apply_task_pomodoro_stop_with_guard,
    apply_task_reminder_add_with_guard, apply_task_reminder_remove_with_guard,
    apply_task_reschedule_with_guard, apply_task_set_with_guard, apply_task_track_start_with_guard,
    apply_task_track_stop_with_guard, build_task_due_report_with_guard,
    build_task_ics_export_with_guard, build_task_pomodoro_status_report_with_guard,
    build_task_reminders_report_with_guard, build_task_show_report_with_guard,
    build_task_track_log_report_with_guard, build_task_track_status_report_with_guard,
    build_task_track_summary_report_with_guard, build_tasks_blocked_report_with_guard,
    build_tasks_eval_report_with_guard, build_tasks_graph_report_with_guard,
    build_tasks_list_report_with_guard, build_tasks_next_report_with_guard,
    build_tasks_query_result_with_guard, build_tasks_view_list_report_with_guard,
    build_tasks_view_report_with_guard,
    process_due_tasknote_auto_archives_with_guard as app_process_due_tasknote_auto_archives,
    TaskAddReport, TaskAddRequest as AppTaskAddRequest,
    TaskArchiveRequest as AppTaskArchiveRequest, TaskCompleteRequest as AppTaskCompleteRequest,
    TaskConvertReport, TaskConvertRequest as AppTaskConvertRequest, TaskCreateReport,
    TaskCreateRequest as AppTaskCreateRequest, TaskDueReport, TaskEvalRequest, TaskFieldAssignment,
    TaskIcsExport, TaskIcsRequest, TaskListRequest, TaskMutationReport, TaskNotesViewListReport,
    TaskPomodoroReport, TaskPomodoroStartRequest as AppTaskPomodoroStartRequest,
    TaskPomodoroStatusReport, TaskPomodoroStopRequest as AppTaskPomodoroStopRequest,
    TaskReminderAddRequest, TaskReminderRemoveRequest, TaskRemindersReport,
    TaskRescheduleRequest as AppTaskRescheduleRequest, TaskSetRequest as AppTaskSetRequest,
    TaskShowReport, TaskTrackLogReport, TaskTrackReport,
    TaskTrackStartRequest as AppTaskTrackStartRequest, TaskTrackStatusReport,
    TaskTrackStopRequest as AppTaskTrackStopRequest,
    TaskTrackSummaryPeriod as AppTaskTrackSummaryPeriod, TaskTrackSummaryReport,
    TasksBlockedReport, TasksEvalReport, TasksGraphReport, TasksNextReport,
};
use vulcan_core::config::TasksDefaultSource;
use vulcan_core::Verbosity;
use vulcan_core::{BasesEvalReport, ProfilePermissionGuard, TasksQueryResult, VaultPaths};

#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_tasks_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &TasksCommand,
    list_controls: &ListOutputControls,
    stdout_is_tty: bool,
    use_stdout_color: bool,
    use_stderr_color: bool,
) -> Result<(), CliError> {
    let guard = crate::selected_permission_guard(cli, paths)?;
    // A routed `tasks query` refreshes nothing here, but the auto-archive
    // upkeep reads the cache and may write: with it configured, refresh now
    // and run the query here.
    let routing = crate::routing::defers_refresh(cli)
        && !vulcan_app::tasks::tasknote_auto_archive_enabled(
            &vulcan_core::load_vault_config(paths).config.tasknotes,
        );
    if crate::routing::defers_refresh(cli) && !routing {
        crate::maybe_auto_refresh_command_cache(paths, cli, use_stderr_color)?;
    }
    if should_process_tasknotes_auto_archive(command) {
        process_due_tasknote_auto_archives(paths, &guard, auto_archive_excluded_task(command))?;
    }

    match command {
        TasksCommand::Log { .. } | TasksCommand::Thread { .. } => {
            crate::commands::task_hub::run(cli, paths, &guard, command)
        }
        TasksCommand::Add {
            text,
            no_nlp,
            status,
            priority,
            due,
            scheduled,
            contexts,
            projects,
            tags,
            template,
            reminders,
            blocked_by,
            fields,
            filename,
            body,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let body = match body.as_deref() {
                Some("-") => {
                    let mut text = String::new();
                    std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
                        .map_err(CliError::operation)?;
                    Some(text)
                }
                other => other.map(ToOwned::to_owned),
            };
            let fields = fields
                .iter()
                .map(|pair| TaskFieldAssignment::parse_cli_pair(pair))
                .collect::<Result<Vec<_>, _>>()
                .map_err(CliError::operation)?;
            let report = run_tasks_add_command(
                paths,
                &guard,
                text,
                *no_nlp,
                status.as_deref(),
                priority.as_deref(),
                due.as_deref(),
                scheduled.as_deref(),
                contexts,
                projects,
                tags,
                template.as_deref(),
                reminders,
                blocked_by,
                fields,
                filename.as_deref(),
                body,
                *dry_run,
            )?;
            if !*dry_run {
                auto_commit
                    .commit(
                        paths,
                        "tasks add",
                        &report.changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
            }
            print_task_add_report(cli.output, &report)
        }
        TasksCommand::Show { task } => {
            let report = run_tasks_show_command(paths, task, &guard)?;
            print_task_show_report(cli.output, &report)
        }
        TasksCommand::Edit { task, no_commit } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let report = run_tasks_edit_command(
                paths,
                &guard,
                task,
                cli.output,
                use_stderr_color,
                cli.verbosity(),
            )?;
            auto_commit
                .commit(
                    paths,
                    "tasks edit",
                    std::slice::from_ref(&report.path),
                    cli.permissions.as_deref(),
                    cli.verbosity(),
                )
                .map_err(CliError::operation)?;
            print_edit_report(cli.output, &report);
            Ok(())
        }
        TasksCommand::Set {
            task,
            fields,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let report = run_tasks_set_command(paths, &guard, task, fields, *dry_run)?;
            if !*dry_run {
                auto_commit
                    .commit(
                        paths,
                        "tasks set",
                        &report.changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
            }
            print_task_mutation_report(cli.output, &report)
        }
        TasksCommand::Reminder { command } => {
            let (task, dry_run, no_commit, action) = match command {
                TasksReminderCommand::Add {
                    task,
                    dry_run,
                    no_commit,
                    ..
                } => (task, *dry_run, *no_commit, "tasks reminder add"),
                TasksReminderCommand::Remove {
                    task,
                    dry_run,
                    no_commit,
                    ..
                } => (task, *dry_run, *no_commit, "tasks reminder remove"),
            };
            let auto_commit = AutoCommitPolicy::for_mutation(paths, no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let report = match command {
                TasksReminderCommand::Add {
                    spec, description, ..
                } => apply_task_reminder_add_with_guard(
                    paths,
                    &TaskReminderAddRequest {
                        task: task.clone(),
                        spec: spec.clone(),
                        description: description.clone(),
                        dry_run,
                    },
                    Some(&guard),
                ),
                TasksReminderCommand::Remove { id, .. } => apply_task_reminder_remove_with_guard(
                    paths,
                    &TaskReminderRemoveRequest {
                        task: task.clone(),
                        id: id.clone(),
                        dry_run,
                    },
                    Some(&guard),
                ),
            }
            .map_err(CliError::operation)?;
            if !report.dry_run && !report.changed_paths.is_empty() {
                refresh_after_write(paths, &report.changed_paths)?;
            }
            if !dry_run {
                auto_commit
                    .commit(
                        paths,
                        action,
                        &report.changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
            }
            print_task_mutation_report(cli.output, &report)
        }
        TasksCommand::Complete {
            task,
            date,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let report =
                run_tasks_complete_command(paths, &guard, task, date.as_deref(), *dry_run)?;
            if !*dry_run {
                auto_commit
                    .commit(
                        paths,
                        "tasks complete",
                        &report.changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
            }
            print_task_mutation_report(cli.output, &report)
        }
        TasksCommand::Archive {
            task,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let report = run_tasks_archive_command(paths, &guard, task, *dry_run)?;
            if !*dry_run {
                auto_commit
                    .commit(
                        paths,
                        "tasks archive",
                        &report.changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
            }
            print_task_mutation_report(cli.output, &report)
        }
        TasksCommand::Convert {
            file,
            line,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let report = run_tasks_convert_command(paths, &guard, file, *line, *dry_run)?;
            if !*dry_run {
                auto_commit
                    .commit(
                        paths,
                        "tasks convert",
                        &report.changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
            }
            print_task_convert_report(cli.output, &report)
        }
        TasksCommand::Create {
            text,
            note,
            due,
            priority,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let report = run_tasks_create_command(
                paths,
                &guard,
                TasksCreateOptions {
                    text,
                    note: note.as_deref(),
                    due: due.as_deref(),
                    priority: priority.as_deref(),
                    dry_run: *dry_run,
                },
            )?;
            if !*dry_run {
                auto_commit
                    .commit(
                        paths,
                        "tasks create",
                        &report.changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
            }
            print_task_create_report(cli.output, &report)
        }
        TasksCommand::Reschedule {
            task,
            due,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let report = run_tasks_reschedule_command(paths, &guard, task, due, *dry_run)?;
            if !*dry_run {
                auto_commit
                    .commit(
                        paths,
                        "tasks reschedule",
                        &report.changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
            }
            print_task_mutation_report(cli.output, &report)
        }
        TasksCommand::Query { query } => {
            let request = vulcan_app::routed::tasks::TasksQueryRequest {
                source: query.clone(),
            };
            let routed = if routing {
                crate::routing::route_tasks_query(cli, paths, &request)?
            } else {
                None
            };
            let result = if let Some(result) = routed {
                result
            } else {
                if routing {
                    crate::maybe_auto_refresh_command_cache(paths, cli, use_stderr_color)?;
                }
                run_tasks_query_command(paths, &guard, query)?
            };
            print_tasks_query_result(cli.output, &result)
        }
        TasksCommand::Eval { file, block } => {
            let report = run_tasks_eval_command(paths, file, *block, &guard)?;
            print_tasks_eval_report(cli.output, &report)
        }
        TasksCommand::List {
            filter,
            source,
            status,
            priority,
            due_before,
            due_after,
            project,
            context,
            group_by,
            sort_by,
            include_archived,
        } => {
            let result = run_tasks_list_command(
                paths,
                &guard,
                TasksListOptions {
                    filter: filter.as_deref(),
                    source: *source,
                    status: status.as_deref(),
                    priority: priority.as_deref(),
                    due_before: due_before.as_deref(),
                    due_after: due_after.as_deref(),
                    project: project.as_deref(),
                    context: context.as_deref(),
                    group_by: group_by.as_deref(),
                    sort_by: sort_by.as_deref(),
                    include_archived: *include_archived,
                },
            )?;
            print_tasks_query_result(cli.output, &result)
        }
        TasksCommand::Next { count, from } => {
            let report = run_tasks_next_command(paths, *count, from.as_deref(), &guard)?;
            print_tasks_next_report(cli.output, &report)
        }
        TasksCommand::Blocked => {
            let report = run_tasks_blocked_command(paths, &guard)?;
            print_tasks_blocked_report(cli.output, &report)
        }
        TasksCommand::Graph => {
            let report = run_tasks_graph_command(paths, &guard)?;
            print_tasks_graph_report(cli.output, &report)
        }
        TasksCommand::Track { command } => match command {
            TasksTrackCommand::Start {
                task,
                description,
                dry_run,
                no_commit,
            } => {
                let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
                warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
                let report = run_tasks_track_start_command(
                    paths,
                    &guard,
                    task,
                    description.as_deref(),
                    *dry_run,
                )?;
                if !*dry_run {
                    auto_commit
                        .commit(
                            paths,
                            "tasks track start",
                            &report.changed_paths,
                            cli.permissions.as_deref(),
                            cli.verbosity(),
                        )
                        .map_err(CliError::operation)?;
                }
                print_task_track_report(cli.output, &report)
            }
            TasksTrackCommand::Stop {
                task,
                dry_run,
                no_commit,
            } => {
                let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
                warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
                let report =
                    run_tasks_track_stop_command(paths, &guard, task.as_deref(), *dry_run)?;
                if !*dry_run {
                    auto_commit
                        .commit(
                            paths,
                            "tasks track stop",
                            &report.changed_paths,
                            cli.permissions.as_deref(),
                            cli.verbosity(),
                        )
                        .map_err(CliError::operation)?;
                }
                print_task_track_report(cli.output, &report)
            }
            TasksTrackCommand::Status => {
                let report = run_tasks_track_status_command(paths, &guard)?;
                print_task_track_status_report(cli.output, &report)
            }
            TasksTrackCommand::Log { task } => {
                let report = run_tasks_track_log_command(paths, &guard, task)?;
                print_task_track_log_report(cli.output, &report)
            }
            TasksTrackCommand::Summary { period } => {
                let report = run_tasks_track_summary_command(paths, &guard, *period)?;
                print_task_track_summary_report(cli.output, &report)
            }
        },
        TasksCommand::Pomodoro { command } => match command {
            TasksPomodoroCommand::Start {
                task,
                dry_run,
                no_commit,
            } => {
                let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
                warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
                let report = run_tasks_pomodoro_start_command(paths, &guard, task, *dry_run)?;
                if !*dry_run {
                    auto_commit
                        .commit(
                            paths,
                            "tasks pomodoro start",
                            &report.changed_paths,
                            cli.permissions.as_deref(),
                            cli.verbosity(),
                        )
                        .map_err(CliError::operation)?;
                }
                print_task_pomodoro_report(cli.output, &report)
            }
            TasksPomodoroCommand::Stop {
                task,
                dry_run,
                no_commit,
            } => {
                let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
                warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
                let report =
                    run_tasks_pomodoro_stop_command(paths, &guard, task.as_deref(), *dry_run)?;
                if !*dry_run {
                    auto_commit
                        .commit(
                            paths,
                            "tasks pomodoro stop",
                            &report.changed_paths,
                            cli.permissions.as_deref(),
                            cli.verbosity(),
                        )
                        .map_err(CliError::operation)?;
                }
                print_task_pomodoro_report(cli.output, &report)
            }
            TasksPomodoroCommand::Status => {
                let report = run_tasks_pomodoro_status_command(paths, &guard)?;
                print_task_pomodoro_status_report(cli.output, &report)
            }
        },
        TasksCommand::Reminders { upcoming } => {
            let report = run_tasks_reminders_command(paths, &guard, upcoming)?;
            print_task_reminders_report(cli.output, &report)
        }
        TasksCommand::ExportIcs {
            from,
            to,
            path,
            calendar_name,
        } => {
            let export = build_task_ics_export_with_guard(
                paths,
                &TaskIcsRequest {
                    from: from.clone(),
                    to: to.clone(),
                    calendar_name: calendar_name.clone(),
                },
                Some(&guard),
            )
            .map_err(CliError::operation)?;
            if let Some(path) = path {
                if let Some(parent) = path
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                {
                    std::fs::create_dir_all(parent).map_err(CliError::operation)?;
                }
                vulcan_core::paths::write_file_atomic(path, &export.content)
                    .map_err(CliError::operation)?;
            }
            print_task_ics_export(cli.output, &export, path.as_deref())
        }
        TasksCommand::Due { within } => {
            let report = run_tasks_due_command(paths, &guard, within)?;
            print_task_due_report(cli.output, &report)
        }
        TasksCommand::View { command } => match command {
            TasksViewCommand::Show { name, export } => {
                let report = run_tasks_view_command(paths, &guard, name)?;
                let export = resolve_cli_export(export)?;
                print_bases_report(
                    cli.output,
                    &report,
                    list_controls,
                    stdout_is_tty,
                    use_stdout_color,
                    export.as_ref(),
                )
            }
            TasksViewCommand::List => {
                let report = run_tasks_view_list_command(paths, &guard)?;
                print_tasknotes_view_list_report(cli.output, &report)
            }
        },
    }
}

pub(crate) fn run_tasks_query_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    source: &str,
) -> Result<TasksQueryResult, CliError> {
    build_tasks_query_result_with_guard(paths, source, guard).map_err(CliError::operation)
}

fn run_tasks_view_list_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
) -> Result<TaskNotesViewListReport, CliError> {
    build_tasks_view_list_report_with_guard(paths, guard).map_err(CliError::operation)
}

fn run_tasks_view_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    name: &str,
) -> Result<BasesEvalReport, CliError> {
    build_tasks_view_report_with_guard(paths, name, guard).map_err(CliError::operation)
}

#[allow(
    clippy::fn_params_excessive_bools,
    clippy::too_many_arguments,
    clippy::too_many_lines
)]
fn run_tasks_add_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    text: &str,
    no_nlp: bool,
    status: Option<&str>,
    priority: Option<&str>,
    due: Option<&str>,
    scheduled: Option<&str>,
    contexts: &[String],
    projects: &[String],
    tags: &[String],
    template: Option<&str>,
    reminders: &[String],
    blocked_by: &[String],
    fields: Vec<TaskFieldAssignment>,
    filename: Option<&str>,
    body: Option<String>,
    dry_run: bool,
) -> Result<TaskAddReport, CliError> {
    let report = apply_task_add_with_guard(
        paths,
        &AppTaskAddRequest {
            text: text.to_string(),
            no_nlp,
            status: status.map(ToOwned::to_owned),
            priority: priority.map(ToOwned::to_owned),
            due: due.map(ToOwned::to_owned),
            scheduled: scheduled.map(ToOwned::to_owned),
            contexts: contexts.to_vec(),
            projects: projects.to_vec(),
            tags: tags.to_vec(),
            template: template.map(ToOwned::to_owned),
            reminders: reminders.to_vec(),
            blocked_by: blocked_by.to_vec(),
            fields,
            file: filename.map(ToOwned::to_owned),
            body,
            dry_run,
        },
        Some(guard),
    )
    .map_err(CliError::operation)?;
    if !report.dry_run && !report.changed_paths.is_empty() {
        refresh_after_write(paths, &report.changed_paths)?;
    }
    Ok(report)
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct TasksCreateOptions<'a> {
    pub(crate) text: &'a str,
    pub(crate) note: Option<&'a str>,
    pub(crate) due: Option<&'a str>,
    pub(crate) priority: Option<&'a str>,
    pub(crate) dry_run: bool,
}

pub(crate) fn run_tasks_create_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    options: TasksCreateOptions<'_>,
) -> Result<TaskCreateReport, CliError> {
    let TasksCreateOptions {
        text,
        note,
        due,
        priority,
        dry_run,
    } = options;
    let report = apply_task_create_with_guard(
        paths,
        &AppTaskCreateRequest {
            text: text.to_string(),
            note: note.map(ToOwned::to_owned),
            due: due.map(ToOwned::to_owned),
            priority: priority.map(ToOwned::to_owned),
            dry_run,
        },
        Some(guard),
    )
    .map_err(CliError::operation)?;
    if !report.dry_run && !report.changed_paths.is_empty() {
        refresh_after_write(paths, &report.changed_paths)?;
    }
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_tasks_reschedule_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    task: &str,
    due: &str,
    dry_run: bool,
) -> Result<TaskMutationReport, CliError> {
    let report = apply_task_reschedule_with_guard(
        paths,
        &AppTaskRescheduleRequest {
            task: task.to_string(),
            due: due.to_string(),
            dry_run,
        },
        Some(guard),
    )
    .map_err(CliError::operation)?;
    if !report.dry_run && !report.changed_paths.is_empty() {
        refresh_after_write(paths, &report.changed_paths)?;
    }
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn run_tasks_convert_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    file: &str,
    line: Option<i64>,
    dry_run: bool,
) -> Result<TaskConvertReport, CliError> {
    let report = apply_task_convert_with_guard(
        paths,
        &AppTaskConvertRequest {
            file: file.to_string(),
            line,
            dry_run,
        },
        Some(guard),
    )
    .map_err(CliError::operation)?;
    if !report.dry_run && !report.changed_paths.is_empty() {
        refresh_after_write(paths, &report.changed_paths)?;
    }
    Ok(report)
}

fn run_tasks_show_command(
    paths: &VaultPaths,
    task: &str,
    guard: &ProfilePermissionGuard,
) -> Result<TaskShowReport, CliError> {
    build_task_show_report_with_guard(paths, task, guard).map_err(CliError::operation)
}

#[allow(clippy::too_many_arguments)]
fn run_tasks_track_start_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    task: &str,
    description: Option<&str>,
    dry_run: bool,
) -> Result<TaskTrackReport, CliError> {
    let report = apply_task_track_start_with_guard(
        paths,
        &AppTaskTrackStartRequest {
            task: task.to_string(),
            description: description.map(ToOwned::to_owned),
            dry_run,
        },
        Some(guard),
    )
    .map_err(CliError::operation)?;
    if !report.dry_run && !report.changed_paths.is_empty() {
        refresh_after_write(paths, &report.changed_paths)?;
    }
    Ok(report)
}

fn run_tasks_track_stop_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    task: Option<&str>,
    dry_run: bool,
) -> Result<TaskTrackReport, CliError> {
    let report = apply_task_track_stop_with_guard(
        paths,
        &AppTaskTrackStopRequest {
            task: task.map(ToOwned::to_owned),
            dry_run,
        },
        Some(guard),
    )
    .map_err(CliError::operation)?;
    if !report.dry_run && !report.changed_paths.is_empty() {
        refresh_after_write(paths, &report.changed_paths)?;
    }
    Ok(report)
}

fn run_tasks_track_status_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
) -> Result<TaskTrackStatusReport, CliError> {
    build_task_track_status_report_with_guard(paths, Some(guard)).map_err(CliError::operation)
}

fn run_tasks_track_log_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    task: &str,
) -> Result<TaskTrackLogReport, CliError> {
    build_task_track_log_report_with_guard(paths, task, guard).map_err(CliError::operation)
}

fn run_tasks_track_summary_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    period: TasksTrackSummaryPeriodArg,
) -> Result<TaskTrackSummaryReport, CliError> {
    let period = match period {
        TasksTrackSummaryPeriodArg::Day => AppTaskTrackSummaryPeriod::Day,
        TasksTrackSummaryPeriodArg::Week => AppTaskTrackSummaryPeriod::Week,
        TasksTrackSummaryPeriodArg::Month => AppTaskTrackSummaryPeriod::Month,
        TasksTrackSummaryPeriodArg::All => AppTaskTrackSummaryPeriod::All,
    };
    build_task_track_summary_report_with_guard(paths, period, Some(guard))
        .map_err(CliError::operation)
}

fn run_tasks_pomodoro_start_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    task: &str,
    dry_run: bool,
) -> Result<TaskPomodoroReport, CliError> {
    let report = apply_task_pomodoro_start_with_guard(
        paths,
        &AppTaskPomodoroStartRequest {
            task: task.to_string(),
            dry_run,
        },
        Some(guard),
    )
    .map_err(CliError::operation)?;
    if !report.dry_run && !report.changed_paths.is_empty() {
        refresh_after_write(paths, &report.changed_paths)?;
    }
    Ok(report)
}

fn run_tasks_pomodoro_stop_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    task: Option<&str>,
    dry_run: bool,
) -> Result<TaskPomodoroReport, CliError> {
    let report = apply_task_pomodoro_stop_with_guard(
        paths,
        &AppTaskPomodoroStopRequest {
            task: task.map(ToOwned::to_owned),
            dry_run,
        },
        Some(guard),
    )
    .map_err(CliError::operation)?;
    if !report.dry_run && !report.changed_paths.is_empty() {
        refresh_after_write(paths, &report.changed_paths)?;
    }
    Ok(report)
}

fn run_tasks_pomodoro_status_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
) -> Result<TaskPomodoroStatusReport, CliError> {
    let report = build_task_pomodoro_status_report_with_guard(paths, Some(guard))
        .map_err(CliError::operation)?;
    if !report.changed_paths.is_empty() {
        refresh_after_write(paths, &report.changed_paths)?;
    }
    Ok(report)
}

fn run_tasks_due_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    within: &str,
) -> Result<TaskDueReport, CliError> {
    build_task_due_report_with_guard(paths, within, Some(guard)).map_err(CliError::operation)
}

fn run_tasks_reminders_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    upcoming: &str,
) -> Result<TaskRemindersReport, CliError> {
    build_task_reminders_report_with_guard(paths, upcoming, Some(guard))
        .map_err(CliError::operation)
}

fn run_tasks_edit_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    task: &str,
    output: OutputFormat,
    use_stderr_color: bool,
    verbosity: Verbosity,
) -> Result<EditReport, CliError> {
    let path = vulcan_app::tasks::prepare_task_editor_path(paths, task, guard)
        .map_err(CliError::operation)?;
    let absolute_path = paths.vault_root().join(&path);
    open_in_editor(&absolute_path).map_err(CliError::operation)?;
    run_incremental_scan(paths, output, use_stderr_color, verbosity)?;

    Ok(EditReport {
        path,
        created: false,
        rescanned: true,
    })
}

#[allow(clippy::too_many_arguments)]
fn run_tasks_set_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    task: &str,
    fields: &[String],
    dry_run: bool,
) -> Result<TaskMutationReport, CliError> {
    if !fields.len().is_multiple_of(2) {
        return Err(CliError::operation(format!(
            "`tasks set` takes PROPERTY VALUE pairs; `{}` has no value",
            fields.last().map_or("", String::as_str)
        )));
    }
    let fields = fields
        .chunks(2)
        .map(|pair| TaskFieldAssignment::from_cli(&pair[0], &pair[1]))
        .collect();
    let report = apply_task_set_with_guard(
        paths,
        &AppTaskSetRequest {
            task: task.to_string(),
            fields,
            expected_hash: None,
            dry_run,
        },
        Some(guard),
    )
    .map_err(CliError::operation)?;
    if !report.dry_run && !report.changed_paths.is_empty() {
        refresh_after_write(paths, &report.changed_paths)?;
    }
    Ok(report)
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(crate) fn run_tasks_complete_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    task: &str,
    date: Option<&str>,
    dry_run: bool,
) -> Result<TaskMutationReport, CliError> {
    let report = apply_task_complete_with_guard(
        paths,
        &AppTaskCompleteRequest {
            task: task.to_string(),
            date: date.map(ToOwned::to_owned),
            dry_run,
        },
        Some(guard),
    )
    .map_err(CliError::operation)?;
    if !report.dry_run && !report.changed_paths.is_empty() {
        refresh_after_write(paths, &report.changed_paths)?;
    }
    Ok(report)
}

pub(crate) fn process_due_tasknote_auto_archives(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    exclude_task: Option<&str>,
) -> Result<Vec<String>, CliError> {
    let changed_paths = app_process_due_tasknote_auto_archives(paths, exclude_task, Some(guard))
        .map_err(CliError::operation)?;
    if !changed_paths.is_empty() {
        refresh_after_write(paths, &changed_paths)?;
    }
    Ok(changed_paths)
}

fn run_tasks_archive_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    task: &str,
    dry_run: bool,
) -> Result<TaskMutationReport, CliError> {
    let report = apply_task_archive_with_guard(
        paths,
        &AppTaskArchiveRequest {
            task: task.to_string(),
            dry_run,
        },
        Some(guard),
    )
    .map_err(CliError::operation)?;
    if !report.dry_run && !report.changed_paths.is_empty() {
        refresh_after_write(paths, &report.changed_paths)?;
    }
    Ok(report)
}

fn run_tasks_eval_command(
    paths: &VaultPaths,
    file: &str,
    block: Option<usize>,
    guard: &ProfilePermissionGuard,
) -> Result<TasksEvalReport, CliError> {
    build_tasks_eval_report_with_guard(
        paths,
        &TaskEvalRequest {
            file: file.to_string(),
            block,
        },
        guard,
    )
    .map_err(CliError::operation)
}

pub(crate) fn run_tasks_list_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    options: TasksListOptions<'_>,
) -> Result<TasksQueryResult, CliError> {
    build_tasks_list_report_with_guard(
        paths,
        &TaskListRequest {
            filter: options.filter.map(ToOwned::to_owned),
            source: options.source.map(Into::into),
            status: options.status.map(ToOwned::to_owned),
            priority: options.priority.map(ToOwned::to_owned),
            due_before: options.due_before.map(ToOwned::to_owned),
            due_after: options.due_after.map(ToOwned::to_owned),
            project: options.project.map(ToOwned::to_owned),
            context: options.context.map(ToOwned::to_owned),
            group_by: options.group_by.map(ToOwned::to_owned),
            sort_by: options.sort_by.map(ToOwned::to_owned),
            include_archived: options.include_archived,
        },
        guard,
    )
    .map_err(CliError::operation)
}

fn run_tasks_next_command(
    paths: &VaultPaths,
    count: usize,
    from: Option<&str>,
    guard: &ProfilePermissionGuard,
) -> Result<TasksNextReport, CliError> {
    build_tasks_next_report_with_guard(paths, count, from, guard).map_err(CliError::operation)
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct TasksListOptions<'a> {
    pub(crate) filter: Option<&'a str>,
    pub(crate) source: Option<TasksListSourceArg>,
    pub(crate) status: Option<&'a str>,
    pub(crate) priority: Option<&'a str>,
    pub(crate) due_before: Option<&'a str>,
    pub(crate) due_after: Option<&'a str>,
    pub(crate) project: Option<&'a str>,
    pub(crate) context: Option<&'a str>,
    pub(crate) group_by: Option<&'a str>,
    pub(crate) sort_by: Option<&'a str>,
    pub(crate) include_archived: bool,
}

impl From<TasksListSourceArg> for TasksDefaultSource {
    fn from(value: TasksListSourceArg) -> Self {
        match value {
            TasksListSourceArg::Tasknotes => Self::Tasknotes,
            TasksListSourceArg::Inline => Self::Inline,
            TasksListSourceArg::All => Self::All,
        }
    }
}

fn run_tasks_blocked_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
) -> Result<TasksBlockedReport, CliError> {
    build_tasks_blocked_report_with_guard(paths, guard).map_err(CliError::operation)
}

fn run_tasks_graph_command(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
) -> Result<TasksGraphReport, CliError> {
    build_tasks_graph_report_with_guard(paths, guard).map_err(CliError::operation)
}

fn print_tasks_query_result(
    output: OutputFormat,
    result: &TasksQueryResult,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            print_tasks_query_result_human(result)?;
            Ok(())
        }
        OutputFormat::Json => print_json(result),
    }
}

fn print_task_show_report(output: OutputFormat, report: &TaskShowReport) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            println!("{}", report.path);
            println!("Title: {}", report.title);
            println!(
                "Status: {} ({}){}",
                report.status,
                report.status_type,
                if report.archived { ", archived" } else { "" }
            );
            println!("Priority: {}", report.priority);
            if let Some(due) = &report.due {
                println!("Due: {due}");
            }
            if let Some(scheduled) = &report.scheduled {
                println!("Scheduled: {scheduled}");
            }
            if let Some(completed_date) = &report.completed_date {
                println!("Completed: {completed_date}");
            }
            if !report.contexts.is_empty() {
                println!("Contexts: {}", report.contexts.join(", "));
            }
            if !report.projects.is_empty() {
                println!("Projects: {}", report.projects.join(", "));
            }
            if !report.tags.is_empty() {
                println!("Tags: {}", report.tags.join(", "));
            }
            if report.total_time_minutes > 0 || report.active_time_minutes > 0 {
                println!("Tracked: {}m", report.total_time_minutes);
            }
            if report.active_time_minutes > 0 {
                println!("Active session: {}m", report.active_time_minutes);
            }
            if let Some(estimate_remaining_minutes) = report.estimate_remaining_minutes {
                println!("Estimate remaining: {estimate_remaining_minutes}m");
            }
            if let Some(efficiency_ratio) = report.efficiency_ratio {
                println!("Efficiency ratio: {efficiency_ratio}%");
            }
            if !report.body.trim().is_empty() {
                println!();
                println!("{}", report.body.trim_end());
            }
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_task_track_report(output: OutputFormat, report: &TaskTrackReport) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            let suffix = if report.dry_run { " (dry-run)" } else { "" };
            println!("{}{}", report.path, suffix);
            println!("Action: {}", report.action);
            println!("Title: {}", report.title);
            println!("Started: {}", report.session.start_time);
            if let Some(end_time) = &report.session.end_time {
                println!("Ended: {end_time}");
            }
            if let Some(description) = &report.session.description {
                println!("Description: {description}");
            }
            println!("Duration: {}m", report.session.duration_minutes);
            println!("Tracked total: {}m", report.total_time_minutes);
            if report.active_time_minutes > 0 {
                println!("Active now: {}m", report.active_time_minutes);
            }
            if let Some(estimate_remaining_minutes) = report.estimate_remaining_minutes {
                println!("Estimate remaining: {estimate_remaining_minutes}m");
            }
            if let Some(efficiency_ratio) = report.efficiency_ratio {
                println!("Efficiency ratio: {efficiency_ratio}%");
            }
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_task_track_status_report(
    output: OutputFormat,
    report: &TaskTrackStatusReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.active_sessions.is_empty() {
                println!("No active TaskNotes time tracking sessions.");
                return Ok(());
            }
            for session in &report.active_sessions {
                println!("{}", session.path);
                println!(
                    "- {} [{} / {}] {}m",
                    session.title,
                    session.status,
                    session.priority,
                    session.session.duration_minutes
                );
            }
            println!(
                "{} active session(s), {} total minute(s)",
                report.total_active_sessions, report.total_elapsed_minutes
            );
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_task_track_log_report(
    output: OutputFormat,
    report: &TaskTrackLogReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            println!("{}", report.path);
            println!("Title: {}", report.title);
            println!("Tracked total: {}m", report.total_time_minutes);
            if report.entries.is_empty() {
                println!("No time entries.");
                return Ok(());
            }
            for entry in &report.entries {
                let end_time = entry.end_time.as_deref().unwrap_or("active");
                println!(
                    "- {} -> {} ({}m)",
                    entry.start_time, end_time, entry.duration_minutes
                );
            }
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_task_track_summary_report(
    output: OutputFormat,
    report: &TaskTrackSummaryReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            println!(
                "{} {} -> {}",
                report.period.to_ascii_uppercase(),
                report.from,
                report.to
            );
            println!(
                "Tracked: {}m ({:.1}h) across {} task(s)",
                report.total_minutes, report.total_hours, report.tasks_with_time
            );
            if !report.top_tasks.is_empty() {
                println!("Top tasks:");
                for task in &report.top_tasks {
                    println!("- {} ({}m)", task.path, task.minutes);
                }
            }
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_task_pomodoro_report(
    output: OutputFormat,
    report: &TaskPomodoroReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            let suffix = if report.dry_run { " (dry-run)" } else { "" };
            println!("{}{}", report.storage_note_path, suffix);
            println!("Action: {}", report.action);
            if let Some(task_path) = &report.task_path {
                println!("Task: {task_path}");
            }
            if let Some(title) = &report.title {
                println!("Title: {title}");
            }
            println!("Started: {}", report.session.start_time);
            if let Some(end_time) = &report.session.end_time {
                println!("Ended: {end_time}");
            }
            println!(
                "Planned duration: {}m",
                report.session.planned_duration_minutes
            );
            if report.session.active {
                println!("Remaining: {}s", report.session.remaining_seconds);
            }
            println!(
                "Completed work sessions: {}",
                report.completed_work_sessions
            );
            println!(
                "Suggested break: {} ({}m)",
                report.suggested_break_type, report.suggested_break_minutes
            );
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_task_pomodoro_status_report(
    output: OutputFormat,
    report: &TaskPomodoroStatusReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if let Some(active) = &report.active {
                println!("{}", active.storage_note_path);
                if let Some(task_path) = &active.task_path {
                    println!("Task: {task_path}");
                }
                if let Some(title) = &active.title {
                    println!("Title: {title}");
                }
                println!(
                    "Running: {} ({}s remaining)",
                    active.session.session_type, active.session.remaining_seconds
                );
                println!(
                    "Planned duration: {}m",
                    active.session.planned_duration_minutes
                );
            } else {
                println!("No active TaskNotes pomodoro session.");
            }
            println!(
                "Completed work sessions: {}",
                report.completed_work_sessions
            );
            println!(
                "Suggested break: {} ({}m)",
                report.suggested_break_type, report.suggested_break_minutes
            );
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_task_due_report(output: OutputFormat, report: &TaskDueReport) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.tasks.is_empty() {
                println!("No TaskNotes tasks due within {}.", report.within);
                return Ok(());
            }
            for task in &report.tasks {
                let overdue = if task.overdue { " overdue" } else { "" };
                println!("{} {}{}", task.due, task.path, overdue);
            }
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_task_reminders_report(
    output: OutputFormat,
    report: &TaskRemindersReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.reminders.is_empty() {
                println!("No reminders due within {}.", report.upcoming);
                return Ok(());
            }
            for reminder in &report.reminders {
                let overdue = if reminder.overdue { " (overdue)" } else { "" };
                // TaskNotes reminders are named by note and reminder id;
                // inline reminders by their `path:line` task reference.
                let target = if reminder.source == "tasknote" {
                    format!("{}#{}", reminder.path, reminder.reminder_id)
                } else {
                    reminder.task.clone()
                };
                println!(
                    "{} {} {}{}",
                    reminder.notify_at, target, reminder.title, overdue
                );
            }
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_task_add_report(output: OutputFormat, report: &TaskAddReport) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            let suffix = if report.dry_run { " (dry-run)" } else { "" };
            println!("{}{}", report.path, suffix);
            println!("Title: {}", report.title);
            println!("Status: {}", report.status);
            println!("Priority: {}", report.priority);
            if let Some(due) = &report.due {
                println!("Due: {due}");
            }
            if let Some(scheduled) = &report.scheduled {
                println!("Scheduled: {scheduled}");
            }
            if !report.contexts.is_empty() {
                println!("Contexts: {}", report.contexts.join(", "));
            }
            if !report.projects.is_empty() {
                println!("Projects: {}", report.projects.join(", "));
            }
            if !report.tags.is_empty() {
                println!("Tags: {}", report.tags.join(", "));
            }
            if let Some(time_estimate) = report.time_estimate {
                println!("Estimate: {time_estimate}m");
            }
            if let Some(recurrence) = &report.recurrence {
                println!("Recurrence: {recurrence}");
            }
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_task_create_report(
    output: OutputFormat,
    report: &TaskCreateReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            let suffix = if report.dry_run { " (dry-run)" } else { "" };
            println!("{}{}", report.task, suffix);
            if report.created_note {
                println!("Created note: {}", report.path);
            }
            println!("{}", report.line);
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_task_convert_report(
    output: OutputFormat,
    report: &TaskConvertReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            let suffix = if report.dry_run { " (dry-run)" } else { "" };
            if report.source_path == report.target_path {
                println!("{}{}", report.target_path, suffix);
            } else {
                println!("{} -> {}{}", report.source_path, report.target_path, suffix);
            }
            println!("Mode: {}", report.mode);
            println!("Title: {}", report.title);
            if let Some(line_number) = report.line_number {
                println!("Line: {line_number}");
            }
            if report.source_changes.is_empty() && report.task_changes.is_empty() {
                println!("No changes.");
            } else {
                for change in &report.source_changes {
                    println!("- {} -> {}", change.before, change.after);
                }
                for change in &report.task_changes {
                    println!("- {} -> {}", change.before, change.after);
                }
            }
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_task_mutation_report(
    output: OutputFormat,
    report: &TaskMutationReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            let suffix = if report.dry_run { " (dry-run)" } else { "" };
            println!("{}{}", report.path, suffix);
            if let (Some(from), Some(to)) = (&report.moved_from, &report.moved_to) {
                println!("Moved: {from} -> {to}");
            }
            if report.changes.is_empty() {
                println!("No changes.");
            } else {
                for change in &report.changes {
                    println!("- {} -> {}", change.before, change.after);
                }
            }
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_tasknotes_view_list_report(
    output: OutputFormat,
    report: &TaskNotesViewListReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.views.is_empty() {
                println!("No TaskNotes views.");
                return Ok(());
            }

            let mut current_file: Option<&str> = None;
            for view in &report.views {
                if current_file != Some(view.file.as_str()) {
                    if current_file.is_some() {
                        println!();
                    }
                    current_file = Some(view.file.as_str());
                    println!("{}", view.file);
                }
                let name = view.view_name.as_deref().unwrap_or("<unnamed>");
                let support = if view.supported { "" } else { " [deferred]" };
                println!("- {name} ({}){support}", view.view_type);
            }
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_tasks_eval_report(output: OutputFormat, report: &TasksEvalReport) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.blocks.is_empty() {
                println!("No Tasks blocks in {}", report.file);
                return Ok(());
            }

            println!("Tasks blocks for {}", report.file);
            for (index, block) in report.blocks.iter().enumerate() {
                if index > 0 {
                    println!();
                }
                println!("Block {} (line {})", block.block_index, block.line_number);
                if let Some(error) = &block.error {
                    println!("error: {error}");
                    continue;
                }
                if let Some(result) = &block.result {
                    print_tasks_query_result_human(result)?;
                }
            }
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_tasks_next_report(output: OutputFormat, report: &TasksNextReport) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.occurrences.is_empty() {
                println!("No recurring task instances.");
                return Ok(());
            }

            let mut current_date: Option<&str> = None;
            let mut current_path: Option<&str> = None;
            for occurrence in &report.occurrences {
                if current_date != Some(occurrence.date.as_str()) {
                    if current_date.is_some() {
                        println!();
                    }
                    current_date = Some(occurrence.date.as_str());
                    current_path = None;
                    println!("{}", occurrence.date);
                }

                let path = occurrence
                    .task
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("<unknown>");
                if current_path != Some(path) {
                    current_path = Some(path);
                    println!("{path}");
                }

                let status = occurrence
                    .task
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or(" ");
                let text = occurrence
                    .task
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                println!("- [{status}] {text}");
            }

            println!("{} occurrence(s)", report.result_count);
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_tasks_blocked_report(
    output: OutputFormat,
    report: &TasksBlockedReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.tasks.is_empty() {
                println!("No blocked tasks.");
                return Ok(());
            }

            for blocked in &report.tasks {
                let status = blocked
                    .task
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or(" ");
                let path = blocked
                    .task
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("<unknown>");
                let text = blocked
                    .task
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                println!("{path}");
                println!("- [{status}] {text}");
                for blocker in &blocked.blockers {
                    let relation = blocker.relation_type.as_deref().unwrap_or("FINISHTOSTART");
                    let gap = blocker
                        .gap
                        .as_deref()
                        .map_or_default(|value| format!(", gap {value}"));
                    if blocker.resolved {
                        println!(
                            "  blocked by {} ({}, line {}) [{relation}{gap}; {}]",
                            blocker.blocker_id,
                            blocker.blocker_path.as_deref().unwrap_or("<unknown>"),
                            blocker.blocker_line.unwrap_or_default(),
                            if blocker.blocker_completed == Some(true) {
                                "done"
                            } else {
                                "open"
                            }
                        );
                    } else {
                        println!(
                            "  blocked by {} [{relation}{gap}; unresolved]",
                            blocker.blocker_id
                        );
                    }
                }
            }
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_tasks_graph_report(
    output: OutputFormat,
    report: &TasksGraphReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            println!("Tasks: {}", report.nodes.len());
            println!("Dependencies: {}", report.edges.len());
            if report.edges.is_empty() {
                return Ok(());
            }
            for edge in &report.edges {
                let relation = edge.relation_type.as_deref().unwrap_or("FINISHTOSTART");
                let gap = edge
                    .gap
                    .as_deref()
                    .map_or_default(|value| format!(", gap {value}"));
                if edge.resolved {
                    println!(
                        "- {} -> {} ({}, line {}) [{relation}{gap}]",
                        edge.blocked_key,
                        edge.blocker_id,
                        edge.blocker_path.as_deref().unwrap_or("<unknown>"),
                        edge.blocker_line.unwrap_or_default()
                    );
                } else {
                    println!(
                        "- {} -> {} [{relation}{gap}; unresolved]",
                        edge.blocked_key, edge.blocker_id
                    );
                }
            }
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_tasks_query_result_human(result: &TasksQueryResult) -> Result<(), CliError> {
    if let Some(plan) = &result.plan {
        println!(
            "Plan:\n{}",
            serde_json::to_string_pretty(plan).map_err(CliError::operation)?
        );
        if result.tasks.is_empty() {
            return Ok(());
        }
        println!();
    } else if result.tasks.is_empty() {
        println!("No tasks matched.");
        return Ok(());
    }

    if result.groups.is_empty() {
        print_tasks_by_file_human(&result.tasks);
    } else {
        for (index, group) in result.groups.iter().enumerate() {
            if index > 0 {
                println!();
            }
            println!("{}", render_human_value(&group.key));
            print_tasks_by_file_human(&group.tasks);
        }
    }
    println!("{} task(s)", result.result_count);
    Ok(())
}

fn print_tasks_by_file_human(tasks: &[Value]) {
    let mut current_file: Option<&str> = None;
    for task in tasks {
        let path = task
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("<unknown>");
        if current_file != Some(path) {
            current_file = Some(path);
            println!("{path}");
        }

        let status = task.get("status").and_then(Value::as_str).unwrap_or(" ");
        let text = task.get("text").and_then(Value::as_str).unwrap_or_default();
        println!("- [{status}] {text}");
    }
}

fn should_process_tasknotes_auto_archive(command: &TasksCommand) -> bool {
    match command {
        TasksCommand::Add { dry_run, .. }
        | TasksCommand::Set { dry_run, .. }
        | TasksCommand::Complete { dry_run, .. }
        | TasksCommand::Archive { dry_run, .. }
        | TasksCommand::Convert { dry_run, .. }
        | TasksCommand::Create { dry_run, .. }
        | TasksCommand::Reschedule { dry_run, .. }
        | TasksCommand::Log { dry_run, .. } => !*dry_run,
        TasksCommand::Reminder { command } => match command {
            TasksReminderCommand::Add { dry_run, .. }
            | TasksReminderCommand::Remove { dry_run, .. } => !*dry_run,
        },
        TasksCommand::Track { command } => match command {
            TasksTrackCommand::Start { dry_run, .. } | TasksTrackCommand::Stop { dry_run, .. } => {
                !*dry_run
            }
            TasksTrackCommand::Status
            | TasksTrackCommand::Log { .. }
            | TasksTrackCommand::Summary { .. } => true,
        },
        TasksCommand::Pomodoro { command } => match command {
            TasksPomodoroCommand::Start { dry_run, .. }
            | TasksPomodoroCommand::Stop { dry_run, .. } => !*dry_run,
            TasksPomodoroCommand::Status => true,
        },
        TasksCommand::Show { .. }
        | TasksCommand::Edit { .. }
        | TasksCommand::Query { .. }
        | TasksCommand::Eval { .. }
        | TasksCommand::List { .. }
        | TasksCommand::Next { .. }
        | TasksCommand::Blocked
        | TasksCommand::Graph
        | TasksCommand::Reminders { .. }
        | TasksCommand::ExportIcs { .. }
        | TasksCommand::Due { .. }
        | TasksCommand::View { .. }
        | TasksCommand::Thread { .. } => true,
    }
}

fn auto_archive_excluded_task(command: &TasksCommand) -> Option<&str> {
    match command {
        TasksCommand::Show { task }
        | TasksCommand::Edit { task, .. }
        | TasksCommand::Archive { task, .. }
        | TasksCommand::Set { task, .. }
        | TasksCommand::Complete { task, .. }
        | TasksCommand::Reschedule { task, .. }
        | TasksCommand::Log { task, .. }
        | TasksCommand::Thread { task, .. } => Some(task.as_str()),
        TasksCommand::Reminder { command } => match command {
            TasksReminderCommand::Add { task, .. } | TasksReminderCommand::Remove { task, .. } => {
                Some(task.as_str())
            }
        },
        TasksCommand::Track { command } => match command {
            TasksTrackCommand::Start { task, .. }
            | TasksTrackCommand::Log { task }
            | TasksTrackCommand::Stop {
                task: Some(task), ..
            } => Some(task.as_str()),
            TasksTrackCommand::Status
            | TasksTrackCommand::Summary { .. }
            | TasksTrackCommand::Stop { task: None, .. } => None,
        },
        TasksCommand::Pomodoro { command } => match command {
            TasksPomodoroCommand::Start { task, .. }
            | TasksPomodoroCommand::Stop {
                task: Some(task), ..
            } => Some(task.as_str()),
            TasksPomodoroCommand::Status | TasksPomodoroCommand::Stop { task: None, .. } => None,
        },
        TasksCommand::Add { .. }
        | TasksCommand::Convert { .. }
        | TasksCommand::Create { .. }
        | TasksCommand::Query { .. }
        | TasksCommand::Eval { .. }
        | TasksCommand::List { .. }
        | TasksCommand::Next { .. }
        | TasksCommand::Blocked
        | TasksCommand::Graph
        | TasksCommand::Reminders { .. }
        | TasksCommand::ExportIcs { .. }
        | TasksCommand::Due { .. }
        | TasksCommand::View { .. } => None,
    }
}

fn print_task_ics_export(
    output: OutputFormat,
    export: &TaskIcsExport,
    path: Option<&std::path::Path>,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if let Some(path) = path {
                println!(
                    "Wrote {} event(s) with {} alarm(s) from {} task(s) to {}",
                    export.event_count,
                    export.alarm_count,
                    export.task_count,
                    path.display()
                );
                println!("Range: {} to {}", export.from, export.to);
                println!("Calendar: {}", export.calendar_name);
            } else {
                print!("{}", export.content);
            }
            Ok(())
        }
        OutputFormat::Json => {
            let mut value = serde_json::to_value(export).map_err(CliError::operation)?;
            value["path"] = path.map_or(Value::Null, |path| {
                Value::String(path.to_string_lossy().into_owned())
            });
            value["content"] = Value::String(export.content.clone());
            print_json(&value)
        }
    }
}
