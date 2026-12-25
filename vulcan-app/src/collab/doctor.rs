//! What `vulcan doctor` reports about web co-editing on this device
//! (design §6.4, §6.6, §9.4, §10): documents that cannot save, text kept
//! as recovery records, logs that could not be replayed, and a full quota.

use super::log::CollabStore;
use super::recovery::list_recoveries;
use super::CollabSettings;
use crate::AppError;
use vulcan_core::{DoctorDiagnosticIssue, VaultPaths};

fn issue(code: &str, path: Option<&str>, message: String) -> DoctorDiagnosticIssue {
    DoctorDiagnosticIssue {
        document_path: path.map(str::to_string),
        message,
        byte_range: None,
        line: None,
        code: Some(code.to_string()),
        suggestions: Vec::new(),
    }
}

fn date(ms: u64) -> String {
    jiff::Timestamp::from_millisecond(i64::try_from(ms).unwrap_or(0)).map_or_else(
        |_| "an unknown time".to_string(),
        |timestamp| timestamp.strftime("%Y-%m-%d %H:%M UTC").to_string(),
    )
}

/// The co-editing issues of `paths`' vault on this device.
///
/// # Errors
///
/// When the store's index or a recovery record cannot be read.
pub fn collab_doctor_issues(paths: &VaultPaths) -> Result<Vec<DoctorDiagnosticIssue>, AppError> {
    let store = CollabStore::open(paths)?;
    if !store.root().exists() {
        return Ok(Vec::new());
    }
    collab_store_issues(&store, &CollabSettings::default())
}

/// [`collab_doctor_issues`] for one store and its limits.
///
/// # Errors
///
/// As [`collab_doctor_issues`].
pub fn collab_store_issues(
    store: &CollabStore,
    settings: &CollabSettings,
) -> Result<Vec<DoctorDiagnosticIssue>, AppError> {
    let mut issues = Vec::new();
    for (path, entry) in &store.index()?.paths {
        if let Some(unflushed) = &entry.unflushed {
            issues.push(issue(
                "collab-unflushed",
                Some(path),
                format!(
                    "co-editing has not saved this note since {}: {}. The text stays with the \
                     open document; fix the cause (often the profile's write access or an \
                     mdbase rule) and it saves on the next change, or after {} h it becomes a \
                     recovery record",
                    date(unflushed.since_ms),
                    unflushed.reason,
                    settings.unflushed_retention.as_secs() / 3600
                ),
            ));
        }
    }
    for record in list_recoveries(store)? {
        issues.push(issue(
            "collab-recovery",
            Some(&record.path),
            format!(
                "co-edited text that could not reach this note is kept as recovery record {} \
                 ({}, {}); restore it with `vulcan web collab recoveries --restore {}` or \
                 discard it with `--discard {}`",
                record.id,
                record.reason,
                date(record.created_ms),
                record.id,
                record.id
            ),
        ));
    }
    for name in store.broken_logs()? {
        issues.push(issue(
            "collab-recovery-failed",
            None,
            format!(
                "the co-editing log {name} could not be read and was moved to {}; nothing was \
                 replayed into the note. Clients of that epoch were told it ended unsaved and \
                 keep their own copies; delete the file once nobody needs it",
                store.broken_dir().display()
            ),
        ));
    }
    let used = store.usage_bytes();
    if used >= settings.max_store_bytes {
        issues.push(issue(
            "collab-quota",
            None,
            format!(
                "co-editing logs and recovery records use {} MiB of this vault's {} MiB, so \
                 notes not already open cannot be co-edited; restore or discard recovery records",
                used >> 20,
                settings.max_store_bytes >> 20
            ),
        ));
    }
    Ok(issues)
}

#[cfg(test)]
mod tests {
    use super::super::log::{EpochState, Unflushed};
    use super::super::recovery::RecoveryRecord;
    use super::*;

    #[test]
    fn unflushed_documents_recovery_records_broken_logs_and_the_quota_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let store = CollabStore::at(dir.path().join("collab"));
        let settings = CollabSettings::default();
        assert!(collab_store_issues(&store, &settings).unwrap().is_empty());

        store
            .update_index(|index| {
                index.set("Plan.md", "E1", EpochState::Live, 1);
                index.set("Fine.md", "E2", EpochState::Parked, 1);
                index.set_unflushed(
                    "E1",
                    Some(&Unflushed {
                        reason: "permission denied".into(),
                        since_ms: 1,
                    }),
                );
            })
            .unwrap();
        let record = RecoveryRecord::new("Gone.md", "E3", "text".into(), Vec::new(), "orphaned");
        record.save(&store).unwrap();
        std::fs::create_dir_all(store.broken_dir()).unwrap();
        std::fs::write(store.broken_dir().join("E4.ylog"), b"junk").unwrap();

        let issues = collab_store_issues(&store, &settings).unwrap();
        let codes: Vec<(&str, Option<&str>)> = issues
            .iter()
            .map(|issue| {
                (
                    issue.code.as_deref().unwrap(),
                    issue.document_path.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            codes,
            [
                ("collab-unflushed", Some("Plan.md")),
                ("collab-recovery", Some("Gone.md")),
                ("collab-recovery-failed", None),
            ]
        );
        assert!(issues[0].message.contains("permission denied"));
        assert!(issues[1]
            .message
            .contains(&format!("--restore {}", record.id)));

        let tight = CollabSettings {
            max_store_bytes: 1,
            ..CollabSettings::default()
        };
        let issues = collab_store_issues(&store, &tight).unwrap();
        assert_eq!(issues.last().unwrap().code.as_deref(), Some("collab-quota"));
    }
}
