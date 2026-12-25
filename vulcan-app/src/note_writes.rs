//! One place to apply a planned set of whole-file note changes.
//!
//! Planners (refactors, link rewrites, Kanban edits, note splits, imports,
//! editor actions) produce path, before, and after triples. When any of
//! those paths is an mdbase collection record, every change goes through one
//! validated, journaled mdbase transaction, ordinary companion notes
//! included, so a bulk edit can neither break a record's schema nor skip its
//! lifecycle and recovery. Otherwise the changes are published as one
//! crash-safe ordinary write batch, or, when the planner asks for it, as one
//! change on the rewrite journal, which has no batch size limit.

use crate::mdbase::{
    apply_managed_mdbase_note_writes, load_mdbase_routing_collection,
    MdbaseManagedNoteWriteBatchRequest, MdbaseManagedNoteWriteChange, MdbaseManagedWriteMode,
    MdbaseWriteOperation,
};
use crate::AppError;
use std::collections::BTreeMap;
use vulcan_core::mdbase::is_mdbase_record_path;
use vulcan_core::ordinary_write::OrdinaryWriteChange;
use vulcan_core::{
    resolve_permission_profile, scan_vault, ProfilePermissionGuard, ScanMode, VaultPaths, Verbosity,
};

/// Which writer published a batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteWriteRoute {
    /// Nothing to write.
    Empty,
    /// At least one path is an mdbase record: one validated transaction.
    Mdbase,
    /// No path is a record: one ordinary write batch.
    Ordinary,
}

/// A planned batch of note changes and how to apply it.
#[derive(Debug, Clone, Copy)]
pub struct PlannedNoteWrite<'a> {
    pub changes: &'a [OrdinaryWriteChange],
    /// Moves in the batch, destination to source; each is also a create and
    /// a delete in `changes`.
    pub renames: Option<&'a BTreeMap<String, String>>,
    pub dry_run: bool,
    pub permission_profile: Option<&'a str>,
    pub verbosity: Verbosity,
    /// Publish an ordinary batch on the rewrite journal instead of an
    /// ordinary write batch.
    pub rewrite_journal: bool,
}

impl<'a> PlannedNoteWrite<'a> {
    #[must_use]
    pub fn new(changes: &'a [OrdinaryWriteChange], permission_profile: Option<&'a str>) -> Self {
        Self {
            changes,
            renames: None,
            dry_run: false,
            permission_profile,
            verbosity: Verbosity::Quiet,
            rewrite_journal: false,
        }
    }

    #[must_use]
    pub fn renames(mut self, renames: &'a BTreeMap<String, String>) -> Self {
        self.renames = Some(renames);
        self
    }

    #[must_use]
    pub fn dry_run(mut self, dry_run: bool) -> Self {
        self.dry_run = dry_run;
        self
    }

    #[must_use]
    pub fn verbosity(mut self, verbosity: Verbosity) -> Self {
        self.verbosity = verbosity;
        self
    }

    /// Publish the batch on the rewrite journal
    /// ([`vulcan_core::rewrite_journal`]) rather than an ordinary write
    /// batch, which holds at most 32 changes, so a vault-wide refactor stays
    /// all or nothing at any size: a note edited since planning refuses the
    /// batch (`rewrite_stale`), a failed write restores the notes already
    /// written (`rewrite_rolled_back`), and a crash is rolled back by the
    /// next scan, move, or refactor. Creates, deletes, and renames are
    /// journaled too. Batches that touch an mdbase record keep their
    /// validated route.
    #[must_use]
    pub fn rewrite_journal(mut self) -> Self {
        self.rewrite_journal = true;
        self
    }
}

/// Apply `write`: through one validated mdbase transaction when any path is
/// a collection record, else as one ordinary write batch followed by a cache
/// scan. Each change's `before` is checked against the file, so a note
/// edited since planning fails the whole batch without writing anything.
///
/// A dry run validates an mdbase batch, so it reports what would be
/// rejected, and writes nothing.
///
/// # Errors
///
/// Returns the mdbase validation or conflict error, or the ordinary batch's
/// conflict, having changed no file.
pub fn apply_planned_note_write(
    paths: &VaultPaths,
    write: &PlannedNoteWrite<'_>,
) -> Result<NoteWriteRoute, AppError> {
    apply_planned_note_write_with(paths, write, true)
}

/// [`apply_planned_note_write`] without the cache scan after an ordinary
/// batch, for a caller that refreshes the cache itself.
pub fn apply_planned_note_write_unscanned(
    paths: &VaultPaths,
    write: &PlannedNoteWrite<'_>,
) -> Result<NoteWriteRoute, AppError> {
    apply_planned_note_write_with(paths, write, false)
}

fn apply_planned_note_write_with(
    paths: &VaultPaths,
    write: &PlannedNoteWrite<'_>,
    scan: bool,
) -> Result<NoteWriteRoute, AppError> {
    if write.changes.is_empty() {
        return Ok(NoteWriteRoute::Empty);
    }
    let empty = BTreeMap::new();
    let renames = write.renames.unwrap_or(&empty);
    if route_through_mdbase(paths, write, renames)? {
        return Ok(NoteWriteRoute::Mdbase);
    }
    if write.dry_run {
        return Ok(NoteWriteRoute::Ordinary);
    }
    if write.rewrite_journal {
        apply_on_rewrite_journal(paths, write.changes, renames, scan, || {
            recheck_ordinary_routes(paths, write)
        })?;
        return Ok(NoteWriteRoute::Ordinary);
    }
    vulcan_core::ordinary_write::apply_ordinary_write_batch_with_renames_and_preflight(
        paths,
        write.changes,
        renames,
        || recheck_ordinary_routes(paths, write),
    )
    .map_err(|error| AppError::operation_with_code(error.code, error.message))?;
    // A batch with renames already ran its rename-aware scan.
    if scan && renames.is_empty() {
        scan_vault(paths, ScanMode::Incremental).map_err(AppError::operation)?;
    }
    Ok(NoteWriteRoute::Ordinary)
}

/// Publish whole-file `changes` (`renames` maps a moved note's destination
/// to its source) as one journaled change under the vault write lock, after
/// repairing an interrupted one and running `preflight` under the lock. A
/// note edited since planning, or a path created since, fails the whole
/// batch without writing anything (`rewrite_stale`); a failed write rolls
/// back (`rewrite_rolled_back`). A batch with renames always finishes with
/// a rename-aware scan; otherwise `scan` asks for an incremental one.
pub(crate) fn apply_on_rewrite_journal(
    paths: &VaultPaths,
    changes: &[OrdinaryWriteChange],
    renames: &BTreeMap<String, String>,
    scan: bool,
    preflight: impl FnOnce() -> Result<(), String>,
) -> Result<(), AppError> {
    let moved = {
        let _lock =
            vulcan_core::write_lock::acquire_write_lock(paths).map_err(AppError::operation)?;
        vulcan_core::ordinary_write::ensure_no_pending_ordinary_write_batch(paths)
            .map_err(|error| AppError::operation_with_code(error.code, error.message))?;
        vulcan_core::rewrite_journal::recover_before_mutation(paths)
            .map_err(rewrite_journal_error)?;
        preflight().map_err(|message| {
            AppError::operation_with_code("ordinary_write_preflight", message)
        })?;
        let mut session = vulcan_core::rewrite_journal::RewriteSession::begin(paths);
        session
            .change_with_renames(changes, renames)
            .map_err(rewrite_journal_error)?;
        let moved = session.moved_files();
        if moved {
            session
                .commit_pending_rename_scan()
                .map_err(rewrite_journal_error)?;
            // Scans with the journal's rename hints, then clears it.
            vulcan_core::rewrite_journal::recover_before_mutation(paths)
                .map_err(rewrite_journal_error)?;
        } else {
            session.commit().map_err(rewrite_journal_error)?;
        }
        moved
    };
    if scan && !moved {
        scan_vault(paths, ScanMode::Incremental).map_err(AppError::operation)?;
    }
    Ok(())
}

/// A rewrite journal error, with a code for a stale note and a rollback.
pub(crate) fn rewrite_journal_error(
    error: vulcan_core::rewrite_journal::RewriteJournalError,
) -> AppError {
    use vulcan_core::rewrite_journal::RewriteJournalError;
    match error {
        RewriteJournalError::ConcurrentModification(_) => {
            AppError::operation_with_code("rewrite_stale", error)
        }
        RewriteJournalError::RolledBack { .. } => {
            AppError::operation_with_code("rewrite_rolled_back", error)
        }
        RewriteJournalError::Interrupted | RewriteJournalError::Io(_) => AppError::operation(error),
    }
}

/// Send the batch to mdbase when a path is a record; false when none is.
fn route_through_mdbase(
    paths: &VaultPaths,
    write: &PlannedNoteWrite<'_>,
    renames: &BTreeMap<String, String>,
) -> Result<bool, AppError> {
    if !touches_mdbase_record(paths, write)? {
        return Ok(false);
    }
    let changes = write
        .changes
        .iter()
        .map(|change| MdbaseManagedNoteWriteChange {
            path: &change.path,
            before: change.before.as_deref(),
            after: change.after.as_deref(),
        })
        .collect::<Vec<_>>();
    let operation = match (renames.iter().next(), write.changes) {
        (Some((to, from)), _) if renames.len() == 1 => MdbaseWriteOperation::Rename {
            from: from.clone(),
            to: to.clone(),
        },
        (None, [change]) => match (&change.before, &change.after) {
            (None, _) => MdbaseWriteOperation::Create,
            (Some(_), None) => MdbaseWriteOperation::Delete,
            (Some(_), Some(_)) => MdbaseWriteOperation::Update,
        },
        _ => MdbaseWriteOperation::Batch,
    };
    let routed = apply_managed_mdbase_note_writes(
        paths,
        &MdbaseManagedNoteWriteBatchRequest {
            changes: &changes,
            operation,
            mode: MdbaseManagedWriteMode::Validated,
            allow_mixed_paths: true,
            dry_run: write.dry_run,
            permission_profile: write.permission_profile,
            verbosity: write.verbosity,
        },
    )?;
    Ok(routed.is_some())
}

/// Refuse a bulk import or pull that would create or change an mdbase
/// collection record. Such operations publish their own plan (fresh
/// destinations, rollback, or a connector journal) under the vault write
/// lock, outside mdbase's validated transaction, so they must keep away from
/// records. `what` names the operation in the message.
pub(crate) fn refuse_mdbase_record_paths<'a>(
    paths: &VaultPaths,
    note_paths: impl IntoIterator<Item = &'a str>,
    what: &str,
) -> Result<(), AppError> {
    let Some(collection) = vulcan_core::mdbase::load_mdbase_collection(paths.vault_root())
        .map_err(AppError::operation)?
    else {
        return Ok(());
    };
    for path in note_paths {
        if is_mdbase_record_path(&collection, path).map_err(AppError::operation)? {
            return Err(AppError::operation_with_code(
                "mdbase_collection",
                format!(
                    "{what} would write {path}, a record of the mdbase collection; write into a \
                     folder outside the collection or add the destination to \
                     `settings.exclude` in mdbase.yaml"
                ),
            ));
        }
    }
    Ok(())
}

/// Whether any of `changes` is an mdbase collection record, so the batch
/// would go through mdbase.
pub(crate) fn changes_touch_mdbase_record(
    paths: &VaultPaths,
    changes: &[OrdinaryWriteChange],
    permission_profile: Option<&str>,
) -> Result<bool, AppError> {
    touches_mdbase_record(paths, &PlannedNoteWrite::new(changes, permission_profile))
}

fn touches_mdbase_record(
    paths: &VaultPaths,
    write: &PlannedNoteWrite<'_>,
) -> Result<bool, AppError> {
    let selection =
        resolve_permission_profile(paths, write.permission_profile).map_err(AppError::operation)?;
    let guard = ProfilePermissionGuard::new(paths, selection);
    let Some(collection) = load_mdbase_routing_collection(paths, &guard)? else {
        return Ok(false);
    };
    for change in write.changes {
        if is_mdbase_record_path(&collection, &change.path).map_err(AppError::operation)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Under the write lock, refuse an ordinary batch whose path became a record
/// since routing, rather than writing a record unvalidated.
fn recheck_ordinary_routes(paths: &VaultPaths, write: &PlannedNoteWrite<'_>) -> Result<(), String> {
    match touches_mdbase_record(paths, write) {
        Ok(false) => Ok(()),
        Ok(true) => Err("mdbase collection changed during the write; retry the operation".into()),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const TASK_TYPE: &str = "---\nkind: mdbase.type\nname: task\nmatch:\n  where:\n    type: task\nschema:\n  dialect: json-schema-2020-12\n  value:\n    type: object\n    required: [title]\n    properties:\n      title: {type: string}\n      due: {type: string, format: date}\n---\n";

    fn vault(collection: bool) -> (tempfile::TempDir, VaultPaths) {
        let directory = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(directory.path());
        vulcan_core::initialize_vulcan_dir(&paths).unwrap();
        let root = directory.path();
        if collection {
            fs::write(root.join("mdbase.yaml"), "spec_version: '0.3.0'\n").unwrap();
            fs::create_dir_all(root.join("_types")).unwrap();
            fs::write(root.join("_types/task.md"), TASK_TYPE).unwrap();
        }
        fs::create_dir_all(root.join("tasks")).unwrap();
        fs::write(
            root.join("tasks/a.md"),
            "---\ntype: task\ntitle: A\ndue: 2026-11-19\n---\n",
        )
        .unwrap();
        fs::write(root.join("Plain.md"), "# Plain\n").unwrap();
        scan_vault(&paths, ScanMode::Full).unwrap();
        (directory, paths)
    }

    fn change(path: &str, before: &str, after: &str) -> OrdinaryWriteChange {
        OrdinaryWriteChange {
            path: path.to_string(),
            before: Some(before.to_string()),
            after: Some(after.to_string()),
        }
    }

    fn read(paths: &VaultPaths, path: &str) -> String {
        fs::read_to_string(paths.vault_root().join(path)).unwrap()
    }

    #[test]
    fn a_batch_touching_a_record_is_validated_as_one_transaction() {
        let (_dir, paths) = vault(true);
        let record = "---\ntype: task\ntitle: A\ndue: 2026-11-19\n---\n";
        let changes = [
            change(
                "tasks/a.md",
                record,
                "---\ntype: task\ntitle: A\ndue: soon\n---\n",
            ),
            change("Plain.md", "# Plain\n", "# Plain\nedited\n"),
        ];
        let error = apply_planned_note_write(&paths, &PlannedNoteWrite::new(&changes, None))
            .expect_err("an invalid record is rejected");
        assert!(error.to_string().contains("format_invalid"), "{error}");
        assert_eq!(read(&paths, "tasks/a.md"), record);
        assert_eq!(read(&paths, "Plain.md"), "# Plain\n", "nothing is written");

        let changes = [
            change(
                "tasks/a.md",
                record,
                "---\ntype: task\ntitle: B\ndue: 2026-11-20\n---\n",
            ),
            change("Plain.md", "# Plain\n", "# Plain\nedited\n"),
        ];
        let route =
            apply_planned_note_write(&paths, &PlannedNoteWrite::new(&changes, None)).unwrap();
        assert_eq!(route, NoteWriteRoute::Mdbase);
        assert!(read(&paths, "tasks/a.md").contains("title: B"));
        assert_eq!(read(&paths, "Plain.md"), "# Plain\nedited\n");
    }

    #[test]
    fn a_dry_run_reports_a_rejection_without_writing() {
        let (_dir, paths) = vault(true);
        let record = "---\ntype: task\ntitle: A\ndue: 2026-11-19\n---\n";
        let changes = [change(
            "tasks/a.md",
            record,
            "---\ntype: task\ndue: 2026-11-19\n---\n",
        )];
        assert!(apply_planned_note_write(
            &paths,
            &PlannedNoteWrite::new(&changes, None).dry_run(true)
        )
        .is_err());
        assert_eq!(read(&paths, "tasks/a.md"), record);
    }

    #[test]
    fn whole_batches_apply_and_stale_preimages_fail() {
        for collection in [false, true] {
            let (_dir, paths) = vault(collection);
            let changes = [change("Plain.md", "# Plain\n", "# Plain\nedited\n")];
            let route =
                apply_planned_note_write(&paths, &PlannedNoteWrite::new(&changes, None)).unwrap();
            // A collection at the vault root holds every note.
            let expected = if collection {
                NoteWriteRoute::Mdbase
            } else {
                NoteWriteRoute::Ordinary
            };
            assert_eq!(route, expected);
            assert_eq!(read(&paths, "Plain.md"), "# Plain\nedited\n");

            // A stale preimage fails without writing.
            let stale = [change("Plain.md", "# Plain\n", "# Plain\nagain\n")];
            assert!(
                apply_planned_note_write(&paths, &PlannedNoteWrite::new(&stale, None)).is_err()
            );
            assert_eq!(read(&paths, "Plain.md"), "# Plain\nedited\n");
        }
    }

    fn moved_plain(
        destination_contents: &str,
        index_before: &str,
    ) -> (Vec<OrdinaryWriteChange>, BTreeMap<String, String>) {
        let changes = vec![
            OrdinaryWriteChange {
                path: "Plain.md".to_string(),
                before: Some("# Plain\n".to_string()),
                after: None,
            },
            OrdinaryWriteChange {
                path: "Moved/Plain.md".to_string(),
                before: None,
                after: Some(destination_contents.to_string()),
            },
            change("Index.md", index_before, "[[Moved/Plain]]\n"),
        ];
        let renames = BTreeMap::from([("Moved/Plain.md".to_string(), "Plain.md".to_string())]);
        (changes, renames)
    }

    fn document_id(paths: &VaultPaths, path: &str) -> Option<String> {
        rusqlite::Connection::open(paths.cache_db())
            .unwrap()
            .query_row("SELECT id FROM documents WHERE path = ?1", [path], |row| {
                row.get(0)
            })
            .ok()
    }

    #[test]
    fn a_journaled_move_keeps_its_identity_and_a_stale_note_refuses_it() {
        let (_dir, paths) = vault(false);
        fs::write(paths.vault_root().join("Index.md"), "[[Plain]]\n").unwrap();
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        let id = document_id(&paths, "Plain.md").expect("indexed");

        let (stale, renames) = moved_plain("# Plain\nmoved\n", "edited\n");
        let error = apply_planned_note_write(
            &paths,
            &PlannedNoteWrite::new(&stale, None)
                .renames(&renames)
                .rewrite_journal(),
        )
        .expect_err("stale index");
        assert_eq!(error.code(), Some("rewrite_stale"), "{error}");
        assert_eq!(read(&paths, "Plain.md"), "# Plain\n");
        assert!(!paths.vault_root().join("Moved/Plain.md").exists());

        let (changes, renames) = moved_plain("# Plain\nmoved\n", "[[Plain]]\n");
        let route = apply_planned_note_write(
            &paths,
            &PlannedNoteWrite::new(&changes, None)
                .renames(&renames)
                .rewrite_journal(),
        )
        .unwrap();
        assert_eq!(route, NoteWriteRoute::Ordinary);
        assert_eq!(read(&paths, "Moved/Plain.md"), "# Plain\nmoved\n");
        assert_eq!(read(&paths, "Index.md"), "[[Moved/Plain]]\n");
        // The content changed with the move, yet the hint kept the identity.
        assert_eq!(document_id(&paths, "Moved/Plain.md"), Some(id));
        assert!(!vulcan_core::rewrite_journal::rewrite_journal_may_be_pending(&paths));
    }
}
