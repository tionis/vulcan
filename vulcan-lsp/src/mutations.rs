//! Renames and moves (`docs/specs/editor-integration.md`, "Mutation
//! contract"), run on the writer thread.
//!
//! A plan splits into closed files, published as one journaled batch, and
//! open documents, edited through `workspace/applyEdit`. The disk side goes
//! first because the server can undo it exactly: when the editor rejects its
//! part, the inverse batch restores every file still holding the planned
//! bytes and leaves files edited since alone.

use crate::convert;
use crate::handlers::{self, ResponseFailure};
use crossbeam_channel::{bounded, Sender};
use lsp_server::{ErrorCode, Message, Request, RequestId, Response};
use lsp_types as lsp;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use vulcan_app::collab::moves::MoveGuard;
use vulcan_app::editor::{
    inverse_changes, EditorEditPlan, EditorMove, EditorSession, EditorTemplatePlacement,
};

/// How long the server waits for the client to apply an edit.
const APPLY_EDIT_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a client rename may go unreported before the server looks on
/// disk whether it happened (the co-editors' process waits as long).
const CLIENT_RENAME_WAIT: Duration = Duration::from_secs(30);

/// Commands served through `workspace/executeCommand`.
pub(crate) const COMMANDS: &[&str] = &[
    "vulcan.scan",
    "vulcan.note.move",
    "vulcan.note.create",
    "vulcan.task.toggle",
    "vulcan.periodic.open",
    "vulcan.template.insert",
    "vulcan.capture",
    "vulcan.section.extract",
    "vulcan.metabind.set",
    "vulcan.metabind.press",
    "vulcan.live.start",
    "vulcan.live.stop",
];

/// Server-to-client requests whose responses someone awaits.
pub(crate) struct ClientChannel {
    sender: Sender<Message>,
    next_id: AtomicI32,
    waiting: Mutex<HashMap<RequestId, Sender<Response>>>,
}

impl ClientChannel {
    pub(crate) fn new(sender: Sender<Message>) -> Self {
        Self {
            sender,
            next_id: AtomicI32::new(0),
            waiting: Mutex::new(HashMap::new()),
        }
    }

    /// Send a request without waiting for its response.
    pub(crate) fn send_request(&self, method: &str, params: Value) -> RequestId {
        let id = RequestId::from(format!(
            "vulcan/{}",
            self.next_id.fetch_add(1, Ordering::SeqCst) + 1
        ));
        let _ = self.sender.send(Message::Request(Request::new(
            id.clone(),
            method.to_string(),
            params,
        )));
        id
    }

    /// Send a request and wait for its response.
    fn call(&self, method: &str, params: Value) -> Option<Response> {
        self.call_within(method, params, APPLY_EDIT_TIMEOUT)
    }

    /// Send a request and wait up to `timeout` for its response.
    pub(crate) fn call_within(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Option<Response> {
        let (sender, receiver) = bounded(1);
        let id = RequestId::from(format!(
            "vulcan/{}",
            self.next_id.fetch_add(1, Ordering::SeqCst) + 1
        ));
        lock(&self.waiting).insert(id.clone(), sender);
        let _ = self.sender.send(Message::Request(Request::new(
            id.clone(),
            method.to_string(),
            params,
        )));
        let response = receiver.recv_timeout(timeout).ok();
        lock(&self.waiting).remove(&id);
        response
    }

    /// Hand a client response to its waiter; returns it when nobody waits.
    pub(crate) fn deliver(&self, response: Response) -> Option<Response> {
        match lock(&self.waiting).remove(&response.id) {
            Some(waiter) => {
                let _ = waiter.send(response);
                None
            }
            None => Some(response),
        }
    }

    fn respond(&self, response: Response) {
        let _ = self.sender.send(Message::Response(response));
    }

    pub(crate) fn notify(&self, method: &str, params: Value) {
        let _ = self
            .sender
            .send(Message::Notification(lsp_server::Notification::new(
                method.to_string(),
                params,
            )));
    }

    pub(crate) fn show_message(&self, typ: lsp::MessageType, message: &str) {
        self.notify(
            "window/showMessage",
            json!({ "type": typ, "message": message }),
        );
    }

    fn show_error(&self, message: &str) {
        let _ = self
            .sender
            .send(Message::Notification(lsp_server::Notification::new(
                "window/showMessage".to_string(),
                json!({ "type": 1, "message": message }),
            )));
    }
}

/// What the client can do with a workspace edit.
#[derive(Debug, Clone, Copy)]
pub(crate) struct EditSupport {
    /// `workspace/applyEdit` with versioned `documentChanges`.
    pub(crate) versioned_edits: bool,
    pub(crate) rename_files: bool,
    pub(crate) show_document: bool,
}

impl From<&lsp::ClientCapabilities> for EditSupport {
    fn from(capabilities: &lsp::ClientCapabilities) -> Self {
        let workspace = capabilities.workspace.as_ref();
        let edit = workspace.and_then(|workspace| workspace.workspace_edit.as_ref());
        Self {
            // Resource operations only exist inside `documentChanges`, so a
            // client listing them supports it even without saying so
            // (Neovim does this).
            versioned_edits: workspace.and_then(|workspace| workspace.apply_edit) == Some(true)
                && edit.is_some_and(|edit| {
                    edit.document_changes == Some(true)
                        || edit
                            .resource_operations
                            .as_ref()
                            .is_some_and(|operations| !operations.is_empty())
                }),
            rename_files: edit
                .and_then(|edit| edit.resource_operations.as_ref())
                .is_some_and(|operations| operations.contains(&lsp::ResourceOperationKind::Rename)),
            show_document: capabilities
                .window
                .as_ref()
                .and_then(|window| window.show_document.as_ref())
                .is_some_and(|show| show.support),
        }
    }
}

/// Client renames announced with `willRenameFiles`, finished once the
/// rename happened (`didRenameFiles`).
pub(crate) type PendingRenames = Arc<Mutex<HashMap<(String, String), PendingRename>>>;

/// A client rename's plan, published once it happened, and the co-edited
/// note's guard (web co-editing design §9.4), told whether it moved.
pub(crate) struct PendingRename {
    plan: EditorEditPlan,
    guard: MoveGuard,
    since: Instant,
}

/// Renames (from, to) the server is asking the editor to perform right now.
/// Editors that announce file renames to servers (Helix's `move_path` sends
/// `willRenameFiles` and waits for the answer) would otherwise wait on the
/// writer thread, which is waiting for the editor.
pub(crate) type ExpectedRenames = Arc<Mutex<HashSet<(String, String)>>>;

/// Everything the writer needs to run a mutation.
pub(crate) struct MutationContext {
    pub(crate) client: Arc<ClientChannel>,
    pub(crate) support: EditSupport,
    pub(crate) pending: PendingRenames,
    pub(crate) expected: ExpectedRenames,
    /// Notes moved by the last mutation (source, destination), reported
    /// in the next `vulcan/indexChanged`.
    pub(crate) moved: Mutex<Vec<(String, String)>>,
}

/// Answer a mutating request. `session` is a snapshot from when it arrived.
pub(crate) fn handle(context: &MutationContext, session: &EditorSession, request: Request) {
    let id = request.id.clone();
    let result = match request.method.as_str() {
        "textDocument/rename" => {
            match params::<lsp::RenameParams>(request)
                .and_then(|params| plan_rename(session, &params))
                .and_then(|plan| check_support(context, &plan).map(|()| plan))
            {
                Ok(plan) => {
                    // Answer before editing: some clients (Helix) wait for the
                    // rename's answer without handling other requests, so the
                    // `workspace/applyEdit` must come after it. Everything is
                    // applied through that edit; the answer carries nothing.
                    context
                        .client
                        .respond(Response::new_ok(id, json!({ "documentChanges": [] })));
                    if let Err(failure) = execute(context, session, &plan) {
                        context
                            .client
                            .show_error(&format!("Rename failed: {}", failure.message));
                    }
                    return;
                }
                Err(failure) => Err(failure),
            }
        }
        "workspace/willRenameFiles" => params::<lsp::RenameFilesParams>(request)
            .and_then(|params| will_rename(context, session, &params)),
        "workspace/executeCommand" => params::<lsp::ExecuteCommandParams>(request)
            .and_then(|params| execute_command(context, session, &params)),
        method => Err(ResponseFailure {
            code: ErrorCode::MethodNotFound as i32,
            message: format!("unsupported method {method}"),
            kind: "invalid_request".to_string(),
        }),
    };
    context.client.respond(match result {
        Ok(value) => Response::new_ok(id, value),
        Err(failure) => {
            crate::server::failure_response(id, failure.code, failure.message, &failure.kind)
        }
    });
}

/// Publish the closed-file rewrites planned for a client rename that has
/// now happened.
pub(crate) fn apply_pending(
    context: &MutationContext,
    session: &EditorSession,
    from: &str,
    to: &str,
) -> Option<String> {
    let pending = lock(&context.pending).remove(&(from.to_string(), to.to_string()))?;
    // The co-editors follow the note before its links are rewritten.
    pending.guard.finish(true);
    let plan = pending.plan;
    session
        .apply_disk_changes(&plan.disk, &BTreeMap::new())
        .err()
        .map(|error| format!("Rewriting links after renaming {from} failed: {error}"))
}

/// Refuse a plan the editor cannot carry out.
fn check_support(context: &MutationContext, plan: &EditorEditPlan) -> Result<(), ResponseFailure> {
    let needs_editor = !plan.open.is_empty() || plan.editor_rename.is_some();
    if needs_editor && !context.support.versioned_edits {
        return Err(conflict(
            "the editor cannot apply versioned workspace edits; close the affected notes first"
                .to_string(),
        ));
    }
    if plan.editor_rename.is_some() && !context.support.rename_files {
        return Err(conflict(
            "the editor cannot rename files; close the note before moving it".to_string(),
        ));
    }
    Ok(())
}

/// Plan a `textDocument/rename` and check it against the permissions.
fn plan_rename(
    session: &EditorSession,
    params: &lsp::RenameParams,
) -> Result<EditorEditPlan, ResponseFailure> {
    let position = &params.text_document_position;
    let path = vault_path(session, &position.text_document.uri)?;
    let plan = session.plan_rename(
        &path,
        convert::position(position.position),
        &params.new_name,
    )?;
    session.authorize_plan(&plan)?;
    Ok(plan)
}

fn will_rename(
    context: &MutationContext,
    session: &EditorSession,
    params: &lsp::RenameFilesParams,
) -> Result<Value, ResponseFailure> {
    let renames = params
        .files
        .iter()
        .filter_map(|rename| {
            Some(EditorMove {
                from: handlers::vault_path(session, &rename.old_uri.parse().ok()?)?,
                to: handlers::vault_path(session, &rename.new_uri.parse().ok()?)?,
            })
        })
        .collect::<Vec<_>>();
    finish_unreported_renames(context, session);
    // Co-edited notes flush before the plan reads them, and their editors
    // get ready to follow the rename.
    let guards = session.prepare_client_renames(&renames)?;
    let planned = session.plan_client_renames(&renames).and_then(|plans| {
        plans
            .iter()
            .try_for_each(|plan| session.authorize_plan(plan))
            .map(|()| plans)
    });
    let changes = planned.map_err(ResponseFailure::from).and_then(|plans| {
        plans
            .iter()
            .map(|plan| document_changes(session, plan))
            .collect::<Result<Vec<_>, _>>()
            .map(|changes| (plans, changes))
    });
    let (plans, changes) = match changes {
        Ok(planned) => planned,
        Err(failure) => {
            for guard in guards {
                guard.finish(false);
            }
            return Err(failure);
        }
    };
    let mut pending = lock(&context.pending);
    for (plan, guard) in plans.into_iter().zip(guards) {
        let Some(moved) = plan.moved.clone() else {
            guard.finish(false);
            continue;
        };
        if let Some(earlier) = pending.insert(
            (moved.from, moved.to),
            PendingRename {
                plan,
                guard,
                since: Instant::now(),
            },
        ) {
            earlier.guard.finish(false);
        }
    }
    let changes = changes.into_iter().flatten().collect::<Vec<_>>();
    // The client applies these edits itself, then renames the files.
    Ok(json!({ "documentChanges": changes }))
}

/// Client renames the editor announced and never reported: each finishes
/// as the disk says, so a co-edited note is not held back any longer.
fn finish_unreported_renames(context: &MutationContext, session: &EditorSession) {
    let mut pending = lock(&context.pending);
    let stale = pending
        .iter()
        .filter(|(_, rename)| rename.since.elapsed() >= CLIENT_RENAME_WAIT)
        .map(|(key, _)| key.clone())
        .collect::<Vec<_>>();
    for (from, to) in stale {
        if let Some(rename) = pending.remove(&(from.clone(), to.clone())) {
            rename.guard.finish_as_found(session.paths(), &from, &to);
        }
    }
}

#[allow(clippy::too_many_lines)] // one arm per command
fn execute_command(
    context: &MutationContext,
    session: &EditorSession,
    params: &lsp::ExecuteCommandParams,
) -> Result<Value, ResponseFailure> {
    let argument = params.arguments.first().cloned().unwrap_or(Value::Null);
    let command = params.command.as_str();
    let text = |name: &str| {
        argument[name]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| invalid(format!("{command} needs a `{name}` string argument")))
    };
    let document = |name: &str| text(name).map(|value| document_argument(session, value));
    // A position is an LSP `position`, or 1-based `lineNumber` and
    // `columnNumber` (characters), which keybinding-driven editors can
    // fill in from the cursor (Helix's `%{cursor_line}`).
    let position =
        |path: &str| -> Result<Option<vulcan_core::editor::TextPosition>, ResponseFailure> {
            if argument["position"].is_object() {
                let position =
                    serde_json::from_value::<lsp::Position>(argument["position"].clone())
                        .map_err(|error| invalid(error.to_string()))?;
                return Ok(Some(convert::position(position)));
            }
            let Some(line) = argument["lineNumber"].as_u64() else {
                return Ok(None);
            };
            let column = argument["columnNumber"].as_u64().unwrap_or(1);
            let number = |value: u64| u32::try_from(value).unwrap_or(u32::MAX);
            session
                .position_at_line_column(path, number(line), number(column))
                .map(Some)
                .ok_or_else(|| invalid(format!("{command}: line {line} is not in {path}")))
        };
    if command == "vulcan.scan" {
        let full = argument["full"].as_bool() == Some(true);
        let summary = session.rescan(full)?;
        return Ok(json!({ "action": "scan", "full": full, "summary": summary }));
    }
    let plan = match command {
        "vulcan.note.move" => session.plan_note_move(&document("from")?, &text("to")?)?,
        "vulcan.periodic.open" => session.plan_periodic_open(
            argument["period"].as_str().unwrap_or("daily"),
            argument["date"].as_str(),
        )?,
        "vulcan.template.insert" => {
            let path = document("path")?;
            let placement = match (position(&path)?, argument["mode"].as_str()) {
                (Some(position), _) => EditorTemplatePlacement::At(position),
                (None, Some("prepend")) => EditorTemplatePlacement::Prepend,
                (None, None | Some("append")) => EditorTemplatePlacement::Append,
                (None, Some(mode)) => return Err(invalid(format!("unknown insert mode {mode}"))),
            };
            session.plan_template_insert(&path, &text("template")?, placement)?
        }
        "vulcan.note.create" => session.plan_note_create(&text("path")?)?,
        "vulcan.section.extract" => {
            let path = document("path")?;
            let position = position(&path)?.ok_or_else(|| {
                invalid(format!(
                    "{command} needs a `position` or `lineNumber` argument"
                ))
            })?;
            session.plan_extract_section(&path, position)?
        }
        "vulcan.capture" => session.plan_capture(&text("text")?)?,
        "vulcan.metabind.set" => {
            let value = text("value").map_err(|_| {
                invalid(format!(
                    "{command} needs a `value`; vulcan.nvim and vulcan.vim ask for one"
                ))
            })?;
            session.plan_metabind_set(&document("path")?, &text("target")?, &value)?
        }
        "vulcan.metabind.press" => {
            let selector = match (argument["button"].as_str(), argument["line"].as_u64()) {
                (Some(id), _) => vulcan_app::metabind::ButtonSelector::Id(id.to_string()),
                (None, Some(line)) => vulcan_app::metabind::ButtonSelector::Line(
                    usize::try_from(line).map_err(|error| invalid(error.to_string()))?,
                ),
                (None, None) => {
                    return Err(invalid(format!(
                        "{command} needs a `button` id or a (1-based) `line`"
                    )))
                }
            };
            session.plan_metabind_press(
                &document("path")?,
                &selector,
                argument["dryRun"].as_bool() == Some(true),
            )?
        }
        "vulcan.task.toggle" => {
            let line = argument["line"]
                .as_u64()
                .or_else(|| argument["lineNumber"].as_u64()?.checked_sub(1))
                .and_then(|line| u32::try_from(line).ok())
                .ok_or_else(|| {
                    invalid(format!(
                        "{command} needs a `line` (0-based) or `lineNumber` (1-based) argument"
                    ))
                })?;
            let today = argument["today"].as_str().map_or_else(
                vulcan_app::periodic::current_local_date_string,
                str::to_string,
            );
            session.plan_task_toggle(&document("path")?, line, &today)?
        }
        command => return Err(invalid(format!("unknown command {command}"))),
    };
    session.authorize_plan(&plan)?;
    // People with the moved note open in the web app, counted before their
    // editors follow it.
    let live_editors = plan.moved.as_ref().map_or(0, |moved| {
        vulcan_app::collab::moves::live_editors(session.paths(), &moved.from)
    });
    if argument["dryRun"].as_bool() == Some(true) {
        return Ok(report(&plan, true, live_editors));
    }
    execute(context, session, &plan)?;
    let shown = match command {
        "vulcan.note.create" => plan.disk.first().map(|change| change.path.clone()),
        "vulcan.periodic.open" => plan.report["path"].as_str().map(str::to_string),
        _ => None,
    };
    if context.support.show_document {
        if let Some(uri) = shown.and_then(|path| handlers::uri(session, &path)) {
            context.client.send_request(
                "window/showDocument",
                json!({ "uri": uri.to_string(), "takeFocus": true }),
            );
        }
    }
    Ok(report(&plan, false, live_editors))
}

/// Apply a plan: the disk batch, then the editor's part, undoing the disk
/// batch when the editor rejects.
fn execute(
    context: &MutationContext,
    session: &EditorSession,
    plan: &EditorEditPlan,
) -> Result<(), ResponseFailure> {
    check_support(context, plan)?;
    // A co-edited note flushes first, and its editors follow the move (web
    // co-editing design §9.4). Text they had not saved makes the planned
    // preimage stale, so the move then fails and can be retried.
    let guard = plan
        .moved
        .as_ref()
        .map(|moved| {
            vulcan_app::collab::moves::before_move(session.paths(), &moved.from, &moved.to)
        })
        .transpose()?;
    let result = apply_plan(context, session, plan);
    if let Some(guard) = guard {
        guard.finish(result.is_ok());
    }
    result
}

fn apply_plan(
    context: &MutationContext,
    session: &EditorSession,
    plan: &EditorEditPlan,
) -> Result<(), ResponseFailure> {
    let needs_editor = !plan.open.is_empty() || plan.editor_rename.is_some();
    session.apply_disk_changes(&plan.disk, &plan.disk_renames)?;
    let record_move = || {
        if let Some(moved) = &plan.moved {
            lock(&context.moved).push((moved.from.clone(), moved.to.clone()));
        }
    };
    if !needs_editor {
        record_move();
        return Ok(());
    }

    let edit = json!({ "documentChanges": document_changes(session, plan)? });
    // Not every editor creates missing folders for a `RenameFile` (Vim's
    // rename() does not), so make the destination's folder exist first.
    let created_folder = plan
        .editor_rename
        .as_ref()
        .and_then(|rename| create_parent(session, &rename.to));
    let expected = plan
        .editor_rename
        .as_ref()
        .map(|rename| (rename.from.clone(), rename.to.clone()));
    if let Some(pair) = &expected {
        lock(&context.expected).insert(pair.clone());
    }
    let response = context.client.call(
        "workspace/applyEdit",
        json!({ "label": label(plan), "edit": edit }),
    );
    if let Some(pair) = &expected {
        lock(&context.expected).remove(pair);
    }
    let applied = response
        .and_then(|response| response.response_result.ok())
        .is_some_and(|result| result["applied"] == json!(true))
        // Some editors report success for a rename that failed.
        && plan
            .editor_rename
            .as_ref()
            .is_none_or(|rename| renamed_on_disk(session, rename));
    if !applied {
        if let Some((parent, topmost)) = created_folder {
            remove_created_folders(&parent, &topmost);
        }
        let (inverse, renames) = inverse_changes(&plan.disk, &plan.disk_renames);
        let restored = plan
            .disk
            .iter()
            .map(|change| change.path.clone())
            .collect::<Vec<_>>();
        return Err(match session.apply_disk_changes(&inverse, &renames) {
            Ok(()) => ResponseFailure {
                code: ErrorCode::RequestFailed as i32,
                message: format!(
                    "the editor rejected the edit; the vault was restored ({})",
                    restored.join(", ")
                ),
                kind: "conflict".to_string(),
            },
            Err(error) => ResponseFailure {
                code: ErrorCode::RequestFailed as i32,
                message: format!(
                    "the editor rejected the edit, and restoring the vault failed because a file \
                     changed meanwhile ({error}); run `vulcan doctor`. Changed: {}",
                    restored.join(", ")
                ),
                kind: "conflict".to_string(),
            },
        });
    }
    if let Some(rename) = &plan.editor_rename {
        // The editor moved the file; keep its identity in the index.
        let renames = HashMap::from([(rename.to.clone(), rename.from.clone())]);
        session.scan_changed(&[], &renames)?;
    }
    record_move();
    Ok(())
}

/// The vault path a command's document argument names: a file URI, a vault
/// path, or a filesystem path (absolute, `~/`, or relative to the vault
/// root), as editors without a plugin layer pass the current buffer (Helix's
/// `%{buffer_name}` is relative to its working directory, usually the vault).
fn document_argument(session: &EditorSession, value: String) -> String {
    if let Some(path) = value
        .parse::<lsp::Uri>()
        .ok()
        .and_then(|uri| handlers::vault_path(session, &uri))
    {
        return path;
    }
    let home = || {
        ["HOME", "USERPROFILE"]
            .into_iter()
            .filter_map(std::env::var_os)
            .find(|home| !home.is_empty())
            .map(std::path::PathBuf::from)
    };
    let path = match value.strip_prefix("~/").zip(home()) {
        Some((rest, home)) => home.join(rest),
        None => std::path::PathBuf::from(&value),
    };
    if path.is_absolute() {
        if let Some(path) =
            convert::file_uri(&path).and_then(|uri| handlers::vault_path(session, &uri))
        {
            return path;
        }
    }
    if cfg!(windows) {
        value.replace('\\', "/")
    } else {
        value
    }
}

/// Create the missing folders above `path` (vault-relative). Returns the
/// parent folder and the topmost folder created, so a failed move can
/// remove them again.
fn create_parent(
    session: &EditorSession,
    path: &str,
) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let parent = session
        .paths()
        .vault_root()
        .join(path)
        .parent()?
        .to_path_buf();
    let mut topmost = None;
    let mut ancestor = parent.as_path();
    while !ancestor.exists() {
        topmost = Some(ancestor.to_path_buf());
        ancestor = ancestor.parent()?;
    }
    std::fs::create_dir_all(&parent).ok()?;
    topmost.map(|topmost| (parent, topmost))
}

/// Remove the folders `create_parent` made, deepest first, stopping at
/// the first that is not empty.
fn remove_created_folders(parent: &std::path::Path, topmost: &std::path::Path) {
    let mut folder = parent;
    while std::fs::remove_dir(folder).is_ok() && folder != topmost {
        let Some(next) = folder.parent() else {
            return;
        };
        folder = next;
    }
}

/// Whether the editor's rename of an open note happened.
fn renamed_on_disk(session: &EditorSession, rename: &EditorMove) -> bool {
    let root = session.paths().vault_root();
    root.join(&rename.to).exists() && !root.join(&rename.from).exists()
}

/// The plan's editor part as LSP `documentChanges`: versioned text edits,
/// then the rename of a moved open document.
fn document_changes(
    session: &EditorSession,
    plan: &EditorEditPlan,
) -> Result<Vec<Value>, ResponseFailure> {
    let uri = |path: &str| {
        handlers::uri(session, path)
            .map(|uri| uri.to_string())
            .ok_or_else(|| invalid(format!("{path} has no file URI")))
    };
    let mut changes = Vec::new();
    for document in &plan.open {
        let edits = document
            .edits
            .iter()
            .map(|edit| {
                json!({
                    "range": convert::lsp_range(edit.range),
                    "newText": edit.new_text,
                })
            })
            .collect::<Vec<_>>();
        changes.push(json!({
            "textDocument": { "uri": uri(&document.path)?, "version": document.version },
            "edits": edits,
        }));
    }
    if let Some(rename) = &plan.editor_rename {
        changes.push(json!({
            "kind": "rename",
            "oldUri": uri(&rename.from)?,
            "newUri": uri(&rename.to)?,
        }));
    }
    Ok(changes)
}

fn report(plan: &EditorEditPlan, dry_run: bool, live_editors: usize) -> Value {
    let mut editor = plan
        .open
        .iter()
        .map(|document| document.path.clone())
        .collect::<Vec<_>>();
    if let Some(rename) = &plan.editor_rename {
        editor.push(rename.from.clone());
    }
    editor.sort();
    editor.dedup();
    json!({
        "dryRun": dry_run,
        "action": plan.action,
        "report": plan.report,
        "disk": plan.disk.iter().map(|change| &change.path).collect::<Vec<_>>(),
        "editor": editor,
        "moved": plan.moved,
        "liveEditors": live_editors,
    })
}

fn label(plan: &EditorEditPlan) -> String {
    match &plan.moved {
        Some(moved) => format!("Move {} to {}", moved.from, moved.to),
        None => match plan.action {
            "rename_heading" => "Rename heading".to_string(),
            "rename_block_ref" => "Rename block id".to_string(),
            "toggle_task" => "Toggle task".to_string(),
            "create_note" => "Create note".to_string(),
            "capture" => "Capture to inbox".to_string(),
            "periodic_open" => "Create periodic note".to_string(),
            "template_insert" => "Insert template".to_string(),
            action => action.to_string(),
        },
    }
}

fn vault_path(session: &EditorSession, uri: &lsp::Uri) -> Result<String, ResponseFailure> {
    handlers::vault_path(session, uri)
        .ok_or_else(|| invalid("the document is outside the vault".to_string()))
}

fn invalid(message: String) -> ResponseFailure {
    ResponseFailure {
        code: ErrorCode::InvalidParams as i32,
        message,
        kind: "invalid_request".to_string(),
    }
}

fn conflict(message: String) -> ResponseFailure {
    ResponseFailure {
        code: ErrorCode::RequestFailed as i32,
        message,
        kind: "conflict".to_string(),
    }
}

fn params<P: serde::de::DeserializeOwned>(request: Request) -> Result<P, ResponseFailure> {
    serde_json::from_value(request.params).map_err(|error| invalid(error.to_string()))
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::COMMANDS;

    #[test]
    fn helix_keybindings_run_advertised_commands() {
        let config = include_str!("../../integrations/helix/config.toml");
        let used = config
            .split(":lsp-workspace-command ")
            .skip(1)
            .filter_map(|rest| rest.split_whitespace().next())
            .map(|command| command.trim_end_matches(['\'', '"']))
            .collect::<Vec<_>>();
        assert!(used.len() >= 5, "{used:?}");
        for command in used {
            assert!(
                COMMANDS.contains(&command),
                "{command} is not a server command"
            );
        }
    }
}
