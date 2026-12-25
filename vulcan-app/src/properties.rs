//! Reusable property mutation workflows.

use crate::mdbase::{
    apply_managed_mdbase_note_writes, load_mdbase_routing_collection,
    MdbaseManagedNoteWriteBatchRequest, MdbaseManagedNoteWriteChange, MdbaseManagedWriteMode,
    MdbaseWriteOperation,
};
use crate::note_writes::rewrite_journal_error;
use crate::AppError;
use vulcan_core::mdbase::is_mdbase_record_path;
use vulcan_core::rewrite_journal::{
    apply_journaled_rewrites, recover_before_mutation, JournaledRewrite,
};
use vulcan_core::write_lock::acquire_write_lock;
use vulcan_core::Verbosity;
use vulcan_core::{
    plan_property_mutations_on_paths, resolve_permission_profile, BulkMutationReport,
    PermissionGuard, ProfilePermissionGuard, RefactorFileReport, ScanMode, VaultPaths,
};

/// The notes matching `filters`, in path order, among those `read_filter`
/// lets the caller read: the selection `vulcan note update --where` uses.
pub fn select_notes_matching(
    paths: &VaultPaths,
    filters: &[String],
    read_filter: Option<&vulcan_core::PermissionFilter>,
) -> Result<Vec<String>, AppError> {
    Ok(vulcan_core::query_notes_with_filter(
        paths,
        &vulcan_core::NoteQuery {
            filters: filters.to_vec(),
            sort_by: Some("file.path".to_string()),
            sort_descending: false,
        },
        read_filter,
    )
    .map_err(AppError::operation)?
    .notes
    .into_iter()
    .map(|note| note.document_path)
    .collect())
}

/// One property change of [`update_properties_where`]: set `key` to the
/// YAML-compatible `value`, or remove it when `value` is `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyChange {
    pub key: String,
    pub value: Option<String>,
}

/// Applies `changes` in order to the notes matching `filters` under
/// `permission_profile`, then auto-commits once. The notes are selected
/// once, before any change, so a change cannot alter which notes the next
/// one applies to.
pub fn update_properties_where(
    paths: &VaultPaths,
    filters: &[String],
    changes: &[PropertyChange],
    dry_run: bool,
    no_commit: bool,
    permission_profile: Option<&str>,
    verbosity: Verbosity,
) -> Result<Vec<BulkMutationReport>, AppError> {
    let guard = ProfilePermissionGuard::new(
        paths,
        resolve_permission_profile(paths, permission_profile).map_err(AppError::operation)?,
    );
    let note_paths = select_notes_matching(paths, filters, Some(&guard.read_filter()))?;
    let mut reports = Vec::with_capacity(changes.len());
    for change in changes {
        let mut report = apply_bulk_property_mutation(
            paths,
            &note_paths,
            &change.key,
            change.value.as_deref(),
            dry_run,
            permission_profile,
            verbosity,
        )?;
        report.filters = filters.to_vec();
        reports.push(report);
    }
    if !dry_run {
        let changed_files = reports
            .iter()
            .flat_map(|report| report.files.iter().map(|file| file.path.clone()))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        crate::commit::AutoCommitPolicy::for_mutation(paths, no_commit)
            .commit(
                paths,
                "update",
                &changed_files,
                permission_profile,
                verbosity,
            )
            .map_err(AppError::operation)?;
    }
    Ok(reports)
}

/// Plan and apply a bulk property set or unset while routing mdbase records
/// through their validated, crash-safe batch transaction.
pub fn apply_bulk_property_mutation(
    paths: &VaultPaths,
    note_paths: &[String],
    key: &str,
    value: Option<&str>,
    dry_run: bool,
    permission_profile: Option<&str>,
    verbosity: Verbosity,
) -> Result<BulkMutationReport, AppError> {
    let selection =
        resolve_permission_profile(paths, permission_profile).map_err(AppError::operation)?;
    let guard = ProfilePermissionGuard::new(paths, selection);
    for path in note_paths {
        guard
            .check_read_path(path)
            .and_then(|()| guard.check_write_path(path))
            .map_err(AppError::operation)?;
    }

    if !dry_run && vulcan_core::rewrite_journal::rewrite_journal_may_be_pending(paths) {
        // Plan against a repaired vault, not one a crashed change left half-rewritten.
        let _lock = acquire_write_lock(paths).map_err(AppError::operation)?;
        recover_before_mutation(paths).map_err(rewrite_journal_error)?;
    }
    let collection = load_mdbase_routing_collection(paths, &guard)?;
    let planned = plan_property_mutations_on_paths(paths, note_paths, key, value)
        .map_err(AppError::operation)?;
    let mut managed_indexes = Vec::new();
    let mut ordinary_indexes = Vec::new();
    for (index, plan) in planned.iter().enumerate() {
        let managed = match &collection {
            Some(collection) => {
                is_mdbase_record_path(collection, &plan.path).map_err(AppError::operation)?
            }
            None => false,
        };
        if managed {
            managed_indexes.push(index);
        } else {
            ordinary_indexes.push(index);
        }
    }

    let managed_changes = managed_indexes
        .iter()
        .map(|index| {
            let plan = &planned[*index];
            MdbaseManagedNoteWriteChange {
                path: &plan.path,
                before: Some(&plan.before),
                after: Some(&plan.after),
            }
        })
        .collect::<Vec<_>>();
    // The managed batch validates before it writes anything, and it runs
    // before the ordinary writes, so a rejected batch leaves every file
    // unchanged without a separate preview pass.
    if !managed_changes.is_empty() {
        apply_managed_property_batch(
            paths,
            &managed_changes,
            dry_run,
            permission_profile,
            verbosity,
        )?;
    }

    if !dry_run && !ordinary_indexes.is_empty() {
        let _lock = acquire_write_lock(paths).map_err(AppError::operation)?;
        recheck_ordinary_property_routes(
            paths,
            &guard,
            &ordinary_indexes
                .iter()
                .map(|index| planned[*index].path.as_str())
                .collect::<Vec<_>>(),
        )?;
        vulcan_core::ordinary_write::ensure_no_pending_ordinary_write_batch(paths)
            .map_err(|error| AppError::operation_with_code(error.code, error.message))?;
        recover_before_mutation(paths).map_err(rewrite_journal_error)?;
        // One journaled change: a note edited since planning refuses them all,
        // and a failed write or a crash rolls back the notes already written.
        let rewrites = ordinary_indexes
            .into_iter()
            .map(|index| JournaledRewrite {
                path: planned[index].path.clone(),
                original_contents: planned[index].before.clone(),
                updated_contents: planned[index].after.clone(),
            })
            .collect::<Vec<_>>();
        apply_journaled_rewrites(paths, &rewrites).map_err(rewrite_journal_error)?;
        vulcan_core::scan::scan_vault_unlocked(paths, ScanMode::Incremental)
            .map_err(AppError::operation)?;
    }

    Ok(BulkMutationReport {
        dry_run,
        action: if value.is_some() {
            "bulk_update".to_string()
        } else {
            "bulk_unset".to_string()
        },
        filters: Vec::new(),
        key: key.to_string(),
        value: value.map(str::to_string),
        files: planned
            .into_iter()
            .map(|plan| RefactorFileReport {
                path: plan.path,
                changes: plan.changes,
            })
            .collect(),
    })
}

fn recheck_ordinary_property_routes(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    note_paths: &[&str],
) -> Result<(), AppError> {
    let current = resolve_permission_profile(paths, Some(&guard.selection().name))
        .map_err(AppError::operation)?;
    if &current != guard.selection() {
        return Err(AppError::operation_with_code(
            "permission_denied",
            "property mutation authority changed; retry the operation",
        ));
    }
    if let Some(collection) = load_mdbase_routing_collection(paths, guard)? {
        for path in note_paths {
            if is_mdbase_record_path(&collection, path).map_err(AppError::operation)? {
                return Err(AppError::operation_with_code(
                    "stale_state",
                    "mdbase collection changed during property mutation; retry the operation",
                ));
            }
        }
    }
    Ok(())
}

fn apply_managed_property_batch(
    paths: &VaultPaths,
    changes: &[MdbaseManagedNoteWriteChange<'_>],
    dry_run: bool,
    permission_profile: Option<&str>,
    verbosity: Verbosity,
) -> Result<(), AppError> {
    let operation = if changes.len() == 1 {
        MdbaseWriteOperation::Update
    } else {
        MdbaseWriteOperation::Batch
    };
    apply_managed_mdbase_note_writes(
        paths,
        &MdbaseManagedNoteWriteBatchRequest {
            changes,
            operation,
            mode: MdbaseManagedWriteMode::Validated,
            allow_mixed_paths: false,
            dry_run,
            permission_profile,
            verbosity,
        },
    )?
    .ok_or_else(|| AppError::operation("mdbase property batch contained no managed records"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;
    use vulcan_core::mdbase::list_mdbase_write_outbox;

    fn fixture() -> (tempfile::TempDir, VaultPaths) {
        let directory = tempdir().expect("temporary directory");
        fs::write(
            directory.path().join("mdbase.yaml"),
            "spec_version: \"0.3.0\"\nsettings:\n  exclude: [Archive/**]\n",
        )
        .expect("collection config");
        fs::create_dir_all(directory.path().join("_types")).expect("type directory");
        fs::write(
            directory.path().join("_types/task.md"),
            "---\nkind: mdbase.type\nname: task\nschema:\n  dialect: json-schema-2020-12\n  value:\n    type: object\n    required: [type, title]\n    properties:\n      type: {const: task}\n      title: {type: string}\n      status: {type: string}\n---\n",
        )
        .expect("task type");
        fs::create_dir_all(directory.path().join("tasks")).expect("records directory");
        for (path, title) in [("tasks/one.md", "One"), ("tasks/two.md", "Two")] {
            fs::write(
                directory.path().join(path),
                format!("---\ntype: task\ntitle: {title}\n---\nBody\n"),
            )
            .expect("record");
        }
        fs::create_dir_all(directory.path().join("Archive")).expect("archive directory");
        fs::write(
            directory.path().join("Archive/ordinary.md"),
            "---\ntitle: Ordinary\n---\nBody\n",
        )
        .expect("ordinary note");
        let paths = VaultPaths::new(directory.path());
        (directory, paths)
    }

    #[test]
    fn ordinary_property_routing_recheck_rejects_new_collection_membership() {
        let directory = tempdir().unwrap();
        let paths = VaultPaths::new(directory.path());
        let guard =
            ProfilePermissionGuard::new(&paths, resolve_permission_profile(&paths, None).unwrap());
        recheck_ordinary_property_routes(&paths, &guard, &["note.md"]).unwrap();
        fs::write(
            directory.path().join("mdbase.yaml"),
            "spec_version: '0.3.0'\n",
        )
        .unwrap();
        assert_eq!(
            recheck_ordinary_property_routes(&paths, &guard, &["note.md"])
                .unwrap_err()
                .code(),
            Some("stale_state")
        );
    }

    #[test]
    fn property_routing_requires_config_read_even_for_ordinary_notes() {
        let (directory, paths) = fixture();
        fs::create_dir(directory.path().join(".vulcan")).unwrap();
        fs::write(paths.config_file(), "[permissions.profiles.scoped]\nread = { allow = [\"folder:Archive/**\"], deny = [\"note:mdbase.yaml\"] }\nwrite = { allow = [\"folder:Archive/**\"] }\n").unwrap();
        let note_path = directory.path().join("Archive/ordinary.md");
        let before = fs::read_to_string(&note_path).unwrap();
        for config in [Some("secret: [invalid"), None] {
            match config {
                Some(config) => fs::write(directory.path().join("mdbase.yaml"), config).unwrap(),
                None => fs::remove_file(directory.path().join("mdbase.yaml")).unwrap(),
            }
            for dry_run in [true, false] {
                let error = apply_bulk_property_mutation(
                    &paths,
                    &["Archive/ordinary.md".into()],
                    "status",
                    Some("done"),
                    dry_run,
                    Some("scoped"),
                    Verbosity::Quiet,
                )
                .unwrap_err();
                assert_eq!(error.code(), Some("permission_denied"));
                assert_eq!(
                    error.message(),
                    "permission denied for required mdbase controls"
                );
                assert_eq!(fs::read_to_string(&note_path).unwrap(), before);
            }
        }
    }

    #[test]
    fn managed_property_updates_commit_as_one_validated_batch() {
        let (directory, paths) = fixture();
        let report = apply_bulk_property_mutation(
            &paths,
            &["tasks/one.md".to_string(), "tasks/two.md".to_string()],
            "status",
            Some("done"),
            false,
            None,
            Verbosity::Quiet,
        )
        .expect("property batch should succeed");

        assert_eq!(report.files.len(), 2);
        for path in ["tasks/one.md", "tasks/two.md"] {
            assert!(fs::read_to_string(directory.path().join(path))
                .expect("updated record")
                .contains("status: done"));
        }
        let outbox = list_mdbase_write_outbox(&paths).expect("outbox");
        assert_eq!(outbox.len(), 1);
        assert_eq!(outbox[0].operation, "batch");
        assert_eq!(outbox[0].paths.len(), 2);
    }

    #[test]
    fn invalid_managed_property_batch_fails_before_any_write() {
        let (directory, paths) = fixture();
        let before_one = fs::read_to_string(directory.path().join("tasks/one.md")).unwrap();
        let before_two = fs::read_to_string(directory.path().join("tasks/two.md")).unwrap();

        let error = apply_bulk_property_mutation(
            &paths,
            &["tasks/one.md".to_string(), "tasks/two.md".to_string()],
            "title",
            None,
            false,
            None,
            Verbosity::Quiet,
        )
        .expect_err("required property removal should fail");

        assert!(error.message().contains("schema_required"));
        assert_eq!(
            fs::read_to_string(directory.path().join("tasks/one.md")).unwrap(),
            before_one
        );
        assert_eq!(
            fs::read_to_string(directory.path().join("tasks/two.md")).unwrap(),
            before_two
        );
        assert!(!directory.path().join(".vulcan").exists());
    }

    #[test]
    fn rejected_mixed_property_batch_leaves_ordinary_notes_unchanged() {
        let (directory, paths) = fixture();
        let before_record = fs::read_to_string(directory.path().join("tasks/one.md")).unwrap();
        let before_ordinary =
            fs::read_to_string(directory.path().join("Archive/ordinary.md")).unwrap();

        let error = apply_bulk_property_mutation(
            &paths,
            &[
                "Archive/ordinary.md".to_string(),
                "tasks/one.md".to_string(),
            ],
            "title",
            None,
            false,
            None,
            Verbosity::Quiet,
        )
        .expect_err("required property removal should fail");

        assert!(error.message().contains("schema_required"));
        assert_eq!(
            fs::read_to_string(directory.path().join("tasks/one.md")).unwrap(),
            before_record
        );
        assert_eq!(
            fs::read_to_string(directory.path().join("Archive/ordinary.md")).unwrap(),
            before_ordinary
        );
        assert!(list_mdbase_write_outbox(&paths).expect("outbox").is_empty());
    }

    #[test]
    fn mixed_property_update_journals_records_and_preserves_ordinary_behavior() {
        let (directory, paths) = fixture();
        let report = apply_bulk_property_mutation(
            &paths,
            &[
                "tasks/one.md".to_string(),
                "Archive/ordinary.md".to_string(),
            ],
            "status",
            Some("active"),
            false,
            None,
            Verbosity::Quiet,
        )
        .expect("mixed update should succeed");

        assert_eq!(report.files.len(), 2);
        assert!(fs::read_to_string(directory.path().join("tasks/one.md"))
            .unwrap()
            .contains("status: active"));
        assert!(
            fs::read_to_string(directory.path().join("Archive/ordinary.md"))
                .unwrap()
                .contains("status: active")
        );
        let outbox = list_mdbase_write_outbox(&paths).expect("outbox");
        assert_eq!(outbox.len(), 1);
        assert_eq!(outbox[0].operation, "update");
        assert_eq!(outbox[0].paths[0].path, "tasks/one.md");
    }
}

#[cfg(test)]
mod update_where_tests {
    use super::*;
    use vulcan_core::{initialize_vulcan_dir, scan_vault};

    #[test]
    fn matching_notes_are_selected_once_and_changed_in_order() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        initialize_vulcan_dir(&paths).unwrap();
        std::fs::write(
            temporary.path().join("A.md"),
            "---\nstatus: draft\npriority: high\n---\nA\n",
        )
        .unwrap();
        std::fs::write(
            temporary.path().join("B.md"),
            "---\nstatus: draft\n---\nB\n",
        )
        .unwrap();
        std::fs::write(temporary.path().join("C.md"), "---\nstatus: done\n---\nC\n").unwrap();
        scan_vault(&paths, ScanMode::Full).unwrap();
        let changes = [
            PropertyChange {
                key: "status".to_string(),
                value: Some("done".to_string()),
            },
            PropertyChange {
                key: "priority".to_string(),
                value: None,
            },
        ];
        let filters = ["status = draft".to_string()];

        let preview = update_properties_where(
            &paths,
            &filters,
            &changes,
            true,
            true,
            None,
            Verbosity::Quiet,
        )
        .unwrap();
        assert_eq!(preview.len(), 2);
        assert!(std::fs::read_to_string(temporary.path().join("A.md"))
            .unwrap()
            .contains("draft"));

        let reports = update_properties_where(
            &paths,
            &filters,
            &changes,
            false,
            true,
            None,
            Verbosity::Quiet,
        )
        .unwrap();
        // The second change still applies to the notes the filter selected
        // before the first one changed their status.
        assert_eq!(reports[0].files.len(), 2);
        assert_eq!(reports[1].files.len(), 1);
        let a = std::fs::read_to_string(temporary.path().join("A.md")).unwrap();
        assert!(a.contains("status: done") && !a.contains("priority"), "{a}");
        assert!(std::fs::read_to_string(temporary.path().join("B.md"))
            .unwrap()
            .contains("status: done"));
        assert_eq!(
            select_notes_matching(&paths, &filters, None).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_crashed_bulk_property_mutation_rolls_back_at_the_next_scan_or_mutation() {
        for repair_by_scan in [true, false] {
            let temporary = tempfile::tempdir().unwrap();
            let paths = VaultPaths::new(temporary.path());
            initialize_vulcan_dir(&paths).unwrap();
            let notes = ["A.md", "B.md", "C.md"].map(String::from);
            for name in &notes {
                std::fs::write(temporary.path().join(name), "---\nstatus: draft\n---\n").unwrap();
            }
            scan_vault(&paths, ScanMode::Full).unwrap();
            vulcan_core::rewrite_journal::interrupt_after_steps_for_tests(Some(1));

            apply_bulk_property_mutation(
                &paths,
                &notes,
                "status",
                Some("done"),
                false,
                None,
                Verbosity::Quiet,
            )
            .expect_err("killed after the first note");
            let read = |name: &str| std::fs::read_to_string(temporary.path().join(name)).unwrap();
            assert!(read("A.md").contains("done"));
            assert!(read("B.md").contains("draft"));

            if repair_by_scan {
                scan_vault(&paths, ScanMode::Incremental).unwrap();
                for name in &notes {
                    assert!(read(name).contains("draft"), "{name}");
                }
            } else {
                // The next mutation repairs the vault, then plans all three notes.
                let report = apply_bulk_property_mutation(
                    &paths,
                    &notes,
                    "status",
                    Some("done"),
                    false,
                    None,
                    Verbosity::Quiet,
                )
                .unwrap();
                assert_eq!(report.files.len(), 3);
                for name in &notes {
                    assert!(read(name).contains("status: done"), "{name}");
                }
            }
        }
    }
}
