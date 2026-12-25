use crate::browse::{move_note_with_profile, move_notes_journaled};
use crate::config::{
    apply_config_batch_report, plan_config_batch_report, ConfigMutationOperation, ConfigTarget,
};
use crate::export::execute_export_query;
use crate::AppError;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use toml::Value as TomlValue;
use vulcan_core::{load_vault_config, FolderNotesConfig, MoveSummary, VaultPaths};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderNoteConversionRequest {
    pub source: Option<FolderNotesConfig>,
    pub destination: FolderNotesConfig,
    pub dry_run: bool,
    /// The profile the moves run under; a collection record among them is
    /// moved through a validated mdbase rename.
    pub permission_profile: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FolderNoteMovePlan {
    pub folder: String,
    pub source_path: String,
    pub destination_path: String,
    pub rewritten_files: Vec<vulcan_core::RewrittenFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FolderNoteConversionReport {
    pub dry_run: bool,
    pub source: FolderNotesConfig,
    pub destination: FolderNotesConfig,
    pub moves: Vec<FolderNoteMovePlan>,
    pub config_path: PathBuf,
    pub config_updated: bool,
    #[serde(skip_serializing)]
    pub changed_paths: Vec<String>,
}

/// Applies the planned moves together, so they land all or none: a failure
/// rolls back the moves before it, and a crash is rolled back by the next
/// scan, move, or refactor. `None` when a move touches an mdbase record;
/// those moves go one validated rename at a time instead.
fn apply_moves_journaled(
    paths: &VaultPaths,
    preflight: &[(String, String, String, MoveSummary)],
    request: &FolderNoteConversionRequest,
) -> Result<Option<std::vec::IntoIter<MoveSummary>>, AppError> {
    let moves = preflight
        .iter()
        .map(|(_, source, destination, _)| (source.clone(), destination.clone()))
        .collect::<Vec<_>>();
    Ok(
        move_notes_journaled(paths, &moves, request.permission_profile.as_deref())?
            .map(Vec::into_iter),
    )
}

pub fn convert_folder_notes(
    paths: &VaultPaths,
    request: &FolderNoteConversionRequest,
) -> Result<FolderNoteConversionReport, AppError> {
    let (source, planned, config_plan) = {
        let _read_guard = vulcan_core::ordinary_write::acquire_consistent_ordinary_read(paths)
            .map_err(|error| AppError::operation_with_code(error.code, error.message))?;
        let current = load_vault_config(paths).config.folder_notes;
        let source = request.source.clone().unwrap_or(current);
        source.validate().map_err(AppError::operation)?;
        request
            .destination
            .validate()
            .map_err(AppError::operation)?;

        let planned = plan_conversion_paths(paths, &source, &request.destination)?;

        let config_plan = plan_config_batch_report(
            paths,
            &[
                ConfigMutationOperation::Set {
                    key: "folder_notes.placement".to_string(),
                    value: TomlValue::String(
                        match request.destination.placement {
                            vulcan_core::FolderNotePlacement::Inside => "inside",
                            vulcan_core::FolderNotePlacement::Outside => "outside",
                        }
                        .to_string(),
                    ),
                },
                ConfigMutationOperation::Set {
                    key: "folder_notes.name".to_string(),
                    value: TomlValue::String(request.destination.name.clone()),
                },
            ],
            ConfigTarget::Shared,
            request.dry_run,
        )?;
        (source, planned, config_plan)
    };

    // Validate every move before writing the first file. The applied pass is
    // still retryable: shared config changes only after all moves complete.
    let mut preflight = Vec::new();
    for (folder, (source_path, destination_path)) in &planned {
        let summary = move_note_with_profile(
            paths,
            source_path,
            destination_path,
            true,
            request.permission_profile.as_deref(),
        )?;
        preflight.push((
            folder.clone(),
            source_path.clone(),
            destination_path.clone(),
            summary,
        ));
    }

    let mut journaled = if request.dry_run {
        None
    } else {
        apply_moves_journaled(paths, &preflight, request)?
    };
    let mut moves = Vec::new();
    let mut changed_paths = BTreeSet::new();
    for (folder, source_path, destination_path, planned_summary) in preflight {
        let MoveSummary {
            rewritten_files, ..
        } = if request.dry_run {
            planned_summary
        } else if let Some(summaries) = journaled.as_mut() {
            summaries
                .next()
                .ok_or_else(|| AppError::operation("journaled move summary missing"))?
        } else {
            move_note_with_profile(
                paths,
                &source_path,
                &destination_path,
                false,
                request.permission_profile.as_deref(),
            )?
        };
        changed_paths.insert(source_path.clone());
        changed_paths.insert(destination_path.clone());
        changed_paths.extend(rewritten_files.iter().map(|file| file.path.clone()));
        moves.push(FolderNoteMovePlan {
            folder,
            source_path,
            destination_path,
            rewritten_files,
        });
    }

    if config_plan.updated {
        changed_paths.insert(config_plan.config_path.to_string_lossy().into_owned());
    }
    if !request.dry_run {
        apply_config_batch_report(paths, config_plan.clone())?;
    }

    Ok(FolderNoteConversionReport {
        dry_run: request.dry_run,
        source,
        destination: request.destination.clone(),
        moves,
        config_path: config_plan.config_path,
        config_updated: config_plan.updated,
        changed_paths: changed_paths.into_iter().collect(),
    })
}

fn plan_conversion_paths(
    paths: &VaultPaths,
    source: &FolderNotesConfig,
    destination: &FolderNotesConfig,
) -> Result<BTreeMap<String, (String, String)>, AppError> {
    let query = execute_export_query(paths, None, None, None)?;
    let note_paths = query
        .notes
        .iter()
        .map(|note| note.document_path.clone())
        .collect::<BTreeSet<_>>();
    let mut planned = BTreeMap::<String, (String, String)>::new();
    let mut destinations = BTreeMap::<String, String>::new();

    for note_path in &note_paths {
        let Some(folder) = source.folder_for_note_path(note_path) else {
            continue;
        };
        if !paths.vault_root().join(&folder).is_dir() {
            continue;
        }
        let destination_path = destination.note_path_for_folder(&folder).ok_or_else(|| {
            AppError::operation(format!(
                "cannot map folder `{folder}` with the destination folder-note convention"
            ))
        })?;
        if destination_path == *note_path {
            continue;
        }
        let destination_case_key = destination_path.to_lowercase();
        if let Some(existing) = destinations.insert(destination_case_key, note_path.clone()) {
            return Err(AppError::operation(format!(
                "folder-note conversion collision: `{existing}` and `{note_path}` both map to `{destination_path}`"
            )));
        }
        planned.insert(folder, (note_path.clone(), destination_path));
    }

    let planned_sources = planned
        .values()
        .map(|(source_path, _)| source_path.as_str())
        .collect::<BTreeSet<_>>();
    for (source_path, destination_path) in planned.values() {
        if planned_sources.contains(destination_path.as_str()) {
            return Err(AppError::operation(format!(
                "folder-note conversion collision: destination `{destination_path}` is also a planned source"
            )));
        }
        reject_destination_collision(paths, source_path, destination_path)?;
    }

    Ok(planned)
}

fn reject_destination_collision(
    paths: &VaultPaths,
    source_path: &str,
    destination_path: &str,
) -> Result<(), AppError> {
    let destination = paths.vault_root().join(destination_path);
    let parent = destination.parent().unwrap_or_else(|| paths.vault_root());
    let Some(destination_name) = destination.file_name() else {
        return Err(AppError::operation(format!(
            "invalid folder-note destination `{destination_path}`"
        )));
    };
    if !parent.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(parent).map_err(AppError::operation)? {
        let entry = entry.map_err(AppError::operation)?;
        if entry.file_name().eq_ignore_ascii_case(destination_name) {
            let relative = entry
                .path()
                .strip_prefix(paths.vault_root())
                .unwrap_or(entry.path().as_path())
                .to_string_lossy()
                .replace('\\', "/");
            if relative != source_path {
                if entry.file_name() == destination_name {
                    return Err(AppError::operation(format!(
                        "folder-note conversion would overwrite existing `{destination_path}`"
                    )));
                }
                return Err(AppError::operation(format!(
                    "folder-note conversion has a case-insensitive conflict: `{destination_path}` conflicts with `{relative}`"
                )));
            }
        }
    }
    if destination.exists() {
        return Err(AppError::operation(format!(
            "folder-note conversion would overwrite existing `{destination_path}`"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Serialize;
    use std::fs;
    use tempfile::tempdir;
    use vulcan_core::{scan_vault, FolderNotePlacement, ScanMode};

    fn convention(placement: FolderNotePlacement, name: &str) -> FolderNotesConfig {
        FolderNotesConfig {
            placement,
            name: name.to_string(),
        }
    }

    fn initialized_vault() -> (tempfile::TempDir, VaultPaths) {
        let temp = tempdir().expect("temp dir");
        fs::create_dir_all(temp.path().join(".vulcan")).expect("vulcan dir");
        let paths = VaultPaths::new(temp.path());
        (temp, paths)
    }

    #[test]
    fn folder_note_preview_and_apply_refuse_pending_ordinary_write_journal() {
        #[derive(Serialize)]
        struct JournalFixture<'a> {
            version: u32,
            transaction_id: &'a str,
            changes: Vec<vulcan_core::ordinary_write::OrdinaryWriteChange>,
            digest: String,
        }

        let (temporary, paths) = initialized_vault();
        fs::create_dir_all(temporary.path().join("Projects")).expect("folder");
        fs::write(
            temporary.path().join("Projects/Projects.md"),
            "# Projects\n",
        )
        .expect("folder note");
        fs::write(temporary.path().join("Inbox.md"), "old\n").expect("inbox");
        scan_vault(&paths, ScanMode::Full).expect("scan");
        let directory = paths
            .operational_state_dir()
            .expect("operational state")
            .join("ordinary-write");
        fs::create_dir_all(&directory).expect("journal directory");
        let mut journal = JournalFixture {
            version: 1,
            transaction_id: "01ARZ3NDEKTSV4RRFFQ69G5FAV",
            changes: vec![vulcan_core::ordinary_write::OrdinaryWriteChange {
                path: "Inbox.md".to_string(),
                before: Some("old\n".to_string()),
                after: Some("new\n".to_string()),
            }],
            digest: String::new(),
        };
        journal.digest = blake3::hash(&serde_json::to_vec(&journal).expect("journal bytes"))
            .to_hex()
            .to_string();
        let journal_path = directory.join("journal.json");
        fs::write(
            &journal_path,
            serde_json::to_vec(&journal).expect("sealed journal"),
        )
        .expect("pending journal");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&journal_path, fs::Permissions::from_mode(0o600))
                .expect("owner-only journal");
        }

        for dry_run in [true, false] {
            let error = convert_folder_notes(
                &paths,
                &FolderNoteConversionRequest {
                    source: None,
                    destination: convention(FolderNotePlacement::Inside, "index"),
                    dry_run,
                    permission_profile: None,
                },
            )
            .expect_err("folder-note conversion must fail closed");
            assert_eq!(error.code(), Some("ordinary_write_pending"));
        }
        assert!(temporary.path().join("Projects/Projects.md").is_file());
        assert!(!temporary.path().join("Projects/index.md").exists());
        vulcan_core::ordinary_write::recover_ordinary_write_batch(&paths)
            .expect("recover pending batch")
            .expect("pending batch");
        assert!(convert_folder_notes(
            &paths,
            &FolderNoteConversionRequest {
                source: None,
                destination: convention(FolderNotePlacement::Inside, "index"),
                dry_run: true,
                permission_profile: None,
            }
        )
        .is_ok());
    }

    #[test]
    fn converts_nested_inside_folder_names_to_index_notes_and_updates_config() {
        let (temp, paths) = initialized_vault();
        fs::create_dir_all(temp.path().join("Projects/Deep")).expect("nested folders");
        fs::write(
            temp.path().join("Projects/Projects.md"),
            "# Projects\n\n[Deep](Deep/Deep.md)\n",
        )
        .expect("parent note");
        fs::write(temp.path().join("Projects/Deep/Deep.md"), "# Deep\n").expect("nested note");
        scan_vault(&paths, ScanMode::Full).expect("scan");

        let report = convert_folder_notes(
            &paths,
            &FolderNoteConversionRequest {
                source: None,
                destination: convention(FolderNotePlacement::Inside, "index"),
                dry_run: false,
                permission_profile: None,
            },
        )
        .expect("conversion");

        assert_eq!(report.moves.len(), 2);
        assert!(temp.path().join("Projects/index.md").is_file());
        assert!(temp.path().join("Projects/Deep/index.md").is_file());
        assert!(!temp.path().join("Projects/Projects.md").exists());
        assert!(fs::read_to_string(temp.path().join(".vulcan/config.toml"))
            .expect("config")
            .contains("name = \"index\""));
        assert_eq!(
            load_vault_config(&paths).config.folder_notes,
            convention(FolderNotePlacement::Inside, "index")
        );
    }

    #[test]
    fn a_conversion_is_all_or_nothing_across_a_crash_or_a_failed_move() {
        // A crash after the first move's file move, a crash after the whole
        // first move, and a failure on the second move.
        for (kill_after, block_second) in [(Some(1), false), (Some(2), false), (None, true)] {
            let (temp, paths) = initialized_vault();
            fs::create_dir_all(temp.path().join("Projects/Deep")).expect("nested folders");
            let parent = "# Projects\n\n[Deep](Deep/Deep.md)\n";
            fs::write(temp.path().join("Projects/Projects.md"), parent).expect("parent");
            fs::write(temp.path().join("Projects/Deep/Deep.md"), "# Deep\n").expect("nested");
            fs::write(temp.path().join("Home.md"), "[[Projects/Projects]]\n").expect("home");
            scan_vault(&paths, ScanMode::Full).expect("scan");
            let config_before =
                fs::read_to_string(temp.path().join(".vulcan/config.toml")).unwrap_or_default();
            vulcan_core::rewrite_journal::interrupt_after_steps_for_tests(kill_after);
            let request = FolderNoteConversionRequest {
                source: None,
                destination: convention(FolderNotePlacement::Inside, "index"),
                dry_run: false,
                permission_profile: None,
            };
            if block_second {
                // The preflight passes; the second move then finds its destination taken.
                let preview = convert_folder_notes(
                    &paths,
                    &FolderNoteConversionRequest {
                        dry_run: true,
                        ..request.clone()
                    },
                )
                .expect("preview");
                assert_eq!(preview.moves.len(), 2);
                let second = &preview.moves[1].destination_path;
                let blocked = move_notes_journaled(
                    &paths,
                    &[
                        (
                            preview.moves[0].source_path.clone(),
                            preview.moves[0].destination_path.clone(),
                        ),
                        (preview.moves[1].source_path.clone(), "Home.md".to_string()),
                    ],
                    None,
                );
                assert!(blocked.is_err(), "{second}: destination exists");
            } else {
                convert_folder_notes(&paths, &request).expect_err("killed part-way");
                scan_vault(&paths, ScanMode::Incremental).expect("recovery scan");
            }

            assert_eq!(
                fs::read_to_string(temp.path().join("Projects/Projects.md")).expect("parent"),
                parent,
                "{kill_after:?}"
            );
            assert!(temp.path().join("Projects/Deep/Deep.md").is_file());
            assert!(!temp.path().join("Projects/index.md").exists());
            assert!(!temp.path().join("Projects/Deep/index.md").exists());
            assert_eq!(
                fs::read_to_string(temp.path().join("Home.md")).expect("home"),
                "[[Projects/Projects]]\n"
            );
            assert_eq!(
                fs::read_to_string(temp.path().join(".vulcan/config.toml")).unwrap_or_default(),
                config_before
            );
            // The rolled-back vault converts cleanly.
            assert_eq!(
                convert_folder_notes(&paths, &request)
                    .expect("conversion")
                    .moves
                    .len(),
                2
            );
            assert!(temp.path().join("Projects/Deep/index.md").is_file());
        }
    }

    #[test]
    fn dry_run_is_deterministic_and_does_not_mutate_files_or_config() {
        let (temp, paths) = initialized_vault();
        fs::create_dir_all(temp.path().join("Projects")).expect("folder");
        fs::write(temp.path().join("Projects/Projects.md"), "# Projects\n").expect("note");
        scan_vault(&paths, ScanMode::Full).expect("scan");
        let request = FolderNoteConversionRequest {
            source: None,
            destination: convention(FolderNotePlacement::Outside, "{{folder_name}}"),
            dry_run: true,
            permission_profile: None,
        };

        let first = convert_folder_notes(&paths, &request).expect("first plan");
        let second = convert_folder_notes(&paths, &request).expect("second plan");

        assert_eq!(first, second);
        assert!(temp.path().join("Projects/Projects.md").is_file());
        assert!(!temp.path().join("Projects.md").exists());
        assert!(!temp.path().join(".vulcan/config.toml").exists());
    }

    #[test]
    fn rejects_existing_and_case_insensitive_destinations() {
        let (temp, paths) = initialized_vault();
        fs::create_dir_all(temp.path().join("Projects")).expect("folder");
        fs::write(temp.path().join("Projects/Projects.md"), "# Projects\n").expect("source");
        fs::write(temp.path().join("Projects/INDEX.md"), "# Existing\n").expect("conflict");
        scan_vault(&paths, ScanMode::Full).expect("scan");

        let error = convert_folder_notes(
            &paths,
            &FolderNoteConversionRequest {
                source: None,
                destination: convention(FolderNotePlacement::Inside, "index"),
                dry_run: true,
                permission_profile: None,
            },
        )
        .expect_err("case conflict must fail");

        assert!(error.to_string().contains("case-insensitive conflict"));
        assert!(temp.path().join("Projects/Projects.md").is_file());
    }

    #[test]
    fn reports_exact_destination_as_an_overwrite() {
        let (temp, paths) = initialized_vault();
        fs::create_dir_all(temp.path().join("Projects")).expect("folder");
        fs::write(temp.path().join("Projects/Projects.md"), "# Projects\n").expect("source");
        fs::write(temp.path().join("Projects/index.md"), "# Existing\n").expect("destination");

        let error =
            reject_destination_collision(&paths, "Projects/Projects.md", "Projects/index.md")
                .expect_err("exact destination must fail");

        assert!(error.to_string().contains("would overwrite existing"));
    }

    #[test]
    fn supports_explicit_readme_source_and_outside_destination() {
        let (temp, paths) = initialized_vault();
        fs::create_dir_all(temp.path().join("Guides")).expect("folder");
        fs::write(temp.path().join("Guides/README.md"), "# Guides\n").expect("source");
        scan_vault(&paths, ScanMode::Full).expect("scan");

        let report = convert_folder_notes(
            &paths,
            &FolderNoteConversionRequest {
                source: Some(convention(FolderNotePlacement::Inside, "README")),
                destination: convention(FolderNotePlacement::Outside, "{{folder_name}}"),
                dry_run: false,
                permission_profile: None,
            },
        )
        .expect("conversion");

        assert_eq!(report.moves[0].destination_path, "Guides.md");
        assert!(temp.path().join("Guides.md").is_file());
    }

    #[test]
    fn collection_records_move_through_a_journaled_mdbase_rename() {
        let (temp, paths) = initialized_vault();
        fs::write(temp.path().join("mdbase.yaml"), "spec_version: '0.3.0'\n").expect("collection");
        fs::create_dir_all(temp.path().join("Guides")).expect("folder");
        fs::write(temp.path().join("Guides/README.md"), "# Guides\n").expect("source");
        scan_vault(&paths, ScanMode::Full).expect("scan");

        convert_folder_notes(
            &paths,
            &FolderNoteConversionRequest {
                source: Some(convention(FolderNotePlacement::Inside, "README")),
                destination: convention(FolderNotePlacement::Outside, "{{folder_name}}"),
                dry_run: false,
                permission_profile: None,
            },
        )
        .expect("conversion");

        assert!(temp.path().join("Guides.md").is_file());
        let outbox = vulcan_core::mdbase::list_mdbase_write_outbox(&paths).expect("outbox");
        assert_eq!(outbox.len(), 1, "{outbox:?}");
        assert_eq!(outbox[0].operation, "rename");
    }
}
