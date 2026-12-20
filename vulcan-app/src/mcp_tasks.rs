//! MCP task mutation workflows shared by stdio and hosted transports.

use vulcan_core::Verbosity;
use vulcan_core::{ProfilePermissionGuard, VaultPaths};

use crate::commit::AutoCommitPolicy;
use crate::mcp_access::check_write_path_access;
use crate::mcp_protocol::{
    McpMethodError, McpTaskCompleteArgs, McpTaskCreateArgs, McpTaskCreateKind, McpTaskLogArgs,
    McpTaskReminderAddArgs, McpTaskReminderRemoveArgs, McpTaskRescheduleArgs, McpTaskSetArgs,
};
use crate::scan::refresh_cache_for_paths;
use serde::Serialize;

use crate::tasks::{
    apply_task_add_with_guard, apply_task_complete_with_guard, apply_task_create_with_guard,
    apply_task_log_with_guard, apply_task_reminder_add_with_guard,
    apply_task_reminder_remove_with_guard, apply_task_reschedule_with_guard,
    apply_task_set_with_guard, TaskAddReport, TaskAddRequest, TaskCompleteRequest,
    TaskCreateReport, TaskCreateRequest, TaskFieldAssignment, TaskLogReport, TaskLogRequest,
    TaskMutationReport, TaskReminderAddRequest, TaskReminderRemoveRequest, TaskRescheduleRequest,
    TaskSetRequest,
};

/// What `task_create` made: an inline checkbox line or a `TaskNotes` note.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum McpTaskCreateReport {
    Inline(Box<TaskCreateReport>),
    Tasknote(Box<TaskAddReport>),
}

impl McpTaskCreateReport {
    #[must_use]
    pub fn changed_paths(&self) -> &[String] {
        match self {
            Self::Inline(report) => &report.changed_paths,
            Self::Tasknote(report) => &report.changed_paths,
        }
    }
}

pub fn task_create(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    profile_name: &str,
    args: McpTaskCreateArgs,
) -> Result<McpTaskCreateReport, McpMethodError> {
    let tasknote_only = args.status.is_some()
        || args.scheduled.is_some()
        || !args.contexts.is_empty()
        || !args.projects.is_empty()
        || !args.tags.is_empty()
        || !args.blocked_by.is_empty()
        || !args.fields.is_empty()
        || args.filename.is_some()
        || args.body.is_some()
        || args.from_thread.is_some()
        || args.no_nlp;
    let kind = args.kind.unwrap_or_else(|| {
        let default_source = vulcan_core::load_vault_config(paths)
            .config
            .tasks
            .default_source;
        if args.note.is_none()
            && (tasknote_only
                || default_source == vulcan_core::config::TasksDefaultSource::Tasknotes)
        {
            McpTaskCreateKind::Tasknote
        } else {
            McpTaskCreateKind::Inline
        }
    });
    match kind {
        McpTaskCreateKind::Inline if tasknote_only => Err(McpMethodError::tool(
            "status, scheduled, contexts, projects, tags, blocked_by, fields, filename, body, from_thread, and no_nlp make a TaskNotes task; drop them or use kind `tasknote`",
        )),
        McpTaskCreateKind::Inline => {
            task_create_inline(paths, guard, profile_name, args)
                .map(|report| McpTaskCreateReport::Inline(Box::new(report)))
        }
        McpTaskCreateKind::Tasknote if args.note.is_some() => Err(McpMethodError::tool(
            "`note` is for inline tasks; a TaskNotes task is a note of its own in the tasks folder",
        )),
        McpTaskCreateKind::Tasknote => {
            task_create_tasknote(paths, guard, profile_name, args)
                .map(|report| McpTaskCreateReport::Tasknote(Box::new(report)))
        }
    }
}

/// `task_create` for an inline checkbox task.
pub fn task_create_inline(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    profile_name: &str,
    args: McpTaskCreateArgs,
) -> Result<TaskCreateReport, McpMethodError> {
    let mut request = TaskCreateRequest {
        text: args.text,
        note: args.note,
        due: args.due,
        priority: args.priority,
        dry_run: true,
    };
    if !args.dry_run {
        let planned = apply_task_create_with_guard(paths, &request, Some(guard))
            .map_err(|error| McpMethodError::tool(error.to_string()))?;
        for path in &planned.changed_paths {
            check_write_path_access(guard, path)?;
        }
    }
    request.dry_run = args.dry_run;
    let report = apply_task_create_with_guard(paths, &request, Some(guard))
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    refresh_and_commit(
        paths,
        profile_name,
        "task-create",
        &report.changed_paths,
        args.dry_run,
        args.no_commit,
    )?;
    Ok(report)
}

fn task_create_tasknote(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    profile_name: &str,
    args: McpTaskCreateArgs,
) -> Result<TaskAddReport, McpMethodError> {
    let fields = json_task_fields(&args.fields)?;
    let mut request = TaskAddRequest {
        text: args.text,
        no_nlp: args.no_nlp,
        status: args.status,
        priority: args.priority,
        due: args.due,
        scheduled: args.scheduled,
        contexts: args.contexts,
        projects: args.projects,
        tags: args.tags,
        template: None,
        reminders: Vec::new(),
        blocked_by: args.blocked_by,
        fields,
        file: args.filename,
        body: args.body,
        dry_run: true,
    };
    if !args.dry_run {
        let planned = apply_task_add_with_guard(paths, &request, Some(guard))
            .map_err(|error| McpMethodError::tool(error.to_string()))?;
        for path in &planned.changed_paths {
            check_write_path_access(guard, path)?;
        }
    }
    request.dry_run = args.dry_run;
    let report = apply_task_add_with_guard(paths, &request, Some(guard))
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    refresh_and_commit(
        paths,
        profile_name,
        "task-create",
        &report.changed_paths,
        args.dry_run,
        args.no_commit,
    )?;
    Ok(report)
}

/// `task_set`'s result: the mutation report and the task's content hash
/// after the change, for a following `expected_hash`.
#[derive(Debug, Clone, Serialize)]
pub struct McpTaskSetReport {
    #[serde(flatten)]
    pub report: TaskMutationReport,
    pub content_hash: String,
}

pub fn task_set(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    profile_name: &str,
    args: McpTaskSetArgs,
) -> Result<McpTaskSetReport, McpMethodError> {
    let mut request = TaskSetRequest {
        task: args.task,
        fields: json_task_fields(&args.fields)?,
        expected_hash: args.expected_hash,
        dry_run: true,
    };
    let planned = apply_task_set_with_guard(paths, &request, Some(guard))
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    for path in &planned.changed_paths {
        check_write_path_access(guard, path)?;
    }
    let report = if args.dry_run {
        planned
    } else {
        request.dry_run = false;
        apply_task_set_with_guard(paths, &request, Some(guard))
            .map_err(|error| McpMethodError::tool(error.to_string()))?
    };
    refresh_and_commit(
        paths,
        profile_name,
        "task-set",
        &report.changed_paths,
        args.dry_run,
        args.no_commit,
    )?;
    let source = vulcan_core::paths::secure_read_to_string(
        paths.vault_root(),
        std::path::Path::new(&report.path),
    )
    .map_err(|error| McpMethodError::tool(error.to_string()))?;
    Ok(McpTaskSetReport {
        content_hash: crate::notes::content_hash(&source),
        report,
    })
}

fn json_task_fields(
    fields: &serde_json::Map<String, serde_json::Value>,
) -> Result<Vec<TaskFieldAssignment>, McpMethodError> {
    fields
        .iter()
        .map(|(property, value)| TaskFieldAssignment::from_json(property, value))
        .collect::<Result<_, _>>()
        .map_err(|error| McpMethodError::tool(error.to_string()))
}

pub fn task_complete(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    profile_name: &str,
    args: McpTaskCompleteArgs,
) -> Result<TaskMutationReport, McpMethodError> {
    let mut request = TaskCompleteRequest {
        task: args.task,
        date: args.date,
        dry_run: true,
    };
    if !args.dry_run {
        let planned = apply_task_complete_with_guard(paths, &request, Some(guard))
            .map_err(|error| McpMethodError::tool(error.to_string()))?;
        for path in &planned.changed_paths {
            check_write_path_access(guard, path)?;
        }
    }
    request.dry_run = args.dry_run;
    let report = apply_task_complete_with_guard(paths, &request, Some(guard))
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    refresh_and_commit(
        paths,
        profile_name,
        "task-complete",
        &report.changed_paths,
        args.dry_run,
        args.no_commit,
    )?;
    Ok(report)
}

pub fn task_reschedule(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    profile_name: &str,
    args: McpTaskRescheduleArgs,
) -> Result<TaskMutationReport, McpMethodError> {
    let mut request = TaskRescheduleRequest {
        task: args.task,
        due: args.due,
        dry_run: true,
    };
    if !args.dry_run {
        let planned = apply_task_reschedule_with_guard(paths, &request, Some(guard))
            .map_err(|error| McpMethodError::tool(error.to_string()))?;
        for path in &planned.changed_paths {
            check_write_path_access(guard, path)?;
        }
    }
    request.dry_run = args.dry_run;
    let report = apply_task_reschedule_with_guard(paths, &request, Some(guard))
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    refresh_and_commit(
        paths,
        profile_name,
        "task-reschedule",
        &report.changed_paths,
        args.dry_run,
        args.no_commit,
    )?;
    Ok(report)
}

/// What `task_log` did: the line written and, with `post`, the post.
#[derive(Debug, Clone, Serialize)]
pub struct McpTaskLogReport {
    #[serde(flatten)]
    pub log: TaskLogReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post: Option<serde_json::Value>,
    /// Why no post was made although one was asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_skipped: Option<String>,
    /// Who the post reaches: the thread's topic and participants.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audience: Option<Vec<String>>,
}

pub fn task_log(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    profile_name: &str,
    profile: &vulcan_core::PermissionProfile,
    client: &crate::mcp_authority::McpClientAttribution,
    args: McpTaskLogArgs,
) -> Result<McpTaskLogReport, McpMethodError> {
    let mut request = TaskLogRequest {
        task: args.task,
        text: args.text.clone(),
        dry_run: true,
    };
    let planned = apply_task_log_with_guard(paths, &request, Some(guard))
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    for path in &planned.changed_paths {
        check_write_path_access(guard, path)?;
    }
    // The thread is picked before the line is written, so a call that must
    // name one writes nothing; a hub that cannot be reached only skips the
    // post.
    let hub = args
        .post
        .then(|| crate::mcp_hub::task_log_hub(paths, profile, client, args.session.clone()));
    let target = match &hub {
        Some(Ok(hub)) => match hub.task_post_target(&planned.task, args.thread.as_deref()) {
            Ok(target) => Ok(target),
            Err(error @ crate::hub::HubError::Argument { .. }) => {
                return Err(McpMethodError::tool(error.to_string()))
            }
            Err(error) => Err(error.to_string()),
        },
        Some(Err(reason)) => Err(reason.clone()),
        None => Ok(None),
    };
    if args.dry_run {
        return Ok(McpTaskLogReport {
            log: planned,
            post: None,
            post_skipped: None,
            audience: target
                .ok()
                .flatten()
                .map(|thread| crate::hub::tasks::audience(&thread)),
        });
    }
    request.dry_run = false;
    let report = apply_task_log_with_guard(paths, &request, Some(guard))
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    refresh_and_commit(
        paths,
        profile_name,
        "task-log",
        &report.changed_paths,
        false,
        args.no_commit,
    )?;
    let (post, post_skipped, audience) = match (hub, target) {
        (None, _) => (None, None, None),
        (Some(Err(reason)), _) | (_, Err(reason)) => (None, Some(reason), None),
        (_, Ok(None)) => (
            None,
            Some(crate::hub::tasks::NO_LOG_THREAD.to_string()),
            None,
        ),
        (Some(Ok(hub)), Ok(Some(thread))) => {
            match hub.post_task_log(&report.task, &args.text, Some(&thread.id)) {
                Ok(Some(outcome)) => (
                    serde_json::to_value(&outcome).ok(),
                    None,
                    Some(crate::hub::tasks::audience(&outcome.thread)),
                ),
                Ok(None) => (
                    None,
                    Some(crate::hub::tasks::NO_LOG_THREAD.to_string()),
                    None,
                ),
                Err(error) => (None, Some(error.to_string()), None),
            }
        }
    };
    Ok(McpTaskLogReport {
        log: report,
        post,
        post_skipped,
        audience,
    })
}

pub fn task_reminder_add(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    profile_name: &str,
    args: McpTaskReminderAddArgs,
) -> Result<TaskMutationReport, McpMethodError> {
    let mut request = TaskReminderAddRequest {
        task: args.task,
        spec: args.reminder,
        description: args.description,
        dry_run: true,
    };
    if !args.dry_run {
        let planned = apply_task_reminder_add_with_guard(paths, &request, Some(guard))
            .map_err(|error| McpMethodError::tool(error.to_string()))?;
        for path in &planned.changed_paths {
            check_write_path_access(guard, path)?;
        }
    }
    request.dry_run = args.dry_run;
    let report = apply_task_reminder_add_with_guard(paths, &request, Some(guard))
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    refresh_and_commit(
        paths,
        profile_name,
        "task-reminder-add",
        &report.changed_paths,
        args.dry_run,
        args.no_commit,
    )?;
    Ok(report)
}

pub fn task_reminder_remove(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    profile_name: &str,
    args: McpTaskReminderRemoveArgs,
) -> Result<TaskMutationReport, McpMethodError> {
    let mut request = TaskReminderRemoveRequest {
        task: args.task,
        id: args.id,
        dry_run: true,
    };
    if !args.dry_run {
        let planned = apply_task_reminder_remove_with_guard(paths, &request, Some(guard))
            .map_err(|error| McpMethodError::tool(error.to_string()))?;
        for path in &planned.changed_paths {
            check_write_path_access(guard, path)?;
        }
    }
    request.dry_run = args.dry_run;
    let report = apply_task_reminder_remove_with_guard(paths, &request, Some(guard))
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    refresh_and_commit(
        paths,
        profile_name,
        "task-reminder-remove",
        &report.changed_paths,
        args.dry_run,
        args.no_commit,
    )?;
    Ok(report)
}

fn refresh_and_commit(
    paths: &VaultPaths,
    profile_name: &str,
    trigger: &str,
    changed_paths: &[String],
    dry_run: bool,
    no_commit: bool,
) -> Result<(), McpMethodError> {
    if !dry_run && !changed_paths.is_empty() {
        refresh_cache_for_paths(paths, changed_paths)
            .map_err(|error| McpMethodError::tool(error.to_string()))?;
    }
    if !dry_run {
        AutoCommitPolicy::for_mutation(paths, no_commit)
            .commit(
                paths,
                trigger,
                changed_paths,
                Some(profile_name),
                Verbosity::Quiet,
            )
            .map_err(|error| McpMethodError::tool(error.clone()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use vulcan_core::paths::initialize_vulcan_dir;
    use vulcan_core::resolve_permission_profile;

    #[test]
    fn task_planning_and_apply_deny_hidden_controls_before_inspection() {
        for control in [None, Some("hidden_synthetic_control: [invalid\n")] {
            let temporary = tempfile::tempdir().unwrap();
            let paths = VaultPaths::new(temporary.path());
            initialize_vulcan_dir(&paths).unwrap();
            fs::write(paths.config_file(), "[permissions.profiles.scoped]\nread = { allow = [\"folder:Public/**\"], deny = [\"note:mdbase.yaml\"] }\nwrite = { allow = [\"folder:Public/**\"] }\n").unwrap();
            fs::create_dir_all(temporary.path().join("Public")).unwrap();
            let source = "- [ ] Visible synthetic task\n";
            fs::write(temporary.path().join("Public/Tasks.md"), source).unwrap();
            if let Some(control) = control {
                fs::write(temporary.path().join("mdbase.yaml"), control).unwrap();
            }
            vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
            let guard = ProfilePermissionGuard::new(
                &paths,
                resolve_permission_profile(&paths, Some("scoped")).unwrap(),
            );
            for dry_run in [true, false] {
                let errors = [
                    task_create(
                        &paths,
                        &guard,
                        "scoped",
                        serde_json::from_value(json!({
                            "text": "New task", "note": "Public/Tasks.md",
                            "dry_run": dry_run, "no_commit": true,
                        }))
                        .unwrap(),
                    )
                    .unwrap_err(),
                    task_complete(
                        &paths,
                        &guard,
                        "scoped",
                        serde_json::from_value(json!({
                            "task": "Public/Tasks.md:1", "date": "2026-04-04",
                            "dry_run": dry_run, "no_commit": true,
                        }))
                        .unwrap(),
                    )
                    .unwrap_err(),
                    task_reschedule(
                        &paths,
                        &guard,
                        "scoped",
                        serde_json::from_value(json!({
                            "task": "Public/Tasks.md:1", "due": "2026-04-05",
                            "dry_run": dry_run, "no_commit": true,
                        }))
                        .unwrap(),
                    )
                    .unwrap_err(),
                ];
                for error in errors {
                    let McpMethodError::Tool { message, .. } = error else {
                        panic!("unexpected protocol error: {error:?}");
                    };
                    assert_eq!(message, "permission denied for required mdbase controls");
                }
                assert_eq!(
                    fs::read_to_string(temporary.path().join("Public/Tasks.md")).unwrap(),
                    source
                );
            }
        }
    }

    #[test]
    fn task_create_denies_readonly_before_write_and_applies_under_writable_grant() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        initialize_vulcan_dir(&paths).unwrap();
        let readonly = ProfilePermissionGuard::new(
            &paths,
            resolve_permission_profile(&paths, Some("readonly")).unwrap(),
        );
        let writable = ProfilePermissionGuard::new(
            &paths,
            resolve_permission_profile(&paths, Some("unrestricted")).unwrap(),
        );
        let args = || {
            serde_json::from_value::<McpTaskCreateArgs>(
                json!({"text": "Review MCP grant", "note": "Tasks.md", "no_commit": true}),
            )
            .unwrap()
        };
        assert!(task_create(&paths, &readonly, "readonly", args()).is_err());
        assert!(!temporary.path().join("Tasks.md").exists());
        let McpTaskCreateReport::Inline(report) =
            task_create(&paths, &writable, "unrestricted", args()).unwrap()
        else {
            panic!("a task with a note is inline");
        };
        assert_eq!(report.changed_paths, vec!["Tasks.md"]);
        assert!(fs::read_to_string(temporary.path().join("Tasks.md"))
            .unwrap()
            .contains("Review MCP grant"));
        let reschedule_args = || {
            serde_json::from_value::<McpTaskRescheduleArgs>(json!({
                "task": report.task,
                "due": "2026-05-12",
                "no_commit": true,
            }))
            .unwrap()
        };
        assert!(task_reschedule(&paths, &readonly, "readonly", reschedule_args()).is_err());
        assert!(!fs::read_to_string(temporary.path().join("Tasks.md"))
            .unwrap()
            .contains("2026-05-12"));
        task_reschedule(&paths, &writable, "unrestricted", reschedule_args()).unwrap();
        assert!(fs::read_to_string(temporary.path().join("Tasks.md"))
            .unwrap()
            .contains("2026-05-12"));
        let complete_args = || {
            serde_json::from_value::<McpTaskCompleteArgs>(json!({
                "task": report.task,
                "date": "2026-05-13",
                "no_commit": true,
            }))
            .unwrap()
        };
        assert!(task_complete(&paths, &readonly, "readonly", complete_args()).is_err());
        task_complete(&paths, &writable, "unrestricted", complete_args()).unwrap();
        assert!(fs::read_to_string(temporary.path().join("Tasks.md"))
            .unwrap()
            .contains("- [x]"));
    }

    #[test]
    fn task_reminders_need_write_access_and_round_trip_under_a_writable_grant() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        initialize_vulcan_dir(&paths).unwrap();
        fs::create_dir_all(temporary.path().join("TaskNotes/Tasks")).unwrap();
        let task_path = temporary.path().join("TaskNotes/Tasks/Dentist.md");
        let source =
            "---\ntitle: Dentist\nstatus: open\ndue: 2026-11-06T14:00\ntags:\n- task\n---\n";
        fs::write(&task_path, source).unwrap();
        vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
        let guard = |profile: &str| {
            ProfilePermissionGuard::new(
                &paths,
                resolve_permission_profile(&paths, Some(profile)).unwrap(),
            )
        };
        let (readonly, writable) = (guard("readonly"), guard("unrestricted"));
        let add_args = || {
            serde_json::from_value::<McpTaskReminderAddArgs>(json!({
                "task": "Dentist", "reminder": "-1h", "description": "Leave", "no_commit": true,
            }))
            .unwrap()
        };

        assert!(task_reminder_add(&paths, &readonly, "readonly", add_args()).is_err());
        assert_eq!(fs::read_to_string(&task_path).unwrap(), source);
        let report = task_reminder_add(&paths, &writable, "unrestricted", add_args()).unwrap();
        assert_eq!(report.changed_paths, vec!["TaskNotes/Tasks/Dentist.md"]);
        let written = fs::read_to_string(&task_path).unwrap();
        assert!(written.contains("offset: -PT1H"), "{written}");
        assert!(written.contains("relatedTo: due"), "{written}");
        let id = written
            .lines()
            .find_map(|line| {
                line.trim_start()
                    .trim_start_matches("- ")
                    .strip_prefix("id: ")
            })
            .expect("reminder id")
            .to_string();

        let remove_args = |dry_run: bool| {
            serde_json::from_value::<McpTaskReminderRemoveArgs>(json!({
                "task": "Dentist", "id": id, "dry_run": dry_run, "no_commit": true,
            }))
            .unwrap()
        };
        assert!(task_reminder_remove(&paths, &readonly, "readonly", remove_args(false)).is_err());
        task_reminder_remove(&paths, &writable, "unrestricted", remove_args(true)).unwrap();
        assert_eq!(fs::read_to_string(&task_path).unwrap(), written);
        task_reminder_remove(&paths, &writable, "unrestricted", remove_args(false)).unwrap();
        assert!(!fs::read_to_string(&task_path).unwrap().contains(&id));
    }

    #[test]
    fn task_create_names_the_task_file_and_writes_its_body() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        initialize_vulcan_dir(&paths).unwrap();
        let writable = ProfilePermissionGuard::new(
            &paths,
            resolve_permission_profile(&paths, Some("unrestricted")).unwrap(),
        );
        let create = |args: serde_json::Value| {
            task_create(
                &paths,
                &writable,
                "unrestricted",
                serde_json::from_value(args).unwrap(),
            )
        };
        // filename and body alone make a TaskNotes task.
        let created = create(json!({
            "text": "phoenix: still running?",
            "filename": "phoenix-check",
            "body": "Check the unit.",
            "no_commit": true,
        }))
        .unwrap();
        let McpTaskCreateReport::Tasknote(created) = created else {
            panic!("filename makes a TaskNotes task");
        };
        assert_eq!(created.path, "TaskNotes/Tasks/phoenix-check.md");
        let source = fs::read_to_string(temporary.path().join(&created.path)).unwrap();
        assert!(
            source.contains("title: \"phoenix: still running?\""),
            "{source}"
        );
        assert!(source.trim_end().ends_with("Check the unit."), "{source}");

        let again = create(json!({"text": "Again", "filename": "phoenix-check"})).unwrap_err();
        assert!(format!("{again:?}").contains("already exists"), "{again:?}");
        let escape = create(json!({"text": "Out", "filename": "../Out"})).unwrap_err();
        assert!(format!("{escape:?}").contains("file name"), "{escape:?}");
        let inline = create(json!({"text": "x", "kind": "inline", "body": "b"})).unwrap_err();
        assert!(
            format!("{inline:?}").contains("TaskNotes task"),
            "{inline:?}"
        );
    }

    #[test]
    fn task_create_makes_a_tasknote_with_custom_fields_and_task_set_changes_them() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        initialize_vulcan_dir(&paths).unwrap();
        let writable = ProfilePermissionGuard::new(
            &paths,
            resolve_permission_profile(&paths, Some("unrestricted")).unwrap(),
        );
        let created = task_create(
            &paths,
            &writable,
            "unrestricted",
            serde_json::from_value(json!({
                "text": "Roll out the server package",
                "status": "in-progress",
                "projects": ["[[Server Package]]"],
                "blocked_by": ["[[phoenix-check]]"],
                "fields": {"owner": "agent", "needs": ["approval"], "review": "2026-12-31"},
                "no_commit": true,
            }))
            .unwrap(),
        )
        .unwrap();
        let McpTaskCreateReport::Tasknote(created) = created else {
            panic!("TaskNotes arguments make a TaskNotes task");
        };
        let source = fs::read_to_string(temporary.path().join(&created.path)).unwrap();
        for expected in [
            "status: in-progress",
            "owner: agent",
            "- \"[[phoenix-check]]\"",
            "- \"[[Server Package]]\"",
            "review: 2026-12-31",
        ] {
            assert!(source.contains(expected), "{expected} in {source}");
        }

        // Inline tasks cannot carry TaskNotes fields.
        let mixed = task_create(
            &paths,
            &writable,
            "unrestricted",
            serde_json::from_value(json!({
                "text": "x", "kind": "inline", "status": "open", "no_commit": true,
            }))
            .unwrap(),
        )
        .unwrap_err();
        assert!(format!("{mixed:?}").contains("TaskNotes task"));

        let set = |fields: serde_json::Value, expected_hash: Option<&str>| {
            task_set(
                &paths,
                &writable,
                "unrestricted",
                serde_json::from_value(json!({
                    "task": created.path,
                    "fields": fields,
                    "expected_hash": expected_hash,
                    "no_commit": true,
                }))
                .unwrap(),
            )
        };
        let stale = set(json!({"owner": "eric"}), Some("0000")).unwrap_err();
        assert!(format!("{stale:?}").contains("changed since it was read"));
        let first = set(
            json!({"status": "done", "owner": null, "claimedBy": "normandy:grimoire"}),
            Some(&crate::notes::content_hash(&source)),
        )
        .unwrap();
        let after = fs::read_to_string(temporary.path().join(&created.path)).unwrap();
        assert_eq!(first.content_hash, crate::notes::content_hash(&after));
        assert!(after.contains("status: done"), "{after}");
        assert!(after.contains("completedDate:"), "{after}");
        assert!(!after.contains("owner:"), "{after}");
        assert!(after.contains("claimedBy: normandy:grimoire"), "{after}");
        // The returned hash guards the next write.
        set(json!({"review": "2027-01-15"}), Some(&first.content_hash)).unwrap();
        let invalid = set(json!({"status": "someday"}), None).unwrap_err();
        assert!(
            format!("{invalid:?}").contains("not a configured status"),
            "{invalid:?}"
        );
    }

    #[test]
    fn task_set_is_limited_to_the_profiles_write_paths() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        initialize_vulcan_dir(&paths).unwrap();
        fs::write(
            temporary.path().join(".vulcan/config.toml"),
            "[tasknotes]\ntasks_folder = \"wiki/Tasks\"\n\n\
             [permissions.profiles.tasks_only]\nread = \"all\"\n\
             write = { allow = [\"folder:wiki/Tasks/**\"] }\n",
        )
        .unwrap();
        for (path, title) in [("wiki/Tasks/a.md", "A"), ("Elsewhere/b.md", "B")] {
            fs::create_dir_all(temporary.path().join(path).parent().unwrap()).unwrap();
            fs::write(
                temporary.path().join(path),
                format!("---\ntitle: {title}\nstatus: open\ntags:\n  - task\n---\n"),
            )
            .unwrap();
        }
        vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
        let guard = ProfilePermissionGuard::new(
            &paths,
            resolve_permission_profile(&paths, Some("tasks_only")).unwrap(),
        );
        let set = |task: &str| {
            task_set(
                &paths,
                &guard,
                "tasks_only",
                serde_json::from_value(json!({
                    "task": task, "fields": {"owner": "agent"}, "no_commit": true,
                }))
                .unwrap(),
            )
        };
        set("wiki/Tasks/a.md").unwrap();
        assert!(set("Elsewhere/b.md").is_err());
        assert!(!fs::read_to_string(temporary.path().join("Elsewhere/b.md"))
            .unwrap()
            .contains("owner"));
    }
}
