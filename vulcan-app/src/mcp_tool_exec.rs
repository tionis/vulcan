//! Transport-neutral MCP tool execution over shared application workflows.

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Map, Value};
use vulcan_core::{PermissionProfile, ProfilePermissionGuard, VaultPaths};

use crate::mcp_catalog::{
    accepts_changeset, authorize_builtin_tool_call, tool_by_name, uses_changesets, vault_offers,
    McpToolId,
};
use crate::mcp_protocol::{
    self, McpConfigGetArgs, McpConfigSetArgs, McpDailyArgs, McpGraphBindingsArgs,
    McpGraphCommunitiesArgs, McpGraphRelationshipsArgs, McpIndexScanArgs,
    McpLinkSuggestionResolveArgs, McpLinkSuggestionsArgs, McpLinkTitlesArgs, McpLintApplyArgs,
    McpLintLanguageArgs, McpMethodError, McpNoteAppendArgs, McpNoteCreateArgs, McpNoteDeleteArgs,
    McpNoteGetArgs, McpNoteInfoArgs, McpNoteOutlineArgs, McpNotePatchArgs, McpNoteSetArgs,
    McpQueryArgs, McpRelationshipsReconcileArgs, McpSearchArgs, McpSyncConflictsArgs,
    McpSyncDoctorArgs, McpSyncTargetArgs, McpTaskCompleteArgs, McpTaskCreateArgs, McpTaskLogArgs,
    McpTaskQueryArgs, McpTaskReminderAddArgs, McpTaskReminderRemoveArgs, McpTaskRescheduleArgs,
    McpTaskSetArgs, McpWbCheckArgs, McpWbExplainArgs, McpWebFetchArgs, McpWebSearchArgs,
};
use crate::{
    browse, mcp_changesets, mcp_config, mcp_custom, mcp_files, mcp_git, mcp_graph, mcp_lint,
    mcp_notes, mcp_read_tools, mcp_scan, mcp_sync, mcp_tasks, mcp_web, mcp_worldbuilding,
};

/// Session-local state and host-supplied registry policy needed by one tool call.
pub struct McpToolExecution<'a> {
    pub paths: &'a VaultPaths,
    pub guard: &'a ProfilePermissionGuard,
    pub profile_name: &'a str,
    pub profile: &'a PermissionProfile,
    pub client: &'a crate::mcp_authority::McpClientAttribution,
    /// Operation records, where the transport keeps them.
    pub operations: Option<&'a dyn crate::mcp_operations::McpOperationLookup>,
    /// Progress for this call, when the client asked for it.
    pub progress: Option<&'a crate::mcp_progress::McpProgress>,
    /// Asks the call to stop, where its tool can stop safely.
    pub cancellation: Option<&'a crate::execution::ExecutionCancellationToken>,
    /// What a long-lived host keeps for rendering, where it keeps any.
    pub renders: Option<&'a crate::routed::render::RetainedRenders>,
}

impl McpToolExecution<'_> {
    /// Whether this call was asked to stop.
    fn cancelled(&self) -> bool {
        self.cancellation
            .is_some_and(crate::execution::ExecutionCancellationToken::is_cancelled)
    }

    /// Run one tool call. A `changeset` argument on a tool that takes one
    /// runs the call in that changeset's worktree instead of the vault.
    pub fn call_tool(
        &self,
        name: &str,
        arguments: &Map<String, Value>,
    ) -> Result<Value, McpMethodError> {
        let writer = vulcan_core::CommitWriter {
            profile: Some(self.profile_name.to_string()),
            grant: self.client.grant_name.clone(),
        };
        crate::commit::as_writer(writer, || self.call_tool_as_writer(name, arguments))
    }

    fn call_tool_as_writer(
        &self,
        name: &str,
        arguments: &Map<String, Value>,
    ) -> Result<Value, McpMethodError> {
        let builtin = tool_by_name(name);
        let Some(changeset) = arguments.get("changeset").filter(|_| builtin.is_some()) else {
            return self.call_tool_in_tree(name, arguments, false);
        };
        // Authorize first, so a hidden tool stays unknown.
        authorize_builtin_tool_call(name, self.profile, self.profile_name)?;
        if !uses_changesets(self.profile) {
            return Err(McpMethodError::invalid_argument(
                format!("changesets need the admin tool pack (`admin_tools = true`) and Git commit access under profile `{}`; call `{name}` without `changeset`", self.profile_name),
                Some("changeset".to_string()),
            ));
        }
        if builtin.is_some_and(|tool| !accepts_changeset(tool.id)) {
            return Err(McpMethodError::invalid_argument(
                format!("`{name}` does not work in a changeset; call it without `changeset`"),
                Some("changeset".to_string()),
            ));
        }
        let Some(id) = changeset.as_str() else {
            return Err(McpMethodError::invalid_argument(
                "`changeset` is a changeset id string",
                Some("changeset".to_string()),
            ));
        };
        let (paths, guard) = mcp_changesets::changeset_worktree(self.paths, self.guard, id)?;
        let mut arguments = arguments.clone();
        arguments.remove("changeset");
        McpToolExecution {
            paths: &paths,
            guard: &guard,
            ..*self
        }
        .call_tool_in_tree(name, &arguments, true)
    }

    #[allow(clippy::too_many_lines)]
    fn call_tool_in_tree(
        &self,
        name: &str,
        arguments: &Map<String, Value>,
        in_changeset: bool,
    ) -> Result<Value, McpMethodError> {
        // As the CLI does before each command: finish an interrupted mdbase
        // write this connection may touch, so it does not block the call. A
        // failure leaves it pending for the tool to report.
        let _ = crate::mdbase::recover_interrupted_mdbase_write_with_guard(self.paths, self.guard);
        let Some(tool) = authorize_builtin_tool_call(name, self.profile, self.profile_name)? else {
            let report =
                mcp_custom::call_custom_tool(self.paths, self.profile_name, name, arguments)?;
            return Ok(crate::mcp_protocol::custom_tool_result(
                report.result,
                report.text.as_deref(),
            ));
        };
        if !vault_offers(tool, self.paths) {
            return Err(McpMethodError::tool(format!(
                "tool `{}` is offered only in a worldbuilding collection (an `mdbase.yaml` with `_worldbuilding/pack.yaml`); this vault is not one",
                tool.name
            )));
        }
        let flag = |name: &str| arguments.get(name).and_then(Value::as_bool) == Some(true);
        let dry_run = match arguments.get("dry_run").and_then(Value::as_bool) {
            Some(dry_run) => dry_run,
            None => previews_by_default(tool.id),
        };
        let commit_probe = (reports_commit(tool.id) && !dry_run).then(|| {
            (
                crate::commit::head_revision(self.paths.vault_root()),
                flag("no_commit"),
            )
        });
        let ((structured, written), commit_failure) = crate::commit::record_commit_failure(|| {
            crate::commit::record_written_paths(|| match tool.id {
                McpToolId::NoteGet => {
                    let args: McpNoteGetArgs = parse(arguments)?;
                    let universe = self
                        .renders
                        .and_then(|renders| renders.js_universe(self.paths, self.guard));
                    let cache = self
                        .renders
                        .and_then(|renders| renders.render_cache(self.paths));
                    let report = mcp_read_tools::note_get_cached(
                        self.paths, self.guard, &args, universe, cache,
                    )?;
                    let mut value = serde_json::to_value(report)
                        .map_err(|error| McpMethodError::internal(error.to_string()))?;
                    cap_note_content(&mut value);
                    Ok(value)
                }
                McpToolId::NoteOutline => {
                    let args: McpNoteOutlineArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_read_tools::note_outline(self.paths, self.guard, &args)?,
                    )
                }
                McpToolId::Search => {
                    let args: McpSearchArgs = parse(arguments)?;
                    self.value(
                        tool.name,
                        mcp_read_tools::search(self.paths, self.guard, args)?,
                    )
                }
                McpToolId::Query => {
                    let args: McpQueryArgs = parse(arguments)?;
                    self.value(
                        tool.name,
                        mcp_read_tools::query(self.paths, self.guard, args)?,
                    )
                }
                McpToolId::Status => {
                    let report = browse::build_vault_status_report(self.paths)
                        .map_err(|error| McpMethodError::tool(error.to_string()))?;
                    let mut status = serde_json::to_value(report)
                        .map_err(|error| McpMethodError::internal(error.to_string()))?;
                    status["permissions"] = json!({
                        "profile": self.profile_name,
                        "grant": self.guard.selection().grant,
                    });
                    if let Some(failure) =
                        crate::sync_failures::current_sync_failure(self.paths.vault_root())
                    {
                        status["sync_failure"] =
                            serde_json::to_value(failure).unwrap_or(Value::Null);
                    }
                    self.value(tool.name, status)
                }
                McpToolId::SyncStatus => {
                    let args: McpSyncTargetArgs = parse(arguments)?;
                    self.value(
                        tool.name,
                        mcp_sync::sync_preview(self.paths, self.guard, &args)?,
                    )
                }
                McpToolId::SyncDoctor => {
                    let args: McpSyncDoctorArgs = parse(arguments)?;
                    self.value(
                        tool.name,
                        mcp_sync::sync_doctor(self.paths, self.guard, &args)?,
                    )
                }
                McpToolId::SyncConflicts => {
                    let args: McpSyncConflictsArgs = parse(arguments)?;
                    self.value(
                        tool.name,
                        mcp_sync::sync_conflicts(self.paths, self.guard, &args)?,
                    )
                }
                McpToolId::Daily => {
                    let args: McpDailyArgs = parse(arguments)?;
                    self.value(
                        tool.name,
                        mcp_read_tools::daily(self.paths, self.guard, args)?,
                    )
                }
                McpToolId::GraphBindings => {
                    let args: McpGraphBindingsArgs = parse(arguments)?;
                    self.value(
                        tool.name,
                        mcp_graph::graph_bindings(self.paths, self.guard, &args)?,
                    )
                }
                McpToolId::GraphRelationships => {
                    let args: McpGraphRelationshipsArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_graph::graph_relationships(self.paths, self.guard, &args)?,
                    )
                }
                McpToolId::RelationshipsReconcile => {
                    let args: McpRelationshipsReconcileArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_graph::relationships_reconcile(
                            self.paths,
                            self.guard,
                            self.profile_name,
                            &args,
                        )?,
                    )
                }
                McpToolId::GraphCommunities => {
                    let args: McpGraphCommunitiesArgs = parse(arguments)?;
                    self.value(
                        tool.name,
                        mcp_graph::graph_communities(self.paths, self.guard, &args)?,
                    )
                }
                McpToolId::LinkSuggestions => {
                    let args: McpLinkSuggestionsArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_graph::link_suggestions(self.paths, self.guard, &args)?,
                    )
                }
                McpToolId::LinkSuggestionResolve => {
                    let args: McpLinkSuggestionResolveArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_graph::link_suggestion_resolve(self.paths, self.guard, &args)?,
                    )
                }
                McpToolId::WbCheck => {
                    let args: McpWbCheckArgs = parse(arguments)?;
                    self.value(
                        tool.name,
                        mcp_worldbuilding::wb_check(self.paths, self.guard, &args)?,
                    )
                }
                McpToolId::WbExplain => {
                    let args: McpWbExplainArgs = parse(arguments)?;
                    self.value(
                        tool.name,
                        mcp_worldbuilding::wb_explain(self.paths, self.guard, &args)?,
                    )
                }
                McpToolId::TaskQuery => {
                    let args: McpTaskQueryArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_read_tools::task_query(self.paths, self.guard, args)?,
                    )
                }
                McpToolId::TaskCreate => {
                    let args: McpTaskCreateArgs = parse(arguments)?;
                    let link = args
                        .from_thread
                        .clone()
                        .filter(|_| !args.dry_run)
                        .map(|thread| (thread, args.session.clone()));
                    let report =
                        mcp_tasks::task_create(self.paths, self.guard, self.profile_name, args)?;
                    let mut value = self.report(tool.name, &report)?;
                    if let (
                        Some((thread, session)),
                        mcp_tasks::McpTaskCreateReport::Tasknote(made),
                    ) = (link, &report)
                    {
                        match crate::mcp_hub::link_thread_task(
                            self.paths,
                            self.profile,
                            self.client,
                            session,
                            &thread,
                            &made.slug,
                        ) {
                            Ok(view) => value["thread"] = view,
                            Err(reason) => value["thread_skipped"] = json!(reason),
                        }
                    }
                    Ok(value)
                }
                McpToolId::TaskSet => {
                    let args: McpTaskSetArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_tasks::task_set(self.paths, self.guard, self.profile_name, args)?,
                    )
                }
                McpToolId::TaskComplete => {
                    let args: McpTaskCompleteArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_tasks::task_complete(self.paths, self.guard, self.profile_name, args)?,
                    )
                }
                McpToolId::TaskReschedule => {
                    let args: McpTaskRescheduleArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_tasks::task_reschedule(
                            self.paths,
                            self.guard,
                            self.profile_name,
                            args,
                        )?,
                    )
                }
                McpToolId::TaskLog => {
                    let args: McpTaskLogArgs = parse(arguments)?;
                    let report = mcp_tasks::task_log(
                        self.paths,
                        self.guard,
                        self.profile_name,
                        self.profile,
                        self.client,
                        args,
                    )?;
                    self.report(tool.name, &report)
                }
                McpToolId::TaskReminderAdd => {
                    let args: McpTaskReminderAddArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_tasks::task_reminder_add(
                            self.paths,
                            self.guard,
                            self.profile_name,
                            args,
                        )?,
                    )
                }
                McpToolId::TaskReminderRemove => {
                    let args: McpTaskReminderRemoveArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_tasks::task_reminder_remove(
                            self.paths,
                            self.guard,
                            self.profile_name,
                            args,
                        )?,
                    )
                }
                McpToolId::NoteCreate => {
                    let args: McpNoteCreateArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_notes::note_create(self.paths, self.guard, self.profile_name, args)?,
                    )
                }
                McpToolId::NoteAppend => {
                    let args: McpNoteAppendArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_notes::note_append(self.paths, self.guard, self.profile_name, args)?,
                    )
                }
                McpToolId::NotePatch => {
                    let args: McpNotePatchArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_notes::note_patch(self.paths, self.guard, self.profile_name, args)?,
                    )
                }
                McpToolId::NoteInfo => {
                    let args: McpNoteInfoArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_read_tools::note_info(self.paths, self.guard, &args)?,
                    )
                }
                McpToolId::NoteSet => {
                    let args: McpNoteSetArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_notes::note_set(self.paths, self.guard, self.profile_name, args)?,
                    )
                }
                McpToolId::NoteDelete => {
                    let args: McpNoteDeleteArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_notes::note_delete(self.paths, self.guard, self.profile_name, args)?,
                    )
                }
                McpToolId::FileGet => {
                    let args: mcp_protocol::McpFileGetArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_files::file_get(self.paths, self.guard, &args)?,
                    )
                }
                McpToolId::FilePut => {
                    let args: mcp_protocol::McpFilePutArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_files::file_put(self.paths, self.guard, self.profile_name, &args)?,
                    )
                }
                McpToolId::SyncRefresh => {
                    let progress = self.progress;
                    if let Some(progress) = progress {
                        progress.report(0.0, None, Some("Synchronizing with the remote"));
                    }
                    // A cycle run here reports each phase; one queued on the
                    // daemon answers at once.
                    let mut step = 0.0;
                    let mut on_phase = |phase: &str| {
                        if let Some(progress) = progress {
                            step += 1.0;
                            progress.report(step, None, Some(&format!("Synchronizing: {phase}")));
                        }
                    };
                    let cancelled = || self.cancelled();
                    let report = mcp_sync::sync_refresh(
                        self.paths,
                        self.guard,
                        &mut mcp_sync::McpSyncHooks {
                            on_phase: &mut on_phase,
                            cancelled: &cancelled,
                        },
                    )?;
                    self.value(tool.name, report)
                }
                McpToolId::SyncResume => {
                    self.value(tool.name, mcp_sync::sync_resume(self.paths, self.guard)?)
                }
                McpToolId::NoteMove => {
                    let args: mcp_protocol::McpNoteMoveArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_notes::note_move(self.paths, self.guard, self.profile_name, &args)?,
                    )
                }
                McpToolId::GitStatus => {
                    self.value(tool.name, mcp_git::git_status(self.paths, self.guard)?)
                }
                McpToolId::GitDiff => {
                    let args: mcp_protocol::McpGitDiffArgs = parse(arguments)?;
                    self.value(tool.name, mcp_git::git_diff(self.paths, self.guard, &args)?)
                }
                McpToolId::GitLog => {
                    let args: mcp_protocol::McpGitLogArgs = parse(arguments)?;
                    self.value(tool.name, mcp_git::git_log(self.paths, self.guard, &args)?)
                }
                McpToolId::GitBlame => {
                    let args: mcp_protocol::McpGitBlameArgs = parse(arguments)?;
                    self.value(
                        tool.name,
                        mcp_git::git_blame(self.paths, self.guard, &args)?,
                    )
                }
                McpToolId::GitCommit => {
                    let args: mcp_protocol::McpGitCommitArgs = parse(arguments)?;
                    let report = mcp_git::git_commit(
                        self.paths,
                        self.guard,
                        self.profile_name,
                        self.client,
                        in_changeset,
                        &args,
                    )?;
                    self.value(tool.name, report)
                }
                McpToolId::ChangesetBegin => {
                    let args: mcp_protocol::McpChangesetBeginArgs = parse(arguments)?;
                    let report = mcp_changesets::changeset_begin(self.paths, self.guard, &args)?;
                    self.value(tool.name, report)
                }
                McpToolId::ChangesetList => {
                    let report = mcp_changesets::changeset_list(self.paths, self.guard)?;
                    self.value(tool.name, report)
                }
                McpToolId::ChangesetLand => {
                    let args: mcp_protocol::McpChangesetLandArgs = parse(arguments)?;
                    let progress = self.progress;
                    if let Some(progress) = progress {
                        progress.report(0.0, Some(4.0), Some("Landing the changeset"));
                    }
                    // Each step is reported as it starts; a cancelled call stops
                    // before the next one that would change the branch.
                    let mut step = |next: crate::changesets::ChangesetLandStep| {
                        if let Some(progress) = progress {
                            let done = match next {
                                crate::changesets::ChangesetLandStep::Committing => 0.5,
                                crate::changesets::ChangesetLandStep::Rebasing => 1.0,
                                crate::changesets::ChangesetLandStep::FastForwarding => 2.0,
                                crate::changesets::ChangesetLandStep::RefreshingIndex => 3.0,
                            };
                            progress.report(done, Some(4.0), Some(next.label()));
                        }
                        !self.cancelled()
                    };
                    let report = mcp_changesets::changeset_land(
                        self.paths,
                        self.guard,
                        self.profile_name,
                        self.client,
                        &args,
                        &mut step,
                    )?;
                    self.value(tool.name, report)
                }
                McpToolId::CalendarAgenda => {
                    let args: crate::mcp_pim::McpCalendarAgendaArgs = parse(arguments)?;
                    self.value(
                        tool.name,
                        crate::mcp_pim::calendar_agenda(self.paths, self.guard, &args)?,
                    )
                }
                McpToolId::CalendarFree => {
                    let args: crate::mcp_pim::McpCalendarFreeArgs = parse(arguments)?;
                    self.value(
                        tool.name,
                        crate::mcp_pim::calendar_free(self.paths, self.guard, &args)?,
                    )
                }
                McpToolId::CalendarTasks => {
                    let args: crate::mcp_pim::McpCalendarTasksArgs = parse(arguments)?;
                    self.value(
                        tool.name,
                        crate::mcp_pim::calendar_tasks(self.paths, self.guard, &args)?,
                    )
                }
                McpToolId::EventShow => {
                    let args: crate::mcp_pim::McpEventShowArgs = parse(arguments)?;
                    self.value(
                        tool.name,
                        crate::mcp_pim::event_show(self.paths, self.guard, &args)?,
                    )
                }
                McpToolId::ContactSearch => {
                    let args: crate::mcp_pim::McpContactSearchArgs = parse(arguments)?;
                    self.value(
                        tool.name,
                        crate::mcp_pim::contact_search(self.paths, self.guard, &args)?,
                    )
                }
                McpToolId::ContactShow => {
                    let args: crate::mcp_pim::McpContactShowArgs = parse(arguments)?;
                    self.value(
                        tool.name,
                        crate::mcp_pim::contact_show(self.paths, self.guard, &args)?,
                    )
                }
                McpToolId::MeetingNoteCreate => {
                    let args: crate::mcp_pim::McpMeetingNoteArgs = parse(arguments)?;
                    self.value(
                        tool.name,
                        crate::mcp_pim::meeting_note_create(
                            self.paths,
                            self.guard,
                            self.profile_name,
                            &args,
                        )?,
                    )
                }
                McpToolId::OperationGet => {
                    let args: mcp_protocol::McpOperationGetArgs = parse(arguments)?;
                    let Some(lookup) = self.operations else {
                        return Err(McpMethodError::invalid_params(format!(
                            "Unknown tool: {name}"
                        )));
                    };
                    crate::mcp_operations::operation_get(lookup, &args.id)
                }
                McpToolId::ChangesetAbandon => {
                    let args: mcp_protocol::McpChangesetIdArgs = parse(arguments)?;
                    let report = mcp_changesets::changeset_abandon(self.paths, self.guard, &args)?;
                    self.value(tool.name, report)
                }
                McpToolId::WebSearch => {
                    let args: McpWebSearchArgs = parse(arguments)?;
                    self.value(
                        tool.name,
                        mcp_web::web_search(self.paths, self.guard, args)?,
                    )
                }
                McpToolId::LintLanguage => {
                    let args: McpLintLanguageArgs = parse(arguments)?;
                    self.value(
                        tool.name,
                        mcp_lint::lint_language(self.paths, self.guard, self.profile_name, args)?,
                    )
                }
                McpToolId::LintApply => {
                    let args: McpLintApplyArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_lint::lint_apply(self.paths, self.guard, self.profile_name, args)?,
                    )
                }
                McpToolId::LinkTitles => {
                    let args: McpLinkTitlesArgs = parse(arguments)?;
                    self.value(
                        tool.name,
                        mcp_web::link_titles(self.paths, self.guard, self.profile_name, args)?,
                    )
                }
                McpToolId::WebFetch => {
                    let args: McpWebFetchArgs = parse(arguments)?;
                    self.value(tool.name, mcp_web::web_fetch(self.paths, self.guard, args)?)
                }
                McpToolId::ConfigGet => {
                    let args: McpConfigGetArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_config::config_show(self.paths, self.guard, self.profile_name, &args)?,
                    )
                }
                McpToolId::ConfigSet => {
                    let args: McpConfigSetArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_config::config_set(self.paths, self.guard, self.profile_name, &args)?,
                    )
                }
                McpToolId::IndexScan => {
                    let args: McpIndexScanArgs = parse(arguments)?;
                    self.report(
                        tool.name,
                        &mcp_scan::index_scan(
                            self.paths,
                            self.guard,
                            self.profile_name,
                            &args,
                            self.progress,
                            self.cancellation,
                        )?,
                    )
                }
            })
        });
        // Arguments the handler could not use are the model's to correct: a
        // tool error, never a protocol error.
        let structured = structured.map_err(|error| match error {
            McpMethodError::JsonRpc {
                code: -32602,
                message,
                ..
            } => McpMethodError::invalid_argument(message, None),
            other => other,
        })?;
        // Nothing auto-commits a changeset worktree.
        if !in_changeset {
            crate::write_attribution::record_batched_writes(
                self.paths,
                &written,
                &self.client.trailers(self.profile_name),
                &crate::commit::writer_for(Some(self.profile_name)),
            );
        }
        let mut structured = wrap_structured(structured);
        if let (Some((before, no_commit)), Some(object)) =
            (commit_probe, structured.as_object_mut())
        {
            let outcome = crate::commit::commit_outcome(
                self.paths,
                before.as_deref(),
                no_commit,
                commit_failure.as_deref(),
            );
            object.insert(
                "commit".to_string(),
                serde_json::to_value(outcome).unwrap_or(Value::Null),
            );
            // A committed write still reaches no other device while sync fails.
            if let Some(failure) =
                crate::sync_failures::current_sync_failure(self.paths.vault_root())
            {
                object.insert("sync_warning".to_string(), Value::String(failure.warning()));
            }
        }
        let note_link = (tool.id == McpToolId::NoteGet)
            .then(|| structured.get("content_resource").cloned())
            .flatten();
        let mut result = crate::mcp_protocol::tool_result(structured);
        if let Some(Value::String(uri)) = note_link {
            if let Some(content) = result["content"].as_array_mut() {
                content.push(json!({
                    "type": "resource_link",
                    "uri": uri,
                    "name": uri.trim_start_matches("vulcan://note/"),
                    "mimeType": "text/markdown",
                    "description": "The whole note; this result holds only its beginning.",
                }));
            }
        }
        Ok(result)
    }

    fn report<T: Serialize>(&self, tool_name: &str, report: &T) -> Result<Value, McpMethodError> {
        let value = serde_json::to_value(report).map_err(|error| {
            McpMethodError::internal(format!("failed to serialize `{tool_name}` report: {error}"))
        })?;
        self.value(tool_name, value)
    }

    #[allow(clippy::unnecessary_wraps, clippy::unused_self)] // Keeps infallible response branches uniform with fallible workflow arms.
    fn value(&self, _tool_name: &str, value: Value) -> Result<Value, McpMethodError> {
        Ok(value)
    }
}

/// Tools that change vault files, whose results say whether and how the
/// change was committed.
const fn reports_commit(tool: McpToolId) -> bool {
    matches!(
        tool,
        McpToolId::NoteCreate
            | McpToolId::NoteAppend
            | McpToolId::NotePatch
            | McpToolId::NoteSet
            | McpToolId::NoteDelete
            | McpToolId::NoteMove
            | McpToolId::FilePut
            | McpToolId::TaskCreate
            | McpToolId::TaskSet
            | McpToolId::TaskComplete
            | McpToolId::TaskReschedule
            | McpToolId::TaskLog
            | McpToolId::TaskReminderAdd
            | McpToolId::TaskReminderRemove
            | McpToolId::ConfigSet
            | McpToolId::RelationshipsReconcile
            | McpToolId::LintApply
            | McpToolId::LinkTitles
    )
}

/// Write tools that only preview unless called with `dry_run: false`.
const fn previews_by_default(tool: McpToolId) -> bool {
    matches!(
        tool,
        McpToolId::RelationshipsReconcile | McpToolId::LintApply | McpToolId::LinkTitles
    )
}

fn wrap_structured(structured: Value) -> Value {
    if structured.is_object() {
        structured
    } else {
        json!({ "result": structured })
    }
}

/// Keep a long note's content inline only up to the cap, at a line break,
/// and point at the note's resource for the rest.
fn cap_note_content(value: &mut Value) {
    let limit = crate::mcp_protocol::MCP_CONTENT_INLINE_LIMIT;
    let Some(content) = value.get("content").and_then(Value::as_str) else {
        return;
    };
    if content.len() <= limit {
        return;
    }
    let mut end = limit;
    while !content.is_char_boundary(end) {
        end -= 1;
    }
    let end = content[..end].rfind('\n').map_or(end, |line| line + 1);
    let head = content[..end].to_string();
    let path = value
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    value["content"] = Value::String(head);
    value["truncated"] = Value::Bool(true);
    value["content_resource"] =
        Value::String(crate::mcp_files::vault_path_uri("vulcan://note/", &path));
}

/// Decode tool arguments; a failure is an `invalid_argument` tool error that
/// names the argument at fault.
fn parse<T: DeserializeOwned>(arguments: &Map<String, Value>) -> Result<T, McpMethodError> {
    serde_path_to_error::deserialize(Value::Object(arguments.clone())).map_err(|error| {
        let path = error.path().to_string();
        let inner = error.into_inner().to_string();
        // Serde reports positions within the argument object, which mean
        // nothing to a caller; drop them.
        let inner = inner
            .split(" at line ")
            .next()
            .unwrap_or(&inner)
            .to_string();
        let missing = inner
            .strip_prefix("missing field `")
            .and_then(|rest| rest.split('`').next())
            .map(ToString::to_string);
        let unknown = inner
            .strip_prefix("unknown field `")
            .and_then(|rest| rest.split('`').next())
            .map(ToString::to_string);
        let parameter = missing
            .or(unknown)
            .or_else(|| (path != ".").then(|| path.clone()));
        let message = match &parameter {
            Some(name) if !inner.contains(&format!("`{name}`")) => {
                format!("argument `{name}`: {inner}")
            }
            _ => inner,
        };
        McpMethodError::invalid_argument(message, parameter)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use vulcan_core::resolve_permission_profile;

    #[test]
    fn shared_executor_lists_profile_tools_and_denies_readonly_writes() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        vulcan_core::paths::initialize_vulcan_dir(&paths).unwrap();
        std::fs::write(temporary.path().join("Home.md"), "# Home\n").unwrap();
        std::fs::write(temporary.path().join("Board.canvas"), "{}").unwrap();
        std::fs::write(temporary.path().join("photo.png"), [0_u8]).unwrap();
        vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
        let selection = resolve_permission_profile(&paths, Some("readonly")).unwrap();
        let guard = ProfilePermissionGuard::new(&paths, selection.clone());
        let executor = McpToolExecution {
            paths: &paths,
            guard: &guard,
            profile_name: &selection.name,
            profile: &selection.profile,
            client: &crate::mcp_authority::McpClientAttribution::default(),
            operations: None,
            progress: None,
            cancellation: None,
            renders: None,
        };
        let status = executor.call_tool("status", &Map::new()).unwrap();
        // Canvases count as their own kind, not as attachments.
        assert_eq!(status["structuredContent"]["note_count"], 1);
        assert_eq!(status["structuredContent"]["canvas_count"], 1);
        assert_eq!(status["structuredContent"]["attachment_count"], 1);
        assert_eq!(
            status["structuredContent"]["permissions"]["profile"],
            "readonly"
        );
        assert_eq!(
            status["structuredContent"]["permissions"]["grant"]["destructive"],
            false
        );
        assert!(matches!(
            executor.call_tool("note_create", &Map::new()),
            Err(McpMethodError::Tool { .. })
        ));
        // Not a worldbuilding collection: wb_check is not offered.
        let Err(McpMethodError::Tool { message, .. }) = executor.call_tool("wb_check", &Map::new())
        else {
            panic!("wb_check should be refused outside a worldbuilding collection");
        };
        assert!(
            message.contains("only in a worldbuilding collection"),
            "{message}"
        );
    }

    #[test]
    fn typed_tool_results_conform_to_their_output_schemas() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let paths = VaultPaths::new(root);
        vulcan_core::paths::initialize_vulcan_dir(&paths).unwrap();
        std::fs::write(root.join("Home.md"), "# Home\n\nSee [[Other]].\n").unwrap();
        std::fs::write(root.join("Other.md"), "# Other\n").unwrap();
        vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
        let calls = [
            ("note_get", json!({"note": "Home"})),
            ("note_outline", json!({"note": "Home"})),
            ("note_info", json!({"note": "Home"})),
            ("search", json!({"query": "Home"})),
            ("status", json!({})),
            ("daily", json!({"operation": "list"})),
            ("config_get", json!({})),
            (
                "note_create",
                json!({"path": "New.md", "body": "x", "no_commit": true}),
            ),
            (
                "note_append",
                json!({"note": "New", "text": "y", "no_commit": true}),
            ),
            (
                "note_patch",
                json!({"note": "New", "find": "y", "replace": "z", "no_commit": true}),
            ),
            (
                "note_set",
                json!({"note": "New", "content": "w", "no_commit": true}),
            ),
            ("note_delete", json!({"note": "New", "no_commit": true})),
            ("index_scan", json!({"no_commit": true})),
        ];
        let selection = resolve_permission_profile(&paths, Some("unrestricted")).unwrap();
        let guard = ProfilePermissionGuard::new(&paths, selection.clone());
        for (name, arguments) in calls {
            let tool = crate::mcp_catalog::tool_by_name(name).unwrap();
            let schema = (tool
                .output_schema
                .unwrap_or_else(|| panic!("{name} declares an output schema")))(
            );
            let validator = jsonschema::draft202012::new(&schema).unwrap();
            let executor = McpToolExecution {
                paths: &paths,
                guard: &guard,
                profile_name: &selection.name,
                profile: &selection.profile,
                client: &crate::mcp_authority::McpClientAttribution::default(),
                operations: None,
                progress: None,
                cancellation: None,
                renders: None,
            };
            let result = executor
                .call_tool(name, arguments.as_object().unwrap())
                .unwrap_or_else(|error| panic!("{name}: {error:?}"));
            assert_eq!(result["isError"], false, "{name}: {result}");
            let structured = &result["structuredContent"];
            let errors = validator
                .iter_errors(structured)
                .map(|error| error.to_string())
                .collect::<Vec<_>>();
            assert!(errors.is_empty(), "{name}: {errors:?} in {structured}");
        }
        // Every built-in tool without a typed schema omits it rather than
        // advertising a placeholder.
        for tool in crate::mcp_catalog::MCP_TOOL_CATALOG {
            if let Some(schema) = tool.output_schema {
                assert_ne!(
                    schema(),
                    json!({"type": "object", "additionalProperties": true}),
                    "{}",
                    tool.name
                );
            }
        }
    }

    #[test]
    fn note_tools_accept_path_as_an_alias_of_note() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let paths = VaultPaths::new(root);
        vulcan_core::paths::initialize_vulcan_dir(&paths).unwrap();
        std::fs::write(root.join("Home.md"), "# Home\n\nhello\n").unwrap();
        vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();

        let read = call(root, "unrestricted", "note_get", &json!({"path": "Home"})).unwrap();
        assert!(read["content"].as_str().unwrap().contains("hello"));
        call(
            root,
            "unrestricted",
            "note_outline",
            &json!({"path": "Home.md"}),
        )
        .unwrap();
        call(
            root,
            "unrestricted",
            "note_append",
            &json!({"path": "Home", "text": "more", "no_commit": true}),
        )
        .unwrap();
        call(
            root,
            "unrestricted",
            "note_patch",
            &json!({"path": "Home", "find": "more", "replace": "less", "no_commit": true}),
        )
        .unwrap();
        assert!(std::fs::read_to_string(root.join("Home.md"))
            .unwrap()
            .contains("less"));

        // Both at once is refused rather than silently picking one.
        let Err(McpMethodError::Tool { message, .. }) = call(
            root,
            "unrestricted",
            "note_get",
            &json!({"note": "Home", "path": "Home"}),
        ) else {
            panic!("note and path together should be refused");
        };
        assert!(message.contains("note"), "{message}");

        // A tool that does not take `note` names its arguments in the error.
        let Err(McpMethodError::Tool { message, .. }) = call(
            root,
            "unrestricted",
            "search",
            &json!({"query": "x", "note": "Home"}),
        ) else {
            panic!("unknown argument should be refused");
        };
        assert!(message.contains("expected one of"), "{message}");
    }

    fn git(root: &std::path::Path, arguments: &[&str]) {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(arguments)
            .current_dir(root)
            .status()
            .unwrap();
        assert!(status.success(), "git {arguments:?}");
    }

    fn git_stdout(root: &std::path::Path, arguments: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .args(arguments)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {arguments:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn append(root: &std::path::Path, text: &str) -> Value {
        let paths = VaultPaths::new(root);
        let selection = resolve_permission_profile(&paths, Some("unrestricted")).unwrap();
        let guard = ProfilePermissionGuard::new(&paths, selection.clone());
        let executor = McpToolExecution {
            paths: &paths,
            guard: &guard,
            profile_name: &selection.name,
            profile: &selection.profile,
            client: &crate::mcp_authority::McpClientAttribution::default(),
            operations: None,
            progress: None,
            cancellation: None,
            renders: None,
        };
        let arguments = Map::from_iter([
            ("note".to_string(), json!("Home.md")),
            ("text".to_string(), json!(text)),
        ]);
        executor.call_tool("note_append", &arguments).unwrap()["structuredContent"].clone()
    }

    fn call(
        root: &std::path::Path,
        profile: &str,
        name: &str,
        arguments: &Value,
    ) -> Result<Value, McpMethodError> {
        let paths = VaultPaths::new(root);
        let selection = resolve_permission_profile(&paths, Some(profile)).unwrap();
        let guard = ProfilePermissionGuard::new(&paths, selection.clone());
        let executor = McpToolExecution {
            paths: &paths,
            guard: &guard,
            profile_name: &selection.name,
            profile: &selection.profile,
            client: &crate::mcp_authority::McpClientAttribution::default(),
            operations: None,
            progress: None,
            cancellation: None,
            renders: None,
        };
        let arguments = arguments.as_object().cloned().unwrap_or_default();
        executor
            .call_tool(name, &arguments)
            .map(|result| result["structuredContent"].clone())
    }

    #[test]
    fn the_git_pack_inspects_and_commits_and_note_move_rewrites_links() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        git(root, &["init", "--quiet"]);
        // Vulcan's own commits read the repository's identity, not this
        // helper's: CI runners have no global one.
        git(root, &["config", "user.name", "Test"]);
        git(root, &["config", "user.email", "test@example.com"]);
        vulcan_core::paths::initialize_vulcan_dir(&VaultPaths::new(root)).unwrap();
        std::fs::write(root.join(".gitignore"), ".vulcan/\n").unwrap();
        std::fs::write(root.join("Home.md"), "See [[Inbox/Idea]].\n").unwrap();
        std::fs::create_dir_all(root.join("Inbox")).unwrap();
        std::fs::write(root.join("Inbox/Idea.md"), "# Idea\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "--quiet", "-m", "seed"]);
        vulcan_core::scan_vault(&VaultPaths::new(root), vulcan_core::ScanMode::Full).unwrap();

        // A read-only connection sees no commit tool.
        let denied = call(root, "readonly", "git_commit", &json!({"message": "x"}));
        assert!(
            matches!(denied, Err(McpMethodError::Tool { .. })),
            "{denied:?}"
        );

        let moved = call(
            root,
            "unrestricted",
            "note_move",
            &json!({"note": "Inbox/Idea", "destination": "Projects/Idea", "no_commit": true}),
        )
        .unwrap();
        assert_eq!(moved["destination_path"], "Projects/Idea.md", "{moved}");
        assert!(root.join("Projects/Idea.md").exists());
        let home = std::fs::read_to_string(root.join("Home.md")).unwrap();
        assert!(!home.contains("Inbox/Idea"), "{home}");
        assert_eq!(
            moved["rewritten_files"].as_array().unwrap().len(),
            1,
            "{moved}"
        );

        let status = call(root, "unrestricted", "git_status", &json!({})).unwrap();
        assert_eq!(status["clean"], false, "{status}");
        let diff = call(
            root,
            "unrestricted",
            "git_diff",
            &json!({"path": "Home.md"}),
        )
        .unwrap();
        assert!(
            diff["diff"]
                .as_str()
                .unwrap()
                .contains("-See [[Inbox/Idea]]"),
            "{diff}"
        );
        let committed = call(
            root,
            "unrestricted",
            "git_commit",
            &json!({"message": "Move the idea", "all": true}),
        )
        .unwrap();
        assert_eq!(committed["committed"], true, "{committed}");
        let log = call(root, "unrestricted", "git_log", &json!({"limit": 1})).unwrap();
        assert_eq!(log["entries"].as_array().unwrap().len(), 1, "{log}");
        let status = call(root, "unrestricted", "git_status", &json!({})).unwrap();
        assert_eq!(status["clean"], true, "{status}");
        let blame = call(
            root,
            "unrestricted",
            "git_blame",
            &json!({"path": "Home.md"}),
        )
        .unwrap();
        assert_eq!(blame["ranges"].as_array().unwrap().len(), 1, "{blame}");
        let full = call(
            root,
            "unrestricted",
            "git_blame",
            &json!({"path": "Home.md", "detail": "full"}),
        )
        .unwrap();
        assert_eq!(full["lines"].as_array().unwrap().len(), 1, "{full}");
    }

    pub(crate) fn error_parameter(error: &McpMethodError) -> Option<String> {
        match error {
            McpMethodError::Tool {
                structured: Some(structured),
                ..
            } => structured["error"]["parameter"]
                .as_str()
                .map(str::to_string),
            _ => None,
        }
    }

    #[test]
    fn per_write_commits_name_the_grant_and_profile_or_fall_back() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        git(root, &["init", "--quiet"]);
        git(root, &["config", "user.name", "Test"]);
        git(root, &["config", "user.email", "test@example.com"]);
        let paths = VaultPaths::new(root);
        vulcan_core::paths::initialize_vulcan_dir(&paths).unwrap();
        std::fs::write(
            paths.config_file(),
            "[git]\nauto_commit = true\nmessage = \"{action} by {grant} as {profile}\"\n",
        )
        .unwrap();
        std::fs::write(root.join(".gitignore"), ".vulcan/\n").unwrap();
        std::fs::write(root.join("Home.md"), "# Home\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "--quiet", "-m", "seed"]);
        vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();

        let authority =
            crate::mcp_authority::McpAuthority::new(&paths, Some("unrestricted")).unwrap();
        let client = crate::mcp_authority::McpClientAttribution {
            grant_name: Some("nightly".into()),
            ..Default::default()
        };
        let created = authority
            .call_tool(
                &client,
                "note_create",
                json!({"path": "Made.md", "body": "made\n"})
                    .as_object()
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(
            created["structuredContent"]["commit"]["status"], "committed",
            "{created}"
        );
        let subject = || {
            git_stdout(root, &["log", "-1", "--format=%s"])
                .trim()
                .to_string()
        };
        assert!(
            subject().ends_with("by nightly as unrestricted"),
            "{}",
            subject()
        );

        // A write outside MCP has no grant; without a profile it falls back
        // to the default.
        std::fs::write(root.join("Home.md"), "# Home, edited\n").unwrap();
        crate::commit::AutoCommitPolicy::for_mutation(&paths, false)
            .commit(
                &paths,
                "edit",
                &["Home.md".to_string()],
                None,
                vulcan_core::Verbosity::Quiet,
            )
            .unwrap();
        assert_eq!(subject(), "edit by local as unrestricted");
    }

    #[test]
    fn git_commit_takes_named_paths_or_everything_and_names_the_client() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        git(root, &["init", "--quiet"]);
        // Vulcan's own commits read the repository's identity, not this
        // helper's: CI runners have no global one.
        git(root, &["config", "user.name", "Test"]);
        git(root, &["config", "user.email", "test@example.com"]);
        let paths = VaultPaths::new(root);
        vulcan_core::paths::initialize_vulcan_dir(&paths).unwrap();
        std::fs::write(root.join(".gitignore"), ".vulcan/\n").unwrap();
        std::fs::write(root.join("Home.md"), "See [[Inbox/Idea]].\n").unwrap();
        std::fs::create_dir_all(root.join("Inbox")).unwrap();
        std::fs::write(root.join("Inbox/Idea.md"), "# Idea\n").unwrap();
        std::fs::write(root.join("Other.md"), "# Other\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "--quiet", "-m", "seed"]);
        vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();

        let authority =
            crate::mcp_authority::McpAuthority::new(&paths, Some("unrestricted")).unwrap();
        let mut client = crate::mcp_authority::McpClientAttribution::default();
        client.record_implementation(Some(&json!({"name": "Agent\nX", "version": "2"})));
        client.oauth_client_id = Some("https://client.example/".into());
        let call = |name: &str, arguments: Value| {
            authority
                .call_tool(&client, name, arguments.as_object().unwrap())
                .map(|result| result["structuredContent"].clone())
        };

        let unnamed = call("git_commit", json!({"message": "What?"})).unwrap_err();
        assert_eq!(error_parameter(&unnamed).as_deref(), Some("paths"));

        // The move changes three files; another writer changes a fourth.
        call(
            "note_move",
            json!({"note": "Inbox/Idea", "destination": "Projects/Idea", "no_commit": true}),
        )
        .unwrap();
        std::fs::write(root.join("Other.md"), "# Other, edited elsewhere\n").unwrap();

        let committed = call(
            "git_commit",
            json!({"message": "Move the idea", "paths": ["Home.md", "Inbox/Idea.md", "Projects/Idea.md"]}),
        )
        .unwrap();
        assert_eq!(committed["committed"], true, "{committed}");
        assert_eq!(
            committed["files"],
            json!(["Home.md", "Inbox/Idea.md", "Projects/Idea.md"]),
            "{committed}"
        );
        let body = git_stdout(root, &["log", "-1", "--format=%B"]);
        assert!(body.starts_with("Move the idea\n\n"), "{body}");
        for trailer in [
            "Vulcan-MCP-Client: Agent X 2",
            "Vulcan-MCP-Client-Id: https://client.example/",
            "Vulcan-MCP-Profile: unrestricted",
        ] {
            assert!(body.contains(trailer), "{body}");
        }
        assert_eq!(
            git_stdout(root, &["status", "--porcelain"]).trim(),
            "M Other.md"
        );
        let rest = call("git_commit", json!({"message": "The rest", "all": true})).unwrap();
        assert_eq!(rest["files"], json!(["Other.md"]), "{rest}");
        let both = call(
            "git_commit",
            json!({"message": "x", "all": true, "paths": ["a.md"]}),
        )
        .unwrap_err();
        assert_eq!(error_parameter(&both).as_deref(), Some("all"));
    }

    #[test]
    fn writes_say_whether_and_how_their_change_was_committed() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        git(root, &["init", "--quiet"]);
        // Vulcan's own commits read the repository's identity, not this
        // helper's: CI runners have no global one.
        git(root, &["config", "user.name", "Test"]);
        git(root, &["config", "user.email", "test@example.com"]);
        std::fs::write(root.join("Home.md"), "# Home\n").unwrap();
        git(root, &["add", "Home.md"]);
        git(root, &["commit", "--quiet", "-m", "home"]);

        let uncommitted = append(root, "first");
        assert_eq!(
            uncommitted["commit"]["status"], "uncommitted",
            "{uncommitted}"
        );

        std::fs::create_dir_all(root.join(".vulcan")).unwrap();
        std::fs::write(
            root.join(".vulcan/config.toml"),
            "[git]\nauto_commit = true\nstrategy = \"batched\"\n",
        )
        .unwrap();
        assert_eq!(append(root, "second")["commit"]["status"], "batched");

        std::fs::write(
            root.join(".vulcan/config.toml"),
            "[git]\nauto_commit = true\n",
        )
        .unwrap();
        std::fs::write(root.join(".gitignore"), ".vulcan/\n").unwrap();
        let committed = append(root, "third");
        assert_eq!(committed["commit"]["status"], "committed", "{committed}");
        assert_eq!(
            committed["commit"]["sha"].as_str(),
            crate::commit::head_revision(root).as_deref()
        );

        // A commit that fails after the write leaves the write reported as
        // done, with the reason it is not committed.
        let hook = root.join(".git/hooks/pre-commit");
        std::fs::write(&hook, "#!/bin/sh\necho 'no author identity' >&2\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let head = crate::commit::head_revision(root);
        let failed = append(root, "fourth");
        assert_eq!(failed["commit"]["status"], "uncommitted", "{failed}");
        let detail = failed["commit"]["detail"].as_str().unwrap();
        assert!(
            detail.contains("written, but committing it failed"),
            "{detail}"
        );
        assert!(std::fs::read_to_string(root.join("Home.md"))
            .unwrap()
            .contains("fourth"));
        assert_eq!(crate::commit::head_revision(root), head);
    }
}

#[cfg(test)]
mod obs_tests;
