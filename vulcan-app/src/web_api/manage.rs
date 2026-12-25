//! The web app's note management (`docs/specs/web-app.md` §8, roadmaps
//! 14.2 and 14.3): creating, moving, deleting and restoring notes and
//! capturing into the inbox, each a JSON `POST` that takes `dry_run`, plus
//! the template list the create form offers.
//!
//! Every write goes through the reader's profile: a note outside its read
//! paths answers exactly as a missing one (404 `not_found`), and one it may
//! read but not change is 403 `permission_denied`. A move needs the
//! profile's refactor grant on the note and write access to every file it
//! changes, link rewrites included; a delete needs `destructive`. The
//! writes themselves are the workflows the MCP tools and the CLI use
//! (template rendering, the rewrite journal, the ordinary-write lock,
//! auto-commit), so the app adds no write path of its own.

use serde::Deserialize;
use serde_json::{json, Value};
use vulcan_core::paths::{normalize_relative_input_path, RelativePathOptions};
use vulcan_core::{PermissionGuard as _, ProfilePermissionGuard, VaultPaths, Verbosity};

use super::WebApiResponse;
use crate::commit::AutoCommitPolicy;
use crate::mcp_protocol::{
    McpMethodError, McpNoteCreateArgs, McpNoteDeleteArgs, McpNoteMoveArgs, McpNoteSetArgs,
};

/// Whether `route` (with `method`) is one of the routes here.
pub(super) fn handles(method: &str, route: &str) -> bool {
    matches!(
        (method, route),
        ("GET", "templates")
            | (
                "POST",
                "notes/create" | "notes/move" | "notes/delete" | "notes/restore" | "inbox"
            )
    )
}

/// Answers one management request.
pub(super) fn handle(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    method: &str,
    route: &str,
    body: &[u8],
) -> WebApiResponse {
    let result = match (method, route) {
        ("GET", "templates") => templates(paths, guard),
        ("POST", route) => match parse_body(body) {
            Ok(body) => match route {
                "notes/create" => arguments(body).and_then(|args| create(paths, guard, args)),
                "notes/move" => arguments(body).and_then(|args| move_note(paths, guard, &args)),
                "notes/delete" => arguments(body).and_then(|args| delete(paths, guard, args)),
                "notes/restore" => arguments(body).and_then(|args| restore(paths, guard, args)),
                "inbox" => arguments(body).and_then(|args| inbox(paths, guard, &args)),
                _ => Err(refuse(404, "not_found", "no such route")),
            },
            Err(response) => Err(response),
        },
        _ => Err(refuse(404, "not_found", "no such route")),
    };
    match result {
        Ok(body) => WebApiResponse::ok(body),
        Err(refused) => *refused,
    }
}

/// A refused request's answer, boxed: it is large next to a body.
type Refused = Box<WebApiResponse>;

type Answer = Result<Value, Refused>;

fn refuse(status: u16, code: &str, message: impl Into<String>) -> Refused {
    Box::new(WebApiResponse::error(status, code, message))
}

fn parse_body(body: &[u8]) -> Result<Value, Refused> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(json!({}));
    }
    serde_json::from_slice(body).map_err(|error| {
        refuse(
            400,
            "invalid_argument",
            format!("the body is not JSON: {error}"),
        )
    })
}

fn arguments<T: serde::de::DeserializeOwned>(body: Value) -> Result<T, Refused> {
    serde_json::from_value(body).map_err(|error| refuse(400, "invalid_argument", error.to_string()))
}

/// The answer to a note that is missing or outside the read paths: the
/// same either way, so the reader cannot tell them apart.
fn absent(path: &str) -> Refused {
    refuse(404, "not_found", format!("no note `{path}`"))
}

fn denied(error: impl std::fmt::Display) -> Refused {
    refuse(403, "permission_denied", error.to_string())
}

/// A failed workflow: a conflict with what is on disk is 409, anything
/// else 500 with the workflow's message.
fn failed(error: &McpMethodError) -> Refused {
    let message = match error {
        McpMethodError::JsonRpc { message, .. } | McpMethodError::Tool { message, .. } => {
            message.as_str()
        }
    };
    let lower = message.to_ascii_lowercase();
    if lower.contains("already exists") || lower.contains("never overwrites") {
        refuse(409, "exists", message)
    } else if lower.contains("stale_content")
        || lower.contains("changed since")
        || lower.contains("concurrent")
    {
        refuse(409, "conflict", message)
    } else {
        refuse(500, "failed", message)
    }
}

/// A vault-relative Markdown path from the request, `.md` added.
fn note_path(input: &str) -> Result<String, Refused> {
    normalize_relative_input_path(
        input,
        RelativePathOptions {
            expected_extension: Some("md"),
            append_extension_if_missing: true,
        },
    )
    .map_err(|error| refuse(400, "invalid_argument", error.to_string()))
}

/// The indexed note at `input` that the reader may read, or
/// [`absent`].
pub(super) fn readable_note(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    input: &str,
) -> Result<String, Refused> {
    let path = note_path(input)?;
    let resolved = vulcan_core::resolve_note_reference(paths, &path).map_err(|_| absent(&path))?;
    if resolved.path != path || guard.check_read_path(&resolved.path).is_err() {
        return Err(absent(&path));
    }
    Ok(resolved.path)
}

/// A template the reader may use: those in `.vulcan/templates` (vault
/// machinery, not notes) and those in the vault's template folders that
/// the profile may read.
fn usable_templates(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
) -> Result<Vec<crate::templates::TemplateSummary>, Refused> {
    let report = crate::templates::build_template_list_report(paths)
        .map_err(|error| refuse(500, "failed", error.to_string()))?;
    Ok(report
        .templates
        .into_iter()
        .filter(|template| {
            template.path.starts_with(".vulcan/") || guard.check_read_path(&template.path).is_ok()
        })
        .collect())
}

/// `GET templates`: `{templates: [{name, source, path}]}`, the templates
/// the create form offers.
fn templates(paths: &VaultPaths, guard: &ProfilePermissionGuard) -> Answer {
    Ok(json!({ "templates": usable_templates(paths, guard)? }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateArgs {
    path: String,
    #[serde(default)]
    template: Option<String>,
    #[serde(default)]
    body: String,
    #[serde(default)]
    dry_run: bool,
}

/// `POST notes/create`: `{path, template?, body?, dry_run?}`. Answers
/// what `note_create` does: the note's path, and with `dry_run` what
/// would be created; never overwrites (409 `exists`).
fn create(paths: &VaultPaths, guard: &ProfilePermissionGuard, args: CreateArgs) -> Answer {
    let path = note_path(&args.path)?;
    guard.check_write_path(&path).map_err(denied)?;
    if let Some(name) = args.template.as_deref().filter(|name| !name.is_empty()) {
        if !usable_templates(paths, guard)?.iter().any(|template| {
            template.name == name || template.name.strip_suffix(".md") == Some(name)
        }) {
            return Err(refuse(404, "not_found", format!("no template `{name}`")));
        }
    }
    let args = McpNoteCreateArgs {
        path,
        body: args.body,
        template: args.template.filter(|name| !name.is_empty()),
        frontmatter: std::collections::BTreeMap::new(),
        check: false,
        dry_run: args.dry_run,
        no_commit: false,
    };
    let profile = guard.selection().name.clone();
    crate::mcp_notes::note_create(paths, guard, &profile, args).map_err(|error| failed(&error))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MoveArgs {
    path: String,
    destination: String,
    #[serde(default)]
    dry_run: bool,
}

/// `POST notes/move`: `{path, destination, dry_run?}`, a move or rename
/// that rewrites links to the note, as `note_move` reports it. The dry
/// run is the preview: the links each file would change. Rewritten files
/// the reader may not read are left out of the answer; a move that would
/// change a file the reader may not write is refused, naming only the
/// files the reader may read.
fn move_note(paths: &VaultPaths, guard: &ProfilePermissionGuard, args: &MoveArgs) -> Answer {
    let source = readable_note(paths, guard, &args.path)?;
    guard.check_refactor_path(&source).map_err(denied)?;
    let destination = note_path(&args.destination)?;
    guard.check_write_path(&destination).map_err(denied)?;
    if destination == source {
        return Err(refuse(
            400,
            "invalid_argument",
            "the destination is the note's own path",
        ));
    }
    let profile = guard.selection().name.clone();
    let plan_args = McpNoteMoveArgs {
        note: source.clone(),
        destination: destination.clone(),
        dry_run: true,
        no_commit: false,
    };
    let plan = crate::mcp_notes::note_move(paths, guard, &profile, &plan_args)
        .map_err(|error| failed(&error))?;
    let mut refused = Vec::new();
    let mut hidden_refused = false;
    for file in &plan.summary.rewritten_files {
        if guard.check_write_path(&file.path).is_err() {
            if guard.check_read_path(&file.path).is_ok() {
                refused.push(file.path.clone());
            } else {
                hidden_refused = true;
            }
        }
    }
    if !refused.is_empty() || hidden_refused {
        let mut named = refused.join("`, `");
        if !named.is_empty() {
            named = format!(" (`{named}`)");
        }
        return Err(refuse(
            403,
            "permission_denied",
            format!("the move would rewrite links in notes you may not change{named}"),
        ));
    }
    let report = if args.dry_run {
        plan
    } else {
        crate::mcp_notes::note_move(
            paths,
            guard,
            &profile,
            &McpNoteMoveArgs {
                dry_run: false,
                ..plan_args
            },
        )
        .map_err(|error| failed(&error))?
    };
    let mut body =
        serde_json::to_value(&report).map_err(|error| refuse(500, "failed", error.to_string()))?;
    if let Some(files) = body
        .get_mut("rewritten_files")
        .and_then(Value::as_array_mut)
    {
        files.retain(|file| {
            file["path"]
                .as_str()
                .is_some_and(|path| guard.check_read_path(path).is_ok())
        });
    }
    Ok(body)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteArgs {
    path: String,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    expected_hash: Option<String>,
}

/// `POST notes/delete`: `{path, dry_run?, expected_hash?}`, as
/// `note_delete` reports it: `backlinks` (those the reader may read) are
/// the links the delete leaves broken, which the dry run previews.
fn delete(paths: &VaultPaths, guard: &ProfilePermissionGuard, args: DeleteArgs) -> Answer {
    let path = readable_note(paths, guard, &args.path)?;
    guard.check_write_path(&path).map_err(denied)?;
    guard.check_destructive().map_err(denied)?;
    let profile = guard.selection().name.clone();
    let report = crate::mcp_notes::note_delete(
        paths,
        guard,
        &profile,
        McpNoteDeleteArgs {
            note: path,
            dry_run: args.dry_run,
            expected_hash: args.expected_hash,
            no_commit: false,
        },
    )
    .map_err(|error| failed(&error))?;
    serde_json::to_value(report).map_err(|error| refuse(500, "failed", error.to_string()))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RestoreArgs {
    path: String,
    commit: String,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    expected_hash: Option<String>,
}

/// `POST notes/restore`: `{path, commit, dry_run?, expected_hash?}`, the
/// note's content set back to its version at `commit` (a commit its
/// history lists) through `note_set`: `{path, commit, ...}` as `note_set`
/// reports it, whose dry run says whether the note `would_change`. Needs
/// write access and the Git permission; sent with the content hash read,
/// a note changed since is not overwritten (409).
fn restore(paths: &VaultPaths, guard: &ProfilePermissionGuard, args: RestoreArgs) -> Answer {
    let path = readable_note(paths, guard, &args.path)?;
    guard.check_write_path(&path).map_err(denied)?;
    super::history::require_git(paths, guard)?;
    let version = super::history::find_version(paths, guard, &path, &args.commit)?;
    let Some(content) = super::history::content_at(paths, &version)? else {
        return Err(refuse(
            400,
            "invalid_argument",
            "the note was deleted in that commit; restore an earlier version",
        ));
    };
    let profile = guard.selection().name.clone();
    let mut report = crate::mcp_notes::note_set(
        paths,
        guard,
        &profile,
        McpNoteSetArgs {
            note: path,
            content,
            preserve_frontmatter: false,
            check: false,
            expected_hash: args.expected_hash,
            dry_run: args.dry_run,
            no_commit: false,
        },
    )
    .map_err(|error| failed(&error))?;
    report["commit"] = json!(version.entry.commit);
    Ok(report)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InboxArgs {
    text: String,
    #[serde(default)]
    dry_run: bool,
}

/// `POST inbox`: `{text, dry_run?}`, a quick capture into the configured
/// inbox note as `vulcan inbox` does: `{path, appended}`, or with
/// `dry_run` `{path, dry_run, would_create}`.
fn inbox(paths: &VaultPaths, guard: &ProfilePermissionGuard, args: &InboxArgs) -> Answer {
    if args.text.trim().is_empty() {
        return Err(refuse(400, "invalid_argument", "the capture is empty"));
    }
    let path = crate::inbox::inbox_path(&vulcan_core::load_vault_config(paths).config.inbox)
        .map_err(|error| refuse(500, "failed", error.to_string()))?;
    guard.check_write_path(&path).map_err(denied)?;
    if args.dry_run {
        return Ok(json!({
            "path": path,
            "dry_run": true,
            "would_create": !paths.vault_root().join(&path).exists(),
        }));
    }
    let profile = guard.selection().name.clone();
    let path =
        crate::inbox::write_inbox_capture(paths, &args.text, Some(&profile), Verbosity::Quiet)
            .map_err(|error| refuse(500, "failed", error.to_string()))?;
    crate::scan::refresh_cache_for_paths(paths, std::slice::from_ref(&path))
        .map_err(|error| refuse(500, "failed", error.to_string()))?;
    AutoCommitPolicy::for_mutation(paths, false)
        .commit(
            paths,
            "inbox",
            std::slice::from_ref(&path),
            Some(&profile),
            Verbosity::Quiet,
        )
        .map_err(|error| refuse(500, "failed", error))?;
    Ok(json!({ "path": path, "appended": true }))
}
