//! The web app's history and diff (`docs/specs/web-app.md` §8, roadmap
//! 14.3): a note's timeline, its content at a commit, the two sides of a
//! diff between commits or against the working tree, and what is pending
//! (not committed yet).
//!
//! History reads Git under the reader's profile and its Git permission. A
//! note outside the read paths answers exactly as a missing one; the
//! timeline follows a note across renames only while its path there is
//! one the reader may read; and a commit that also changed files the
//! reader may not read (or files outside the vault's folder) shows only
//! the readable ones, without its message, which may name the others.
//! Diffs are worked out by the app from the two sides, so a rename
//! between them diffs the note's content rather than two paths.

use std::collections::HashMap;

use serde_json::{json, Value};
use vulcan_core::{
    GitCommitFiles, GitFileVersion, PermissionGuard as _, ProfilePermissionGuard, VaultPaths,
};

use super::{Query, Refusal, WebApiResponse};
use crate::mcp_protocol::McpMethodError;

/// How many commits a page of a note's history lists by default, and at
/// most.
const DEFAULT_LIMIT: usize = 20;
const MAX_LIMIT: usize = 100;

fn refuse(status: u16, code: &str, message: impl Into<String>) -> Box<WebApiResponse> {
    Box::new(WebApiResponse::error(status, code, message))
}

fn git_failed(error: &vulcan_core::GitError) -> Box<WebApiResponse> {
    refuse(500, "failed", error.to_string())
}

/// Why this reader gets no history of this vault, if they get none.
fn unavailable(paths: &VaultPaths, guard: &ProfilePermissionGuard) -> Option<&'static str> {
    if guard.check_git().is_err() {
        Some("git_not_permitted")
    } else if !vulcan_core::is_git_repo(paths.vault_root()) {
        Some("not_a_repository")
    } else {
        None
    }
}

/// History for routes that cannot answer without it: 403 without the Git
/// permission, 409 `unavailable` outside a repository.
pub(super) fn require_git(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
) -> Result<(), Box<WebApiResponse>> {
    match unavailable(paths, guard) {
        Some("git_not_permitted") => Err(refuse(
            403,
            "permission_denied",
            "the profile has no Git access",
        )),
        Some(_) => Err(refuse(
            409,
            "unavailable",
            "the vault is not in a Git repository",
        )),
        None => Ok(()),
    }
}

/// The path of the indexed note at `input` (`.md` added) that the reader
/// may read; a note outside the read paths answers exactly as a missing
/// one.
fn readable_note(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    input: &str,
) -> Result<String, Refusal> {
    super::manage::readable_note(paths, guard, input).map_err(Refusal::Response)
}

/// The versions the reader may see: newest first up to the first whose
/// path they may not read, and whether that cut any off.
fn readable_versions(
    guard: &ProfilePermissionGuard,
    versions: Vec<GitFileVersion>,
) -> (Vec<GitFileVersion>, bool) {
    let total = versions.len();
    let readable = versions
        .into_iter()
        .take_while(|version| guard.check_read_path(&version.path).is_ok())
        .collect::<Vec<_>>();
    let cut = readable.len() < total;
    (readable, cut)
}

/// One commit as the reader may see it: its readable files, and its
/// message only when it changed nothing else.
fn describe(
    guard: &ProfilePermissionGuard,
    version: &GitFileVersion,
    files: Option<&GitCommitFiles>,
) -> Value {
    let empty = GitCommitFiles::default();
    let files = files.unwrap_or(&empty);
    let (readable, hidden): (Vec<&String>, Vec<&String>) = files
        .paths
        .iter()
        .partition(|path| guard.check_read_path(path).is_ok());
    let redacted = files.outside || !hidden.is_empty();
    let entry = &version.entry;
    json!({
        "commit": entry.commit,
        "short": entry.commit.chars().take(12).collect::<String>(),
        "author": entry.author_name,
        "committed_at": entry.committed_at,
        "summary": (!redacted).then_some(&entry.summary),
        "redacted": redacted,
        "path": version.path,
        "deleted": version.deleted,
        "files": readable,
    })
}

fn commit_files(
    paths: &VaultPaths,
    versions: &[GitFileVersion],
) -> Result<HashMap<String, GitCommitFiles>, Box<WebApiResponse>> {
    let commits = versions
        .iter()
        .map(|version| version.entry.commit.clone())
        .collect::<Vec<_>>();
    vulcan_core::git_commit_files(paths.vault_root(), &commits).map_err(|error| git_failed(&error))
}

fn number(query: &Query, key: &str, range: std::ops::RangeInclusive<usize>) -> Option<usize> {
    query
        .get(key)
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| range.contains(value))
}

/// Whether vault-relative `path` has changes not committed yet.
fn is_pending(paths: &VaultPaths, path: &str) -> Result<bool, Box<WebApiResponse>> {
    let status = vulcan_core::git_status(paths.vault_root()).map_err(|error| git_failed(&error))?;
    Ok(status.changed_paths().iter().any(|changed| changed == path))
}

/// `GET history?path=&limit=&skip=`: a page of the commits that changed
/// the note, newest first, followed across renames. `next` is the `skip`
/// of the page after, `null` on the last. Empty, with the reason in
/// `unavailable`, outside Git or without the Git permission.
pub(super) fn history(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    path: &str,
    query: &Query,
) -> Result<Value, Refusal> {
    let limit = match query.get("limit") {
        Some(_) => number(query, "limit", 1..=MAX_LIMIT).ok_or_else(|| {
            McpMethodError::invalid_argument(
                format!("`limit` is a number from 1 to {MAX_LIMIT}"),
                Some("limit".to_string()),
            )
        })?,
        None => DEFAULT_LIMIT,
    };
    let skip = match query.get("skip") {
        Some(_) => number(query, "skip", 0..=usize::MAX >> 1).ok_or_else(|| {
            McpMethodError::invalid_argument(
                "`skip` is a number of commits",
                Some("skip".to_string()),
            )
        })?,
        None => 0,
    };
    let path = readable_note(paths, guard, path)?;
    let unavailable = unavailable(paths, guard);
    if unavailable.is_some() {
        return Ok(json!({
            "path": path,
            "entries": [],
            "next": null,
            "pending": false,
            "unavailable": unavailable,
        }));
    }
    let mut versions =
        vulcan_core::git_file_versions(paths.vault_root(), &path, skip, Some(limit + 1))
            .map_err(|error| Refusal::Response(git_failed(&error)))?;
    let mut more = versions.len() > limit;
    versions.truncate(limit);
    let (versions, cut) = readable_versions(guard, versions);
    more &= !cut;
    let files = commit_files(paths, &versions).map_err(Refusal::Response)?;
    let entries = versions
        .iter()
        .map(|version| describe(guard, version, files.get(&version.entry.commit)))
        .collect::<Vec<_>>();
    Ok(json!({
        "path": path,
        "entries": entries,
        "next": more.then_some(skip + limit),
        "pending": is_pending(paths, &path).map_err(Refusal::Response)?,
        "unavailable": null,
    }))
}

/// The note's version at `commit` (a full or abbreviated commit ID),
/// looked up in its history: a commit that did not change the note, or
/// changed it where its path was one the reader may not read, names no
/// version (404).
pub(super) fn find_version(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    path: &str,
    commit: &str,
) -> Result<GitFileVersion, Box<WebApiResponse>> {
    let commit = commit.to_ascii_lowercase();
    if !(4..=64).contains(&commit.len()) || !commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(refuse(
            400,
            "invalid_argument",
            "a commit is 4 to 64 hexadecimal digits",
        ));
    }
    let versions = vulcan_core::git_file_versions(paths.vault_root(), path, 0, None)
        .map_err(|error| git_failed(&error))?;
    let (versions, _) = readable_versions(guard, versions);
    let mut matches = versions
        .into_iter()
        .filter(|version| version.entry.commit.starts_with(&commit));
    match (matches.next(), matches.next()) {
        (Some(version), None) => Ok(version),
        (Some(_), Some(_)) => Err(refuse(
            400,
            "invalid_argument",
            format!("`{commit}` names more than one version; give more digits"),
        )),
        (None, _) => Err(refuse(
            404,
            "not_found",
            format!("no version `{commit}` of `{path}`"),
        )),
    }
}

/// The note's content in `version`, `None` where the commit deleted it.
pub(super) fn content_at(
    paths: &VaultPaths,
    version: &GitFileVersion,
) -> Result<Option<String>, Box<WebApiResponse>> {
    if version.deleted {
        return Ok(None);
    }
    vulcan_core::git_show_file_at(paths.vault_root(), &version.path, &version.entry.commit)
        .map(Some)
        .map_err(|error| git_failed(&error))
}

/// One side of a diff at a commit.
fn committed_side(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    version: &GitFileVersion,
) -> Result<Value, Box<WebApiResponse>> {
    let files = commit_files(paths, std::slice::from_ref(version))?;
    let mut side = describe(guard, version, files.get(&version.entry.commit));
    side["content"] = json!(content_at(paths, version)?);
    Ok(side)
}

/// The working tree's side of a diff: the note as it is on disk.
fn working_side(paths: &VaultPaths, path: &str) -> Result<Value, Box<WebApiResponse>> {
    let content =
        vulcan_core::paths::secure_read_to_string(paths.vault_root(), std::path::Path::new(path))
            .map_err(|error| refuse(500, "failed", error.to_string()))?;
    Ok(json!({ "commit": null, "path": path, "content": content }))
}

/// `GET history/version?path=&commit=`: the commit as the timeline lists
/// it, with the note's `content` there (`null` where it was deleted).
pub(super) fn version(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    path: &str,
    commit: &str,
) -> Result<Value, Refusal> {
    let path = readable_note(paths, guard, path)?;
    let side = (|| {
        require_git(paths, guard)?;
        let version = find_version(paths, guard, &path, commit)?;
        committed_side(paths, guard, &version)
    })()
    .map_err(Refusal::Response)?;
    Ok(json!({ "note": path, "version": side }))
}

/// `GET history/diff?path=&from=&to=`: the two sides of a diff of the note
/// from commit `from` to commit `to`, or to the working tree without
/// `to`: `{note, from, to}`, each side a commit as the timeline lists it
/// with `content`, the working tree's with `commit: null`.
pub(super) fn diff(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    path: &str,
    from: &str,
    to: Option<&str>,
) -> Result<Value, Refusal> {
    let path = readable_note(paths, guard, path)?;
    let sides = (|| {
        require_git(paths, guard)?;
        let from = committed_side(paths, guard, &find_version(paths, guard, &path, from)?)?;
        let to = match to.filter(|to| !to.is_empty()) {
            Some(to) => committed_side(paths, guard, &find_version(paths, guard, &path, to)?)?,
            None => working_side(paths, &path)?,
        };
        Ok((from, to))
    })()
    .map_err(Refusal::Response)?;
    Ok(json!({ "note": path, "from": sides.0, "to": sides.1 }))
}

/// `GET pending`: the readable files with changes not committed yet,
/// `{files: [{path, untracked, exists}], unavailable}`; files the reader
/// may not read are neither listed nor counted. With `path`, that note's
/// pending change as the two sides of a diff: `{note, pending, from, to}`,
/// `from` the note at `HEAD` (`null` where it is new) and `to` the working
/// tree.
pub(super) fn pending(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    path: Option<&str>,
) -> Result<Value, Refusal> {
    match path.filter(|path| !path.is_empty()) {
        Some(path) => {
            let path = readable_note(paths, guard, path)?;
            pending_note(paths, guard, &path).map_err(Refusal::Response)
        }
        None => pending_files(paths, guard).map_err(Refusal::Response),
    }
}

fn pending_note(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    path: &str,
) -> Result<Value, Box<WebApiResponse>> {
    require_git(paths, guard)?;
    let pending = is_pending(paths, path)?;
    // The note at HEAD is the newest version in its history, if that is
    // at the note's path and not its deletion: a note created or renamed
    // since HEAD is new there.
    let newest = vulcan_core::git_file_versions(paths.vault_root(), path, 0, Some(1))
        .map_err(|error| git_failed(&error))?
        .into_iter()
        .next()
        .filter(|version| version.path == path && !version.deleted);
    let from = match newest {
        Some(version) => Some(committed_side(paths, guard, &version)?),
        None => None,
    };
    Ok(json!({
        "note": path,
        "pending": pending,
        "from": from,
        "to": working_side(paths, path)?,
    }))
}

fn pending_files(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
) -> Result<Value, Box<WebApiResponse>> {
    if let Some(reason) = unavailable(paths, guard) {
        return Ok(json!({ "files": [], "unavailable": reason }));
    }
    let status = vulcan_core::git_status(paths.vault_root()).map_err(|error| git_failed(&error))?;
    let files = status
        .changed_paths()
        .into_iter()
        .filter(|path| !path.starts_with(".vulcan/") && guard.check_read_path(path).is_ok())
        .map(|path| {
            json!({
                "untracked": status.untracked.contains(&path),
                "exists": paths.vault_root().join(&path).is_file(),
                "path": path,
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({ "files": files, "unavailable": null }))
}
