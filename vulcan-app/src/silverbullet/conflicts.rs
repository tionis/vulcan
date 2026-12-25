//! The conflict lifecycle of folder pull and mirror routes (roadmap SB.5.2).
//!
//! A pull run with conflict markers writes diff3 markers for edits that
//! overlap and records the remote version it merged as pending in the route
//! state. While a conflict is pending, runs refuse. `status` reports the
//! pending files and their markers, `continue` makes each resolved file's
//! remote version the agreed one, so the file reads as a local edit (which a
//! mirror route pushes next), and `abort` restores the local side of the
//! markers and drops the pending versions, so the next run meets the
//! conflict again. None of them contacts the remote.

use super::state::{load_state, read_local, save_state, RouteState};
use super::SpaceKind;
use crate::AppError;
use serde::Serialize;
use std::path::Path;
use vulcan_core::paths::secure_write_atomic;
use vulcan_core::VaultPaths;

/// What `integration conflicts` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpaceConflictOperation {
    Status,
    Continue,
    Abort,
}

/// One file with a pending conflict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpaceConflictFile {
    pub remote_path: String,
    pub local_path: String,
    /// Complete marker blocks left in the local file.
    pub marker_blocks: usize,
    /// The local file holds incomplete or stray markers.
    pub malformed: bool,
    /// The local file is gone; `continue` accepts that as its resolution.
    pub missing: bool,
}

/// What a conflict operation found or did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpaceConflictReport {
    pub route: String,
    pub system: SpaceKind,
    pub operation: SpaceConflictOperation,
    pub dry_run: bool,
    /// Whether the vault or the route state was changed.
    pub applied: bool,
    /// Files whose conflicts wait for `continue` or `abort`.
    pub pending: usize,
    /// Pending files that still hold markers.
    pub unresolved: usize,
    pub malformed: usize,
    /// Files whose remote version became the agreed one.
    pub continued: usize,
    /// Files restored to their local side.
    pub restored: usize,
    pub files: Vec<SpaceConflictFile>,
}

impl SpaceConflictReport {
    /// The vault paths a live abort rewrote.
    #[must_use]
    pub fn changed_paths(&self) -> Vec<String> {
        if self.operation == SpaceConflictOperation::Abort && self.applied {
            self.files
                .iter()
                .filter(|file| file.marker_blocks > 0)
                .map(|file| file.local_path.clone())
                .collect()
        } else {
            Vec::new()
        }
    }
}

/// A pending file's local content, its LOCAL side when it holds markers.
struct Inspected {
    file: SpaceConflictFile,
    local_side: Option<String>,
}

fn inspect(
    paths: &VaultPaths,
    kind: SpaceKind,
    state: &RouteState,
) -> Result<Vec<Inspected>, AppError> {
    let mut files = Vec::new();
    for (remote_path, mapping) in &state.files {
        if mapping.pending.is_none() {
            continue;
        }
        let mut file = SpaceConflictFile {
            remote_path: remote_path.clone(),
            local_path: mapping.local_path.clone(),
            marker_blocks: 0,
            malformed: false,
            missing: false,
        };
        let mut local_side = None;
        match read_local(paths, &mapping.local_path)? {
            None => file.missing = true,
            Some(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                match crate::text_merge::local_side(&text, kind.marker_label()) {
                    Ok(Some((local, blocks))) => {
                        file.marker_blocks = blocks;
                        local_side = Some(local);
                    }
                    Ok(None) => {}
                    Err(()) => file.malformed = true,
                }
            }
        }
        files.push(Inspected { file, local_side });
    }
    Ok(files)
}

fn report(
    route: &str,
    kind: SpaceKind,
    operation: SpaceConflictOperation,
    dry_run: bool,
    files: Vec<SpaceConflictFile>,
) -> SpaceConflictReport {
    SpaceConflictReport {
        route: route.to_string(),
        system: kind,
        operation,
        dry_run,
        applied: false,
        pending: files.len(),
        unresolved: files.iter().filter(|file| file.marker_blocks > 0).count(),
        malformed: files.iter().filter(|file| file.malformed).count(),
        continued: 0,
        restored: 0,
        files,
    }
}

/// Runs one conflict operation on a folder route's state. `authorize_write`
/// sees every vault path an abort rewrites before anything is written.
///
/// # Errors
///
/// When the state is malformed; when `continue` meets a file that still
/// holds markers, or either changing operation meets malformed markers;
/// or when the permission profile refuses a write.
pub fn space_conflicts(
    paths: &VaultPaths,
    kind: SpaceKind,
    route: &str,
    operation: SpaceConflictOperation,
    dry_run: bool,
    authorize_write: &dyn Fn(&str) -> Result<(), AppError>,
) -> Result<SpaceConflictReport, AppError> {
    let _write_lock = (operation != SpaceConflictOperation::Status)
        .then(|| vulcan_core::write_lock::acquire_write_lock(paths).map_err(AppError::operation))
        .transpose()?;
    let Some(mut state) = load_state(paths, kind, route)? else {
        return Ok(report(route, kind, operation, dry_run, Vec::new()));
    };
    let inspected = inspect(paths, kind, &state)?;
    let mut result = report(
        route,
        kind,
        operation,
        dry_run,
        inspected.iter().map(|entry| entry.file.clone()).collect(),
    );
    if operation == SpaceConflictOperation::Status || inspected.is_empty() {
        return Ok(result);
    }
    if let Some(file) = inspected.iter().find(|entry| entry.file.malformed) {
        return Err(AppError::operation_with_code(
            "conflict_markers_malformed",
            format!(
                "`{}` holds incomplete or stray conflict markers; repair them by hand first",
                file.file.local_path
            ),
        ));
    }
    match operation {
        SpaceConflictOperation::Status => unreachable!("returned above"),
        SpaceConflictOperation::Continue => {
            if result.unresolved > 0 {
                let unresolved = inspected
                    .iter()
                    .filter(|entry| entry.file.marker_blocks > 0)
                    .map(|entry| entry.file.local_path.as_str())
                    .collect::<Vec<_>>();
                return Err(AppError::operation_with_code(
                    "conflicts_unresolved",
                    format!(
                        "cannot continue while {} file(s) still hold conflict markers: {}",
                        unresolved.len(),
                        unresolved.join(", ")
                    ),
                ));
            }
            result.continued = inspected.len();
            if !dry_run {
                agree_on_pending(&mut state, &inspected);
                save_state(paths, kind, route, &state)?;
                result.applied = true;
            }
        }
        SpaceConflictOperation::Abort => {
            for entry in &inspected {
                if entry.local_side.is_some() {
                    authorize_write(&entry.file.local_path)?;
                }
            }
            result.restored = inspected
                .iter()
                .filter(|entry| entry.local_side.is_some())
                .count();
            if !dry_run {
                restore_local_sides(paths, &mut state, &inspected)?;
                save_state(paths, kind, route, &state)?;
                if result.restored > 0 {
                    vulcan_core::scan::scan_vault_unlocked(
                        paths,
                        vulcan_core::ScanMode::Incremental,
                    )
                    .map_err(AppError::operation)?;
                }
                result.applied = true;
            }
        }
    }
    Ok(result)
}

/// Makes each pending remote version the agreed one.
fn agree_on_pending(state: &mut RouteState, inspected: &[Inspected]) {
    for entry in inspected {
        let Some(mapping) = state.files.get_mut(&entry.file.remote_path) else {
            continue;
        };
        let Some(pending) = mapping.pending.take() else {
            continue;
        };
        mapping.revision = pending.revision;
        mapping.last_modified = pending.last_modified;
        mapping.size = pending.size;
        mapping.content_type = pending.content_type;
        // The base is the transformed remote page, which is what the route
        // would have written without the conflict; a resolution that
        // differs from it is a local edit.
        mapping.local_hash = pending.base.clone();
        mapping.base = Some(pending.base);
    }
}

/// Writes back the LOCAL side of each marked file and drops the pending
/// remote versions, so the agreed ones stay.
fn restore_local_sides(
    paths: &VaultPaths,
    state: &mut RouteState,
    inspected: &[Inspected],
) -> Result<(), AppError> {
    for entry in inspected {
        if let Some(local) = &entry.local_side {
            secure_write_atomic(
                paths.vault_root(),
                Path::new(&entry.file.local_path),
                local.as_bytes(),
            )
            .map_err(|error| {
                AppError::operation(format!(
                    "failed to write `{}`: {error}",
                    entry.file.local_path
                ))
            })?;
        }
        if let Some(mapping) = state.files.get_mut(&entry.file.remote_path) {
            mapping.pending = None;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::silverbullet::{
        pull_space, MemorySpace, SpaceMissingPolicy, SpacePullAuthority, SpacePullReport,
        SpacePullRequest,
    };

    fn vault() -> (tempfile::TempDir, VaultPaths) {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(paths.vulcan_dir()).expect("vulcan dir");
        (dir, paths)
    }

    fn pull(
        paths: &VaultPaths,
        space: &MemorySpace,
        conflict_markers: bool,
    ) -> Result<SpacePullReport, AppError> {
        pull_space(
            paths,
            space,
            &SpacePullRequest {
                route: "garden",
                space_url: "https://sb.example/notes/",
                remote_root: Some("Garden"),
                local_root: "Imported",
                excluded: &[],
                authority: SpacePullAuthority::Review,
                missing: SpaceMissingPolicy::Retain,
                apply_remote_moves: true,
                conflict_markers,
                link_transforms: false,
                max_files: 100,
                max_content_bytes: 1_000_000,
                dry_run: false,
            },
            &|_| Ok(()),
        )
    }

    fn run(
        paths: &VaultPaths,
        operation: SpaceConflictOperation,
        dry_run: bool,
    ) -> Result<SpaceConflictReport, AppError> {
        space_conflicts(
            paths,
            SpaceKind::SilverBullet,
            "garden",
            operation,
            dry_run,
            &|_| Ok(()),
        )
    }

    fn local(paths: &VaultPaths) -> String {
        std::fs::read_to_string(paths.vault_root().join("Imported/A.md")).expect("local file")
    }

    fn write(paths: &VaultPaths, text: &str) {
        std::fs::write(paths.vault_root().join("Imported/A.md"), text).expect("write local");
    }

    /// A pulled page edited on both sides on the same line, pulled again
    /// with conflict markers.
    fn marked() -> (tempfile::TempDir, VaultPaths, MemorySpace) {
        let (dir, paths) = vault();
        let space = MemorySpace::default();
        space.put("Garden/A.md", "one\ntwo\nthree\n");
        space.put("Garden/B.md", "alpha\n");
        pull(&paths, &space, false).expect("first pull");
        space.put("Garden/A.md", "one\ntwo\nremote\n");
        space.put("Garden/B.md", "alpha\nbeta\n");
        write(&paths, "one\ntwo\nlocal\n");
        let report = pull(&paths, &space, true).expect("marking pull");
        assert!(report.applied);
        assert_eq!(
            (report.conflict_markers, report.conflicts, report.updated),
            (1, 0, 1)
        );
        (dir, paths, space)
    }

    #[test]
    fn markers_are_written_and_runs_refuse_until_they_are_reviewed() {
        let (_dir, paths, space) = marked();
        let text = local(&paths);
        assert!(text.contains("<<<<<<< LOCAL\nlocal\n||||||| BASE\nthree\n=======\nremote\n"));
        assert!(text.contains(">>>>>>> SILVERBULLET Garden/A.md\n"));
        let refused = pull(&paths, &space, true).unwrap_err();
        assert_eq!(refused.code(), Some("conflicts_unresolved"));
        assert!(refused
            .message()
            .contains("integration conflicts garden continue"));

        let status = run(&paths, SpaceConflictOperation::Status, false).expect("status");
        assert_eq!(
            (status.pending, status.unresolved, status.applied),
            (1, 1, false)
        );
        assert_eq!(status.files[0].local_path, "Imported/A.md");
        assert_eq!(status.files[0].marker_blocks, 1);
        let refused = run(&paths, SpaceConflictOperation::Continue, false).unwrap_err();
        assert_eq!(refused.code(), Some("conflicts_unresolved"));
    }

    #[test]
    fn abort_restores_the_local_side_and_the_next_run_meets_the_conflict_again() {
        let (_dir, paths, space) = marked();
        let preview = run(&paths, SpaceConflictOperation::Abort, true).expect("preview");
        assert_eq!((preview.restored, preview.applied), (1, false));
        assert!(
            local(&paths).contains("<<<<<<< LOCAL"),
            "dry run writes nothing"
        );
        assert_eq!(
            run(&paths, SpaceConflictOperation::Status, false)
                .unwrap()
                .pending,
            1
        );

        let refused = space_conflicts(
            &paths,
            SpaceKind::SilverBullet,
            "garden",
            SpaceConflictOperation::Abort,
            false,
            &|path| Err(AppError::operation(format!("denied {path}"))),
        )
        .unwrap_err();
        assert!(refused.message().contains("denied Imported/A.md"));
        assert!(
            local(&paths).contains("<<<<<<< LOCAL"),
            "a refusal writes nothing"
        );

        let aborted = run(&paths, SpaceConflictOperation::Abort, false).expect("abort");
        assert_eq!((aborted.restored, aborted.applied), (1, true));
        assert_eq!(aborted.changed_paths(), vec!["Imported/A.md".to_string()]);
        assert_eq!(local(&paths), "one\ntwo\nlocal\n");
        assert_eq!(
            run(&paths, SpaceConflictOperation::Status, false)
                .unwrap()
                .pending,
            0
        );
        let again = pull(&paths, &space, false).expect("pull after abort");
        assert_eq!((again.conflicts, again.applied), (1, false));
    }

    #[test]
    fn continue_agrees_on_the_remote_version_and_keeps_the_resolution() {
        let (_dir, paths, space) = marked();
        write(&paths, "one\ntwo\nlocal and remote\n");
        let preview = run(&paths, SpaceConflictOperation::Continue, true).expect("preview");
        assert_eq!((preview.continued, preview.applied), (1, false));
        assert_eq!(
            run(&paths, SpaceConflictOperation::Status, false)
                .unwrap()
                .pending,
            1
        );

        let continued = run(&paths, SpaceConflictOperation::Continue, false).expect("continue");
        assert_eq!((continued.continued, continued.applied), (1, true));
        assert!(continued.changed_paths().is_empty());
        let after = pull(&paths, &space, false).expect("pull after continue");
        assert_eq!((after.unchanged, after.changes()), (2, 0));
        assert_eq!(local(&paths), "one\ntwo\nlocal and remote\n");

        // Later remote edits merge against the remote version agreed.
        space.put("Garden/A.md", "zero\none\ntwo\nremote\n");
        let merged = pull(&paths, &space, false).expect("later pull");
        assert_eq!(merged.merged, 1);
        assert_eq!(local(&paths), "zero\none\ntwo\nlocal and remote\n");
    }

    #[test]
    fn malformed_markers_block_continue_and_abort_and_missing_files_continue() {
        let (_dir, paths, _space) = marked();
        write(&paths, "<<<<<<< LOCAL\nlocal\n");
        let status = run(&paths, SpaceConflictOperation::Status, false).expect("status");
        assert_eq!(status.malformed, 1);
        for operation in [
            SpaceConflictOperation::Continue,
            SpaceConflictOperation::Abort,
        ] {
            let refused = run(&paths, operation, false).unwrap_err();
            assert_eq!(refused.code(), Some("conflict_markers_malformed"));
        }
        std::fs::remove_file(paths.vault_root().join("Imported/A.md")).unwrap();
        let continued = run(&paths, SpaceConflictOperation::Continue, false).expect("continue");
        assert!(continued.files[0].missing);
        assert_eq!(continued.continued, 1);
    }

    #[test]
    fn routes_without_state_have_nothing_pending() {
        let (_dir, paths) = vault();
        for operation in [
            SpaceConflictOperation::Status,
            SpaceConflictOperation::Continue,
            SpaceConflictOperation::Abort,
        ] {
            let report = run(&paths, operation, false).expect("no state");
            assert_eq!((report.pending, report.applied), (0, false));
        }
    }
}
