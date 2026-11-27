use super::{
    mdbase_content_revision, verify_mdbase_write_preview_with_control_filter, MdbaseWritePreview,
    MdbaseWritePreviewChange, MdbaseWritePreviewVerification,
};
use crate::paths::{ensure_vulcan_dir, secure_read_to_string, VaultPaths};
use crate::permissions::PermissionFilter;
use crate::write_lock::{acquire_read_lock, acquire_write_lock, ReadLockGuard};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{Display, Formatter};
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tempfile::NamedTempFile;
use ulid::Ulid;

pub const MDBASE_WRITE_JOURNAL_VERSION: u32 = 1;
pub const MDBASE_WRITE_MAX_CHANGED_FILES: usize = 1_000;
pub const MDBASE_WRITE_MAX_ARTIFACT_BYTES: u64 = 64 * 1024 * 1024;
const MDBASE_WRITE_MAX_JOURNAL_BYTES: u64 = 512 * 1024 * 1024;
const MDBASE_WRITE_STATE_DIR: &str = "mdbase-write";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdbaseWriteApplyRequest<'a> {
    pub preview: &'a MdbaseWritePreview,
    pub verification: MdbaseWritePreviewVerification<'a>,
    pub idempotency_key: &'a str,
}

#[derive(Debug)]
pub struct MdbaseConsistentReadGuard {
    _lock: ReadLockGuard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MdbaseWriteOutcomeStatus {
    Committed,
    CommittedWithFollowUpFailure,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MdbaseWriteOutcome {
    pub transaction_id: String,
    pub plan_id: String,
    pub status: MdbaseWriteOutcomeStatus,
    pub changed_paths: Vec<String>,
    pub follow_up_error: Option<String>,
    pub replayed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MdbaseWritePathEvent {
    pub path: String,
    pub before_revision: Option<String>,
    pub after_revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MdbaseWriteOutboxEvent {
    pub version: u32,
    pub transaction_id: String,
    pub plan_id: String,
    pub operation: String,
    pub committed_at: String,
    pub paths: Vec<MdbaseWritePathEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MdbaseWriteTransactionError {
    pub code: String,
    pub message: String,
    pub transaction_id: Option<String>,
    pub path: Option<String>,
}

impl MdbaseWriteTransactionError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            transaction_id: None,
            path: None,
        }
    }

    fn io(context: &str, error: impl Display) -> Self {
        Self::new("transaction_io_error", format!("{context}: {error}"))
    }

    fn blocked(transaction_id: &str, path: &str) -> Self {
        Self {
            code: "recovery_blocked".to_string(),
            message: "mdbase transaction recovery found externally changed bytes; review them with `vulcan repair mdbase-write status`".to_string(),
            transaction_id: Some(transaction_id.to_string()),
            path: Some(path.to_string()),
        }
    }

    fn from_preview(error: super::MdbaseWritePreviewError) -> Self {
        Self {
            code: error.code,
            message: error.message,
            transaction_id: None,
            path: error.path,
        }
    }
}

impl Display for MdbaseWriteTransactionError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for MdbaseWriteTransactionError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum JournalPhase {
    Preparing,
    Staged,
    Applying,
    CommitDecided,
    Consistent,
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct OperationIdentity {
    caller_id: String,
    instance_id: String,
    idempotency_key: String,
    plan_digest: String,
    input_digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RecoveryConflict {
    path: String,
    observed: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CaseOnlyRename {
    from: String,
    to: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct WriteJournal {
    version: u32,
    transaction_id: String,
    identity: OperationIdentity,
    preview: MdbaseWritePreview,
    phase: JournalPhase,
    planned_directories: Vec<String>,
    created_directories: Vec<String>,
    case_only_renames: Vec<CaseOnlyRename>,
    applied_paths: Vec<String>,
    committed_at: Option<String>,
    follow_up_error: Option<String>,
    conflict: Option<RecoveryConflict>,
    digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct IdempotencyReceipt {
    version: u32,
    identity: OperationIdentity,
    outcome: MdbaseWriteOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecoveryDirection {
    RollBack,
    RollForward,
}

/// Apply one bounded mdbase batch under the shared vault write lock.
///
/// `reconcile` updates rebuildable projections after the durable commit
/// decision. Its failure is returned as a committed follow-up failure and is
/// retained for recovery; it never makes the canonical write retryable.
pub fn apply_mdbase_write_transaction<F>(
    paths: &VaultPaths,
    collection: &super::MdbaseCollection,
    request: &MdbaseWriteApplyRequest<'_>,
    reconcile: F,
) -> Result<MdbaseWriteOutcome, MdbaseWriteTransactionError>
where
    F: FnMut(&MdbaseWriteOutboxEvent) -> Result<(), String>,
{
    apply_with_boundary_hook(paths, collection, request, reconcile, |_| Ok(()))
}

/// Apply one bounded mdbase batch with a blocking application-layer preflight.
///
/// The preflight runs under the vault write lock, after recovery, idempotency
/// replay detection, and preview verification, but before journal creation or
/// canonical mutation. This lets reusable orchestration dispatch blocking
/// lifecycle hooks exactly once without opening a time-of-check/time-of-use
/// window.
pub fn apply_mdbase_write_transaction_with_preflight<P, F>(
    paths: &VaultPaths,
    collection: &super::MdbaseCollection,
    request: &MdbaseWriteApplyRequest<'_>,
    preflight: P,
    reconcile: F,
) -> Result<MdbaseWriteOutcome, MdbaseWriteTransactionError>
where
    P: FnOnce() -> Result<(), String>,
    F: FnMut(&MdbaseWriteOutboxEvent) -> Result<(), String>,
{
    apply_with_preflight_boundary_hook(paths, collection, request, preflight, reconcile, |_| Ok(()))
}

/// Apply with control-read authorization at both dependency rechecks. The
/// application still owns record/write authority and recovery-service authority.
pub fn apply_mdbase_write_transaction_with_control_filter<P, F>(
    paths: &VaultPaths,
    collection: &super::MdbaseCollection,
    request: &MdbaseWriteApplyRequest<'_>,
    control_filter: Option<&PermissionFilter>,
    preflight: P,
    reconcile: F,
) -> Result<MdbaseWriteOutcome, MdbaseWriteTransactionError>
where
    P: FnOnce() -> Result<(), String>,
    F: FnMut(&MdbaseWriteOutboxEvent) -> Result<(), String>,
{
    apply_with_control_filter_boundary_hook(
        paths,
        collection,
        request,
        control_filter,
        preflight,
        reconcile,
        |_| Ok(()),
    )
}

/// Whether applying `request` would not reach its preflight: a receipt for
/// its idempotency key exists (the apply replays it) or cannot be read (the
/// apply reports that). Callers that dispatch blocking hooks before taking
/// the write lock use this to dispatch them once per applied write; it
/// reads without the lock.
#[must_use]
pub fn mdbase_write_skips_preflight(
    paths: &VaultPaths,
    request: &MdbaseWriteApplyRequest<'_>,
) -> bool {
    operation_identity(request)
        .and_then(|identity| load_receipt(paths, &identity))
        .map_or(true, |receipt| receipt.is_some())
}

/// Recover the single vault-wide mdbase write journal, if present.
///
/// Cooperating reads, scans, mutations, and sync entrypoints call this while
/// holding (or before acquiring) their normal shared write-serialization path.
pub fn recover_mdbase_write_transaction<F>(
    paths: &VaultPaths,
    collection: &super::MdbaseCollection,
    reconcile: F,
) -> Result<Option<MdbaseWriteOutcome>, MdbaseWriteTransactionError>
where
    F: FnMut(&MdbaseWriteOutboxEvent) -> Result<(), String>,
{
    let _lock = acquire_write_lock(paths).map_err(|error| {
        MdbaseWriteTransactionError::io("failed to acquire vault write lock", error)
    })?;
    recover_locked(paths, collection, reconcile)
}

/// One path of a pending mdbase write as recovery would find it. Digests
/// only; a review never exposes record contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MdbaseWriteReviewChange {
    pub path: String,
    /// `before`, `after`, or `diverged` (neither journaled version).
    pub state: &'static str,
    pub before_digest: Option<String>,
    pub after_digest: Option<String>,
    pub current_digest: Option<String>,
}

/// A pending mdbase write transaction and what recovery would do with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MdbaseWriteReview {
    pub transaction_id: String,
    pub operation: String,
    /// `roll_back` before the commit decision, `roll_forward` after it,
    /// `finish` once files are consistent, or `blocked` after recovery found
    /// files edited outside the transaction.
    pub recovery: &'static str,
    /// Recovery can complete without a manual decision.
    pub recoverable: bool,
    pub blocked_path: Option<String>,
    pub changes: Vec<MdbaseWriteReviewChange>,
    /// Binds an explicit repair decision to this journal and these bytes.
    pub review_token: String,
}

/// Outcome of [`accept_current_mdbase_write_transaction`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MdbaseWriteAcceptCurrentOutcome {
    pub transaction_id: String,
    pub changed_paths: Vec<String>,
    /// Where the retired journal, with both journaled versions, was kept.
    pub retired_journal: Option<String>,
    pub dry_run: bool,
}

/// Inspect a pending mdbase write without changing files. Callers authorize
/// every reported path before showing the review.
pub fn inspect_mdbase_write_transaction(
    paths: &VaultPaths,
    collection: &super::MdbaseCollection,
) -> Result<Option<MdbaseWriteReview>, MdbaseWriteTransactionError> {
    let journal = match load_journal(paths)? {
        Some(journal) => journal,
        None => match load_parked_journals(paths)?.into_iter().next() {
            Some(journal) => journal,
            None => return Ok(None),
        },
    };
    ensure_collection_identity(collection, &journal.preview.collection_root)?;
    review_journal(collection, &journal).map(Some)
}

fn review_journal(
    collection: &super::MdbaseCollection,
    journal: &WriteJournal,
) -> Result<MdbaseWriteReview, MdbaseWriteTransactionError> {
    let mut changes = Vec::with_capacity(journal.preview.changes.len());
    let mut diverged = false;
    for change in &journal.preview.changes {
        let current = read_optional(collection, &change.path).map_err(|error| {
            MdbaseWriteTransactionError::io("failed to read pending mdbase record", error)
        })?;
        let state = if current == change.before {
            "before"
        } else if current == change.after {
            "after"
        } else {
            diverged = true;
            "diverged"
        };
        let digest =
            |value: &Option<String>| value.as_deref().map(|value| sha256(value.as_bytes()));
        changes.push(MdbaseWriteReviewChange {
            path: change.path.clone(),
            state,
            before_digest: digest(&change.before),
            after_digest: digest(&change.after),
            current_digest: digest(&current),
        });
    }
    let recovery = match journal.phase {
        JournalPhase::Preparing | JournalPhase::Staged | JournalPhase::Applying => "roll_back",
        JournalPhase::CommitDecided => "roll_forward",
        JournalPhase::Consistent => "finish",
        JournalPhase::Blocked => "blocked",
    };
    let token = serde_json::to_vec(&(&journal.digest, &changes)).map_err(|error| {
        MdbaseWriteTransactionError::io("failed to serialize mdbase write review", error)
    })?;
    Ok(MdbaseWriteReview {
        transaction_id: journal.transaction_id.clone(),
        operation: journal.preview.operation.clone(),
        recovery,
        recoverable: journal.phase != JournalPhase::Blocked
            && (journal.phase == JournalPhase::Consistent || !diverged),
        blocked_path: journal
            .conflict
            .as_ref()
            .map(|conflict| conflict.path.clone()),
        changes,
        review_token: sha256(&token),
    })
}

/// Retire a pending mdbase write that recovery cannot complete, after a
/// person has reconciled its files. Record bytes are not changed. The
/// journal, with both journaled versions of every path, is kept under the
/// transaction state's `retired/` directory as evidence. A stale review
/// token or a recoverable transaction is refused.
pub fn accept_current_mdbase_write_transaction(
    paths: &VaultPaths,
    collection: &super::MdbaseCollection,
    transaction_id: &str,
    review_token: &str,
    dry_run: bool,
) -> Result<MdbaseWriteAcceptCurrentOutcome, MdbaseWriteTransactionError> {
    let _lock = acquire_write_lock(paths).map_err(|error| {
        MdbaseWriteTransactionError::io("failed to acquire vault write lock", error)
    })?;
    let parked = parked_journal_path(paths, transaction_id);
    let (journal, is_parked) = match load_journal(paths)? {
        Some(journal) if journal.transaction_id == transaction_id => (journal, false),
        _ if Ulid::from_string(transaction_id).is_ok() => (
            load_journal_at(&parked)?.ok_or_else(|| {
                MdbaseWriteTransactionError::new(
                    "not_found",
                    "mdbase write journal is no longer pending",
                )
            })?,
            true,
        ),
        _ => {
            return Err(MdbaseWriteTransactionError::new(
                "not_found",
                "mdbase write journal is no longer pending",
            ))
        }
    };
    ensure_collection_identity(collection, &journal.preview.collection_root)?;
    let review = review_journal(collection, &journal)?;
    if review.transaction_id != transaction_id || review.review_token != review_token {
        return Err(MdbaseWriteTransactionError::new(
            "review_changed",
            "mdbase write journal or files changed since review; inspect them again",
        ));
    }
    if review.recoverable {
        return Err(MdbaseWriteTransactionError::new(
            "recoverable",
            "mdbase write can still be recovered; use normal recovery instead",
        ));
    }
    let changed_paths = journal
        .preview
        .changes
        .iter()
        .map(|change| change.path.clone())
        .collect();
    let mut retired_journal = None;
    if !dry_run {
        let retired = state_root(paths)
            .join("retired")
            .join(format!("{}.json", journal.transaction_id));
        fs::create_dir_all(retired.parent().expect("retired journal has a parent")).map_err(
            |error| {
                MdbaseWriteTransactionError::io("failed to create retired journal directory", error)
            },
        )?;
        durable_json_replace(&retired, &journal)?;
        if is_parked {
            durable_remove(&parked)?;
            clear_stage(paths, &journal.transaction_id)?;
        } else {
            clear_transaction(paths, &journal.transaction_id)?;
        }
        retired_journal = Some(retired.display().to_string());
    }
    Ok(MdbaseWriteAcceptCurrentOutcome {
        transaction_id: journal.transaction_id,
        changed_paths,
        retired_journal,
        dry_run,
    })
}

/// Hold the shared vault lock while a cooperating reader observes mdbase
/// state. An interrupted or blocked write is reported before any record bytes
/// are read; the caller can invoke recovery through its normal reconciliation
/// workflow and retry.
pub fn acquire_mdbase_consistent_read(
    paths: &VaultPaths,
) -> Result<Option<MdbaseConsistentReadGuard>, MdbaseWriteTransactionError> {
    match fs::symlink_metadata(paths.vulcan_dir()) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(MdbaseWriteTransactionError::io(
                "failed to inspect mdbase read lock state",
                error,
            ));
        }
        Ok(_) => {}
    }
    #[cfg(target_os = "android")]
    if !state_root(paths).exists() && paths.vulcan_dir().join(MDBASE_WRITE_STATE_DIR).exists() {
        let _migration_lock = acquire_write_lock(paths).map_err(|error| {
            MdbaseWriteTransactionError::io("failed to acquire mdbase migration lock", error)
        })?;
        ensure_state_layout(paths)?;
    }
    let lock = acquire_read_lock(paths).map_err(|error| {
        MdbaseWriteTransactionError::io("failed to acquire vault read lock", error)
    })?;
    let journal = journal_path(paths);
    match fs::symlink_metadata(&journal) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            Ok(Some(MdbaseConsistentReadGuard { _lock: lock }))
        }
        Err(error) => Err(MdbaseWriteTransactionError::io(
            "failed to inspect mdbase recovery journal",
            error,
        )),
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err(MdbaseWriteTransactionError::new(
                "journal_corrupt",
                "mdbase recovery journal is not a plain file",
            ))
        }
        Ok(_) => {
            let journal = load_journal(paths)?;
            let blocked = journal
                .as_ref()
                .is_some_and(|journal| journal.phase == JournalPhase::Blocked);
            // A blocked transaction leaves the collection readable: its own
            // files, records or controls, read as they are on disk until a
            // person resolves it, which is how every other tool sees them.
            if blocked {
                return Ok(Some(MdbaseConsistentReadGuard { _lock: lock }));
            }
            let code = if blocked {
                "recovery_blocked"
            } else {
                "recovery_required"
            };
            Err(MdbaseWriteTransactionError::new(
                code,
                recovery_required_message(journal.as_ref()),
            ))
        }
    }
}

/// Whether an interrupted write transaction is waiting that recovery can
/// finish on its own (not blocked by files edited outside it). Reads only the
/// journal; any error reads as `false` and is left to the caller's command.
#[must_use]
pub fn mdbase_write_recovery_pending(paths: &VaultPaths) -> bool {
    match fs::symlink_metadata(journal_path(paths)) {
        Ok(metadata) if metadata.is_file() => {}
        _ => return false,
    }
    matches!(
        load_journal(paths),
        Ok(Some(journal)) if journal.phase != JournalPhase::Blocked
    )
}

/// Ids of blocked transactions waiting for a person, in the active slot or
/// set aside. Reads only journals; errors read as none.
#[must_use]
pub fn mdbase_write_blocked_transactions(paths: &VaultPaths) -> Vec<String> {
    let mut ids = Vec::new();
    if let Ok(Some(journal)) = load_journal(paths) {
        if journal.phase == JournalPhase::Blocked {
            ids.push(journal.transaction_id);
        }
    }
    if let Ok(parked) = load_parked_journals(paths) {
        ids.extend(parked.into_iter().map(|journal| journal.transaction_id));
    }
    ids
}

/// Name the interrupted transaction and the commands that resolve it. The
/// affected paths are left to `repair mdbase-write status`, which shows them
/// only to a profile that may read and write every one of them.
fn recovery_required_message(journal: Option<&WriteJournal>) -> String {
    let Some(journal) = journal else {
        return "mdbase transaction recovery is required before records can be read; run `vulcan repair mdbase-write status`".to_string();
    };
    let id = &journal.transaction_id;
    format!(
        "mdbase records cannot be read until interrupted write transaction {id} is resolved. \
         Run `vulcan repair mdbase-write status` to see the files it touched, then \
         `vulcan repair mdbase-write recover` to finish or roll it back. If status reports it as \
         not recoverable (a touched file changed since), review those files and run \
         `vulcan repair mdbase-write accept-current {id} --review-token <token from status> \
         --confirm` to keep them as they are"
    )
}

/// Lock-free admission for readers that prove every result against the
/// record cache by stat fingerprint (retained query sessions). Such a reader
/// never observes a half-applied transaction: files and cache rows agree only
/// before the first replacement or after publication, and anything between
/// fails the proof and falls back to [`acquire_mdbase_consistent_read`]. It
/// must still not hide an interrupted write, so a journal with no active
/// writer reports the same recovery error. A journal under an active writer
/// is that writer's own transaction.
pub fn check_mdbase_lock_free_read(paths: &VaultPaths) -> Result<(), MdbaseWriteTransactionError> {
    match fs::symlink_metadata(journal_path(paths)) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        _ => {}
    }
    let active_writer = crate::write_lock::try_acquire_read_lock(paths)
        .map_err(|error| {
            MdbaseWriteTransactionError::io("failed to inspect vault write lock", error)
        })?
        .is_none();
    if active_writer {
        return Ok(());
    }
    acquire_mdbase_consistent_read(paths).map(drop)
}

/// The paths an active write is replacing and their pre-write revisions
/// (`None` for paths the write creates). Collection-relative.
#[derive(Debug, Clone, Default)]
pub struct MdbaseInFlightWrite {
    pub before: BTreeMap<String, Option<String>>,
}

/// Read the journal of the write that currently holds the vault lock, for
/// lock-free readers that serve the state from before it. Callers must have
/// observed an active writer; any read or integrity failure yields `None`.
#[must_use]
pub fn load_mdbase_in_flight_write(paths: &VaultPaths) -> Option<MdbaseInFlightWrite> {
    let journal = load_journal(paths).ok()??;
    Some(MdbaseInFlightWrite {
        before: journal
            .preview
            .changes
            .iter()
            .map(|change| (change.path.clone(), change.before_revision.clone()))
            .collect(),
    })
}

/// Load committed post-consistency events in stable transaction order.
pub fn list_mdbase_write_outbox(
    paths: &VaultPaths,
) -> Result<Vec<MdbaseWriteOutboxEvent>, MdbaseWriteTransactionError> {
    let _guard = acquire_mdbase_consistent_read(paths)?;
    let directory = state_root(paths).join("outbox");
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(MdbaseWriteTransactionError::io(
                "failed to list mdbase outbox",
                error,
            ));
        }
    };
    let mut paths = entries
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| MdbaseWriteTransactionError::io("failed to list mdbase outbox", error))?;
    paths.retain(|path| {
        path.extension()
            .is_some_and(|extension| extension == "json")
    });
    paths.sort();
    if paths.len() > 10_000 {
        return Err(MdbaseWriteTransactionError::new(
            "state_limit_exceeded",
            "mdbase outbox exceeds the 10,000-event inspection limit",
        ));
    }
    paths
        .into_iter()
        .map(|path| {
            let metadata = fs::symlink_metadata(&path).map_err(|error| {
                MdbaseWriteTransactionError::io("failed to inspect mdbase outbox event", error)
            })?;
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(MdbaseWriteTransactionError::new(
                    "outbox_corrupt",
                    "mdbase outbox contains a non-regular event",
                ));
            }
            let event: MdbaseWriteOutboxEvent = serde_json::from_slice(&read_bounded(
                &path,
                4 * 1024 * 1024,
            )?)
            .map_err(|error| {
                MdbaseWriteTransactionError::io("failed to parse mdbase outbox event", error)
            })?;
            if event.version != MDBASE_WRITE_JOURNAL_VERSION {
                return Err(MdbaseWriteTransactionError::new(
                    "outbox_corrupt",
                    "unsupported mdbase outbox event version",
                ));
            }
            Ok(event)
        })
        .collect()
}

/// Acknowledge a delivered outbox event without touching its durable
/// idempotency receipt.
pub fn acknowledge_mdbase_write_outbox(
    paths: &VaultPaths,
    transaction_id: &str,
) -> Result<bool, MdbaseWriteTransactionError> {
    if transaction_id.len() != 26
        || !transaction_id
            .chars()
            .all(|character| character.is_ascii_alphanumeric())
    {
        return Err(MdbaseWriteTransactionError::new(
            "invalid_request",
            "invalid mdbase outbox transaction identifier",
        ));
    }
    let _lock = acquire_write_lock(paths).map_err(|error| {
        MdbaseWriteTransactionError::io("failed to acquire vault write lock", error)
    })?;
    ensure_state_layout(paths)?;
    let path = state_root(paths)
        .join("outbox")
        .join(format!("{transaction_id}.json"));
    let existed = path.exists();
    durable_remove(&path)?;
    Ok(existed)
}

fn apply_with_boundary_hook<F, H>(
    paths: &VaultPaths,
    collection: &super::MdbaseCollection,
    request: &MdbaseWriteApplyRequest<'_>,
    reconcile: F,
    boundary: H,
) -> Result<MdbaseWriteOutcome, MdbaseWriteTransactionError>
where
    F: FnMut(&MdbaseWriteOutboxEvent) -> Result<(), String>,
    H: FnMut(&str) -> Result<(), MdbaseWriteTransactionError>,
{
    apply_with_preflight_boundary_hook(paths, collection, request, || Ok(()), reconcile, boundary)
}

fn apply_with_preflight_boundary_hook<P, F, H>(
    paths: &VaultPaths,
    collection: &super::MdbaseCollection,
    request: &MdbaseWriteApplyRequest<'_>,
    preflight: P,
    reconcile: F,
    boundary: H,
) -> Result<MdbaseWriteOutcome, MdbaseWriteTransactionError>
where
    P: FnOnce() -> Result<(), String>,
    F: FnMut(&MdbaseWriteOutboxEvent) -> Result<(), String>,
    H: FnMut(&str) -> Result<(), MdbaseWriteTransactionError>,
{
    apply_with_control_filter_boundary_hook(
        paths, collection, request, None, preflight, reconcile, boundary,
    )
}

fn apply_with_control_filter_boundary_hook<P, F, H>(
    paths: &VaultPaths,
    collection: &super::MdbaseCollection,
    request: &MdbaseWriteApplyRequest<'_>,
    control_filter: Option<&PermissionFilter>,
    preflight: P,
    mut reconcile: F,
    mut boundary: H,
) -> Result<MdbaseWriteOutcome, MdbaseWriteTransactionError>
where
    P: FnOnce() -> Result<(), String>,
    F: FnMut(&MdbaseWriteOutboxEvent) -> Result<(), String>,
    H: FnMut(&str) -> Result<(), MdbaseWriteTransactionError>,
{
    let _lock = acquire_write_lock(paths).map_err(|error| {
        MdbaseWriteTransactionError::io("failed to acquire vault write lock", error)
    })?;
    ensure_state_layout(paths)?;
    park_blocked_journal(paths, collection)?;
    recover_locked(paths, collection, &mut reconcile)?;
    ensure_no_parked_conflict(paths, request.preview)?;

    let identity = operation_identity(request)?;
    if let Some(mut receipt) = load_receipt(paths, &identity)? {
        receipt.outcome.replayed = true;
        return Ok(receipt.outcome);
    }
    validate_apply(paths, collection, request, control_filter)?;
    #[cfg(target_os = "android")]
    verify_android_directory_sync(&collection.root)?;
    preflight().map_err(|error| {
        MdbaseWriteTransactionError::new(
            "preflight_failed",
            format!("mdbase write preflight failed: {error}"),
        )
    })?;

    let mut journal = WriteJournal {
        version: MDBASE_WRITE_JOURNAL_VERSION,
        transaction_id: Ulid::new().to_string().to_lowercase(),
        identity,
        preview: request.preview.clone(),
        phase: JournalPhase::Preparing,
        planned_directories: planned_directories(collection, request.preview)?,
        created_directories: Vec::new(),
        case_only_renames: case_only_renames(collection, request.preview)?,
        applied_paths: Vec::new(),
        committed_at: None,
        follow_up_error: None,
        conflict: None,
        digest: String::new(),
    };
    save_journal(paths, &mut journal)?;
    boundary("journal_prepared")?;
    stage_replacements(paths, &journal)?;
    journal.phase = JournalPhase::Staged;
    save_journal(paths, &mut journal)?;
    boundary("replacements_staged")?;

    if let Err(error) = verify_mdbase_write_preview_with_control_filter(
        collection,
        request.preview,
        &request.verification,
        control_filter,
    ) {
        clear_transaction(paths, &journal.transaction_id)?;
        return Err(MdbaseWriteTransactionError::from_preview(error));
    }
    recheck_planned_directories(collection, &journal.planned_directories)?;
    create_planned_directories(paths, collection, &mut journal)?;
    journal.phase = JournalPhase::Applying;
    save_journal(paths, &mut journal)?;

    for index in ordered_change_indices(&journal)? {
        boundary("before_replace")?;
        let change = journal.preview.changes[index].clone();
        apply_change(
            paths,
            collection,
            &mut journal,
            &change,
            RecoveryDirection::RollForward,
        )?;
        journal.applied_paths.push(change.path);
        save_journal(paths, &mut journal)?;
        boundary("after_replace")?;
    }
    journal.phase = JournalPhase::CommitDecided;
    journal.committed_at = Some(timestamp_now());
    save_journal(paths, &mut journal)?;
    boundary("commit_decided")?;

    finish_committed(paths, collection, journal, &mut reconcile, &mut boundary)
}

#[cfg(any(test, target_os = "android"))]
fn verify_android_directory_sync(root: &Path) -> Result<(), MdbaseWriteTransactionError> {
    File::open(root)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| {
            MdbaseWriteTransactionError::new(
                "unsupported_storage",
                format!(
                    "mdbase writes require directory sync for crash recovery; {} does not support it: {error}",
                    root.display()
                ),
            )
        })
}

/// Blocked transactions waiting for a person, oldest first. Each keeps the
/// journal and staged bytes it had when recovery stopped.
fn load_parked_journals(
    paths: &VaultPaths,
) -> Result<Vec<WriteJournal>, MdbaseWriteTransactionError> {
    let entries = match fs::read_dir(parked_dir(paths)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(MdbaseWriteTransactionError::io(
                "failed to list blocked mdbase transactions",
                error,
            ))
        }
    };
    let mut files = entries
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            MdbaseWriteTransactionError::io("failed to list blocked mdbase transactions", error)
        })?;
    files.retain(|path| {
        path.extension()
            .is_some_and(|extension| extension == "json")
    });
    files.sort();
    let mut journals = Vec::with_capacity(files.len());
    for file in files {
        if let Some(journal) = load_journal_at(&file)? {
            journals.push(journal);
        }
    }
    Ok(journals)
}

/// Move a blocked transaction out of the active journal slot, so writes to
/// other files can proceed. Writes to its paths stay refused until a person
/// resolves it with accept-current. One that touched controls is set aside
/// too: the controls on disk are whole files, and later writes validate
/// against them as every other reader does.
fn park_blocked_journal(
    paths: &VaultPaths,
    collection: &super::MdbaseCollection,
) -> Result<(), MdbaseWriteTransactionError> {
    let Some(journal) = load_journal(paths)? else {
        return Ok(());
    };
    if journal.phase != JournalPhase::Blocked {
        return Ok(());
    }
    ensure_collection_identity(collection, &journal.preview.collection_root)?;
    ensure_plain_directory(&parked_dir(paths))?;
    durable_json_replace(
        &parked_journal_path(paths, &journal.transaction_id),
        &journal,
    )?;
    durable_remove(&journal_path(paths))
}

/// Refuse a write that touches a path a blocked transaction still holds.
fn ensure_no_parked_conflict(
    paths: &VaultPaths,
    preview: &MdbaseWritePreview,
) -> Result<(), MdbaseWriteTransactionError> {
    let requested = preview
        .changes
        .iter()
        .map(|change| change.path.as_str())
        .collect::<BTreeSet<_>>();
    for journal in load_parked_journals(paths)? {
        if let Some(change) = journal
            .preview
            .changes
            .iter()
            .find(|change| requested.contains(change.path.as_str()))
        {
            let mut error =
                MdbaseWriteTransactionError::blocked(&journal.transaction_id, &change.path);
            error.message = format!(
                "`{}` belongs to blocked mdbase write transaction {}, which needs review; run \
                 `vulcan repair mdbase-write status`",
                change.path, journal.transaction_id
            );
            return Err(error);
        }
    }
    Ok(())
}

fn recover_locked<F>(
    paths: &VaultPaths,
    collection: &super::MdbaseCollection,
    reconcile: F,
) -> Result<Option<MdbaseWriteOutcome>, MdbaseWriteTransactionError>
where
    F: FnMut(&MdbaseWriteOutboxEvent) -> Result<(), String>,
{
    ensure_state_layout(paths)?;
    let Some(mut journal) = load_journal(paths)? else {
        return Ok(None);
    };
    ensure_collection_identity(collection, &journal.preview.collection_root)?;
    #[cfg(target_os = "android")]
    verify_android_directory_sync(&collection.root)?;
    if journal.phase == JournalPhase::Blocked {
        let path = journal
            .conflict
            .as_ref()
            .map_or("unknown", |conflict| conflict.path.as_str());
        return Err(MdbaseWriteTransactionError::blocked(
            &journal.transaction_id,
            path,
        ));
    }

    match journal.phase {
        JournalPhase::Preparing | JournalPhase::Staged | JournalPhase::Applying => {
            for index in ordered_change_indices(&journal)?.into_iter().rev() {
                let change = journal.preview.changes[index].clone();
                apply_change(
                    paths,
                    collection,
                    &mut journal,
                    &change,
                    RecoveryDirection::RollBack,
                )?;
            }
            remove_planned_directories(collection, &journal.created_directories)?;
            clear_transaction(paths, &journal.transaction_id)?;
            Ok(None)
        }
        JournalPhase::CommitDecided => {
            for index in ordered_change_indices(&journal)? {
                let change = journal.preview.changes[index].clone();
                apply_change(
                    paths,
                    collection,
                    &mut journal,
                    &change,
                    RecoveryDirection::RollForward,
                )?;
            }
            finish_committed(paths, collection, journal, reconcile, |_| Ok(())).map(Some)
        }
        JournalPhase::Consistent => {
            let event = outbox_event(&journal)?;
            persist_outbox(paths, &event)?;
            let outcome = journal_outcome(&journal, MdbaseWriteOutcomeStatus::Committed);
            save_receipt(paths, &journal.identity, &outcome)?;
            clear_transaction(paths, &journal.transaction_id)?;
            prune_operational_state(paths, &journal.transaction_id, SystemTime::now());
            Ok(Some(outcome))
        }
        JournalPhase::Blocked => unreachable!("blocked journals return above"),
    }
}

fn finish_committed<F, H>(
    paths: &VaultPaths,
    _collection: &super::MdbaseCollection,
    mut journal: WriteJournal,
    mut reconcile: F,
    mut boundary: H,
) -> Result<MdbaseWriteOutcome, MdbaseWriteTransactionError>
where
    F: FnMut(&MdbaseWriteOutboxEvent) -> Result<(), String>,
    H: FnMut(&str) -> Result<(), MdbaseWriteTransactionError>,
{
    let event = outbox_event(&journal)?;
    if let Err(error) = reconcile(&event) {
        journal.follow_up_error = Some(bounded_message(&error));
        save_journal(paths, &mut journal)?;
        let outcome = journal_outcome(
            &journal,
            MdbaseWriteOutcomeStatus::CommittedWithFollowUpFailure,
        );
        save_receipt(paths, &journal.identity, &outcome)?;
        return Ok(outcome);
    }
    journal.phase = JournalPhase::Consistent;
    journal.follow_up_error = None;
    save_journal(paths, &mut journal)?;
    boundary("reconciled")?;
    persist_outbox(paths, &event)?;
    boundary("outbox_written")?;
    let outcome = journal_outcome(&journal, MdbaseWriteOutcomeStatus::Committed);
    save_receipt(paths, &journal.identity, &outcome)?;
    clear_transaction(paths, &journal.transaction_id)?;
    prune_operational_state(paths, &journal.transaction_id, SystemTime::now());
    Ok(outcome)
}

/// Committed outbox events are kept for this long (and at most
/// [`OUTBOX_MAX_EVENTS`]) for a future delivery consumer; no production
/// consumer reads them yet, so the directory must not grow with history.
const OUTBOX_RETENTION: Duration = Duration::from_hours(168);
const OUTBOX_MAX_EVENTS: usize = 1_000;
/// Idempotent replay window. Replaying a committed apply after its receipt
/// expires cannot write twice: its accepted revisions no longer match and
/// planning reports `stale_state`.
const RECEIPT_RETENTION: Duration = Duration::from_hours(720);
const RECEIPT_MAX: usize = 10_000;
/// Receipt pruning stats every receipt, so it runs at most this often.
const RECEIPT_PRUNE_INTERVAL: Duration = Duration::from_hours(1);

/// Bound post-commit operational state. Runs under the write lock after a
/// transaction is fully committed. Housekeeping failures never fail a
/// committed write; the next commit retries.
fn prune_operational_state(paths: &VaultPaths, keep_transaction: &str, now: SystemTime) {
    let root = state_root(paths);
    let _ = prune_outbox(&root.join("outbox"), keep_transaction, now);
    let stamp = root.join("receipts.pruned");
    let due = fs::metadata(&stamp)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| now.duration_since(modified).ok())
        .is_none_or(|elapsed| elapsed >= RECEIPT_PRUNE_INTERVAL);
    if due && prune_receipts(&root.join("receipts"), now).is_ok() {
        let _ = File::create(&stamp).and_then(|file| file.set_modified(now));
    }
}

fn prune_outbox(directory: &Path, keep_transaction: &str, now: SystemTime) -> std::io::Result<()> {
    let cutoff_ms = now
        .checked_sub(OUTBOX_RETENTION)
        .and_then(|cutoff| cutoff.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |cutoff| {
            u64::try_from(cutoff.as_millis()).unwrap_or(u64::MAX)
        });
    let mut events = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
            continue;
        };
        // Only Vulcan-written ULID events are eligible; anything else is left
        // for listing to report.
        // The just-committed event is always kept and counts toward the cap.
        if let Some(ulid) = Ulid::from_string(id)
            .ok()
            .filter(|_| id != keep_transaction)
        {
            events.push((ulid, entry.path()));
        }
    }
    events.sort_by_key(|event| std::cmp::Reverse(event.0));
    let mut removed = false;
    for (index, (ulid, path)) in events.iter().enumerate() {
        if index + 1 >= OUTBOX_MAX_EVENTS || ulid.timestamp_ms() < cutoff_ms {
            fs::remove_file(path)?;
            removed = true;
        }
    }
    if removed {
        sync_directory(directory).map_err(|error| std::io::Error::other(error.to_string()))?;
    }
    Ok(())
}

fn prune_receipts(directory: &Path, now: SystemTime) -> std::io::Result<()> {
    let cutoff = now.checked_sub(RECEIPT_RETENTION);
    let mut receipts = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        // Receipts are always written with a lowercase `.json` suffix.
        if entry
            .path()
            .extension()
            .is_none_or(|extension| extension != "json")
        {
            continue;
        }
        let metadata = entry.metadata()?;
        if metadata.is_file() {
            receipts.push((metadata.modified()?, entry.path()));
        }
    }
    receipts.sort_by_key(|receipt| std::cmp::Reverse(receipt.0));
    let mut removed = false;
    for (index, (modified, path)) in receipts.iter().enumerate() {
        if index >= RECEIPT_MAX || cutoff.is_some_and(|cutoff| *modified < cutoff) {
            fs::remove_file(path)?;
            removed = true;
        }
    }
    if removed {
        sync_directory(directory).map_err(|error| std::io::Error::other(error.to_string()))?;
    }
    Ok(())
}

fn validate_apply(
    paths: &VaultPaths,
    collection: &super::MdbaseCollection,
    request: &MdbaseWriteApplyRequest<'_>,
    control_filter: Option<&PermissionFilter>,
) -> Result<(), MdbaseWriteTransactionError> {
    if request.idempotency_key.is_empty()
        || request.idempotency_key.len() > 256
        || request.idempotency_key.chars().any(char::is_control)
    {
        return Err(MdbaseWriteTransactionError::new(
            "invalid_request",
            "mdbase idempotency key must be a bounded non-empty value",
        ));
    }
    if request.preview.changes.len() > MDBASE_WRITE_MAX_CHANGED_FILES {
        return Err(MdbaseWriteTransactionError::new(
            "limit_exceeded",
            "mdbase write exceeds the 1,000 changed-file limit",
        ));
    }
    let bytes = request
        .preview
        .changes
        .iter()
        .try_fold(0_u64, |total, change| {
            let before = change.before.as_ref().map_or(0, String::len);
            let after = change.after.as_ref().map_or(0, String::len);
            total.checked_add(u64::try_from(before + after).unwrap_or(u64::MAX))
        });
    if bytes.is_none_or(|bytes| bytes > MDBASE_WRITE_MAX_ARTIFACT_BYTES) {
        return Err(MdbaseWriteTransactionError::new(
            "limit_exceeded",
            "mdbase write exceeds the 64 MiB artifact limit",
        ));
    }
    ensure_collection_belongs_to_vault(paths, collection)?;
    verify_mdbase_write_preview_with_control_filter(
        collection,
        request.preview,
        &request.verification,
        control_filter,
    )
    .map_err(MdbaseWriteTransactionError::from_preview)
}

fn operation_identity(
    request: &MdbaseWriteApplyRequest<'_>,
) -> Result<OperationIdentity, MdbaseWriteTransactionError> {
    let exact_input = serde_json::to_vec(&serde_json::json!({
        "plan_id": request.preview.plan_id,
        "plan_digest": request.preview.digest,
        "accepted_revisions": request.preview.accepted_revisions,
        "caller_id": request.verification.caller_id,
        "instance_id": request.verification.instance_id,
        "operation": request.verification.operation,
    }))
    .map_err(|error| MdbaseWriteTransactionError::io("failed to bind apply input", error))?;
    Ok(OperationIdentity {
        caller_id: request.verification.caller_id.to_string(),
        instance_id: request.verification.instance_id.to_string(),
        idempotency_key: request.idempotency_key.to_string(),
        plan_digest: request.preview.digest.clone(),
        input_digest: sha256(&exact_input),
    })
}

fn apply_change(
    paths: &VaultPaths,
    collection: &super::MdbaseCollection,
    journal: &mut WriteJournal,
    change: &MdbaseWritePreviewChange,
    direction: RecoveryDirection,
) -> Result<(), MdbaseWriteTransactionError> {
    // A case-insensitive filesystem exposes the source bytes when the
    // destination spelling is read during preview. Transactionally the
    // destination is still absent: the source must be removed first, and a
    // rollback must remove the destination before restoring the source name.
    let logical_before = if journal
        .case_only_renames
        .iter()
        .any(|rename| rename.to == change.path)
    {
        None
    } else {
        change.before.as_deref()
    };
    let (expected, desired) = match direction {
        RecoveryDirection::RollForward => (logical_before, change.after.as_deref()),
        RecoveryDirection::RollBack => (change.after.as_deref(), logical_before),
    };
    let observed = read_optional(collection, &change.path).map_err(|error| {
        MdbaseWriteTransactionError::io("failed to inspect a transaction path", error)
    })?;
    let revision_conflict = direction == RecoveryDirection::RollForward
        && change.if_revision.is_some()
        && observed.as_deref() != expected;
    if revision_conflict && journal.applied_paths.is_empty() {
        clear_transaction(paths, &journal.transaction_id)?;
        return Err(MdbaseWriteTransactionError::from_preview(
            super::MdbaseWritePreviewError::concurrent(&change.path),
        ));
    }
    if observed.as_deref() == desired && !revision_conflict {
        return Ok(());
    }
    if observed.as_deref() != expected {
        block_journal(paths, journal, &change.path, observed)?;
        return Err(MdbaseWriteTransactionError::blocked(
            &journal.transaction_id,
            &change.path,
        ));
    }
    let written_at = write_desired(
        paths,
        collection,
        journal,
        change,
        desired,
        expected.is_none(),
    )?;
    #[cfg(test)]
    AFTER_WRITE.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook(&collection.root.join(&change.path));
        }
    });
    let observed = read_optional(collection, &change.path).map_err(|error| {
        MdbaseWriteTransactionError::io("failed to verify a transaction path", error)
    })?;
    if observed.as_deref() != desired
        && !(observed.is_some() && edited_after(collection, &change.path, written_at))
    {
        block_journal(paths, journal, &change.path, observed)?;
        return Err(MdbaseWriteTransactionError::blocked(
            &journal.transaction_id,
            &change.path,
        ));
    }
    Ok(())
}

#[cfg(test)]
type AfterWriteHook = Option<Box<dyn FnMut(&Path)>>;

#[cfg(test)]
thread_local! {
    /// Runs between writing a replacement and reading it back.
    static AFTER_WRITE: std::cell::RefCell<AfterWriteHook> =
        const { std::cell::RefCell::new(None) };
}

/// Whether the file at `path` was modified after the replacement written at
/// `written_at` landed: another program (an editor reformatting the note on
/// change, say) saved over it. The write is then applied and the newer edit
/// wins, as with any edit made after the transaction. Equal or unknown times
/// stay ambiguous, so the read-back still blocks on them.
fn edited_after(
    collection: &super::MdbaseCollection,
    path: &str,
    written_at: Option<SystemTime>,
) -> bool {
    let Some(written_at) = written_at else {
        return false;
    };
    fs::metadata(collection.root.join(path))
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|modified| modified > written_at)
}

/// Writes `desired` (or removes the file) and returns the modification time
/// of the written replacement.
fn write_desired(
    paths: &VaultPaths,
    collection: &super::MdbaseCollection,
    journal: &WriteJournal,
    change: &MdbaseWritePreviewChange,
    desired: Option<&str>,
    create_without_clobber: bool,
) -> Result<Option<SystemTime>, MdbaseWriteTransactionError> {
    let target = collection.root.join(&change.path);
    let parent = target.parent().ok_or_else(|| {
        MdbaseWriteTransactionError::new("invalid_request", "changed path has no parent")
    })?;
    if let Some(contents) = desired {
        let replacement = if change.after.as_deref() == Some(contents) {
            let staged = staged_path(paths, &journal.transaction_id, change);
            let staged_contents = read_bounded(&staged, MDBASE_WRITE_MAX_ARTIFACT_BYTES)?;
            if staged_contents != contents.as_bytes() {
                return Err(MdbaseWriteTransactionError::new(
                    "journal_corrupt",
                    "staged mdbase replacement does not match its journal",
                ));
            }
            staged_contents
        } else {
            contents.as_bytes().to_vec()
        };
        let mut temporary = NamedTempFile::new_in(parent).map_err(|error| {
            MdbaseWriteTransactionError::io("failed to create replacement file", error)
        })?;
        temporary.write_all(&replacement).map_err(|error| {
            MdbaseWriteTransactionError::io("failed to write replacement file", error)
        })?;
        temporary.as_file().sync_all().map_err(|error| {
            MdbaseWriteTransactionError::io("failed to sync replacement file", error)
        })?;
        let written_at = temporary
            .as_file()
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok();
        if create_without_clobber {
            temporary.persist_noclobber(&target).map_err(|error| {
                MdbaseWriteTransactionError::io(
                    "refused to overwrite a newly appeared file",
                    error.error,
                )
            })?;
        } else {
            temporary.persist(&target).map_err(|error| {
                MdbaseWriteTransactionError::io("failed to replace transaction file", error.error)
            })?;
        }
        sync_directory(parent)?;
        Ok(written_at)
    } else {
        fs::remove_file(&target).map_err(|error| {
            MdbaseWriteTransactionError::io("failed to remove transaction file", error)
        })?;
        sync_directory(parent)?;
        Ok(None)
    }
}

fn stage_replacements(
    paths: &VaultPaths,
    journal: &WriteJournal,
) -> Result<(), MdbaseWriteTransactionError> {
    let directory = transaction_stage_dir(paths, &journal.transaction_id);
    ensure_plain_directory(&directory)?;
    for change in &journal.preview.changes {
        if let Some(after) = &change.after {
            let path = staged_path(paths, &journal.transaction_id, change);
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map_err(|error| {
                    MdbaseWriteTransactionError::io("failed to stage replacement", error)
                })?;
            file.write_all(after.as_bytes())
                .and_then(|()| file.sync_all())
                .map_err(|error| {
                    MdbaseWriteTransactionError::io("failed to sync staged replacement", error)
                })?;
        }
    }
    sync_directory(&directory)
}

fn planned_directories(
    collection: &super::MdbaseCollection,
    preview: &MdbaseWritePreview,
) -> Result<Vec<String>, MdbaseWriteTransactionError> {
    let mut directories = BTreeSet::new();
    for change in preview
        .changes
        .iter()
        .filter(|change| change.after.is_some())
    {
        let path = Path::new(&change.path);
        let mut ancestors = path
            .ancestors()
            .skip(1)
            .filter(|path| !path.as_os_str().is_empty())
            .collect::<Vec<_>>();
        ancestors.reverse();
        for relative in ancestors {
            let absolute = collection.root.join(relative);
            match fs::symlink_metadata(&absolute) {
                Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                    return Err(MdbaseWriteTransactionError::new(
                        "stale_state",
                        "mdbase write parent is not a plain directory",
                    ));
                }
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    directories.insert(relative.to_string_lossy().replace('\\', "/"));
                }
                Err(error) => {
                    return Err(MdbaseWriteTransactionError::io(
                        "failed to inspect planned directory",
                        error,
                    ));
                }
            }
        }
    }
    Ok(directories.into_iter().collect())
}

fn case_only_renames(
    collection: &super::MdbaseCollection,
    preview: &MdbaseWritePreview,
) -> Result<Vec<CaseOnlyRename>, MdbaseWriteTransactionError> {
    let deletions = preview
        .changes
        .iter()
        .filter(|change| change.before.is_some() && change.after.is_none());
    let destination_changes = preview
        .changes
        .iter()
        .filter(|change| change.after.is_some())
        .collect::<Vec<_>>();
    let mut renames = Vec::new();
    let mut matched_destinations = BTreeSet::new();
    for deletion in deletions {
        let mut matches = Vec::new();
        for destination in &destination_changes {
            if deletion.path == destination.path
                || !deletion.path.eq_ignore_ascii_case(&destination.path)
            {
                continue;
            }
            let is_logically_absent = destination.before.is_none()
                || (destination.before == deletion.before
                    && paths_alias_existing_file(collection, &deletion.path, &destination.path)?);
            if is_logically_absent {
                matches.push(*destination);
            }
        }
        if matches.len() > 1 {
            return Err(MdbaseWriteTransactionError::new(
                "invalid_request",
                "case-only mdbase rename has ambiguous destinations",
            ));
        }
        if let Some(creation) = matches.first() {
            if !matched_destinations.insert(creation.path.clone()) {
                return Err(MdbaseWriteTransactionError::new(
                    "invalid_request",
                    "case-only mdbase rename destination is duplicated",
                ));
            }
            renames.push(CaseOnlyRename {
                from: deletion.path.clone(),
                to: creation.path.clone(),
            });
        }
    }
    renames.sort_by(|left, right| left.from.cmp(&right.from));
    Ok(renames)
}

fn paths_alias_existing_file(
    collection: &super::MdbaseCollection,
    left: &str,
    right: &str,
) -> Result<bool, MdbaseWriteTransactionError> {
    let canonicalize = |path: &str| match fs::canonicalize(collection.root.join(path)) {
        Ok(path) => Ok(Some(path)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(MdbaseWriteTransactionError::io(
            "failed to resolve a possible case-only rename path",
            error,
        )),
    };
    Ok(canonicalize(left)?
        .zip(canonicalize(right)?)
        .is_some_and(|(left, right)| left == right))
}

fn ordered_change_indices(
    journal: &WriteJournal,
) -> Result<Vec<usize>, MdbaseWriteTransactionError> {
    let by_path = journal
        .preview
        .changes
        .iter()
        .enumerate()
        .map(|(index, change)| (change.path.as_str(), index))
        .collect::<BTreeMap<_, _>>();
    let mut ordered = Vec::with_capacity(journal.preview.changes.len());
    let mut included = BTreeSet::new();
    for rename in &journal.case_only_renames {
        for path in [&rename.from, &rename.to] {
            let index = *by_path.get(path.as_str()).ok_or_else(|| {
                MdbaseWriteTransactionError::new(
                    "journal_corrupt",
                    "case-only rename references an absent journal change",
                )
            })?;
            if included.insert(index) {
                ordered.push(index);
            }
        }
    }
    for index in 0..journal.preview.changes.len() {
        if included.insert(index) {
            ordered.push(index);
        }
    }
    Ok(ordered)
}

fn recheck_planned_directories(
    collection: &super::MdbaseCollection,
    directories: &[String],
) -> Result<(), MdbaseWriteTransactionError> {
    for directory in directories {
        match fs::symlink_metadata(collection.root.join(directory)) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Ok(_) => {
                return Err(MdbaseWriteTransactionError::new(
                    "stale_state",
                    "a planned mdbase parent directory appeared after preview",
                ));
            }
            Err(error) => {
                return Err(MdbaseWriteTransactionError::io(
                    "failed to recheck planned directory",
                    error,
                ));
            }
        }
    }
    Ok(())
}

fn create_planned_directories(
    paths: &VaultPaths,
    collection: &super::MdbaseCollection,
    journal: &mut WriteJournal,
) -> Result<(), MdbaseWriteTransactionError> {
    for directory in journal.planned_directories.clone() {
        let path = collection.root.join(&directory);
        fs::create_dir(&path).map_err(|error| {
            MdbaseWriteTransactionError::io("failed to create planned directory", error)
        })?;
        sync_directory(
            path.parent()
                .expect("planned directory has collection parent"),
        )?;
        journal.created_directories.push(directory);
        save_journal(paths, journal)?;
    }
    Ok(())
}

fn remove_planned_directories(
    collection: &super::MdbaseCollection,
    directories: &[String],
) -> Result<(), MdbaseWriteTransactionError> {
    for directory in directories.iter().rev() {
        let path = collection.root.join(directory);
        match fs::remove_dir(&path) {
            Ok(()) => sync_directory(path.parent().expect("planned directory has a parent"))?,
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty
                ) => {}
            Err(error) => {
                return Err(MdbaseWriteTransactionError::io(
                    "failed to remove planned directory during rollback",
                    error,
                ));
            }
        }
    }
    Ok(())
}

fn block_journal(
    paths: &VaultPaths,
    journal: &mut WriteJournal,
    path: &str,
    observed: Option<String>,
) -> Result<(), MdbaseWriteTransactionError> {
    journal.phase = JournalPhase::Blocked;
    journal.conflict = Some(RecoveryConflict {
        path: path.to_string(),
        observed,
    });
    save_journal(paths, journal)
}

fn outbox_event(
    journal: &WriteJournal,
) -> Result<MdbaseWriteOutboxEvent, MdbaseWriteTransactionError> {
    let committed_at = journal.committed_at.clone().ok_or_else(|| {
        MdbaseWriteTransactionError::new(
            "journal_corrupt",
            "committed journal has no decision timestamp",
        )
    })?;
    Ok(MdbaseWriteOutboxEvent {
        version: MDBASE_WRITE_JOURNAL_VERSION,
        transaction_id: journal.transaction_id.clone(),
        plan_id: journal.preview.plan_id.clone(),
        operation: journal.preview.operation.clone(),
        committed_at,
        paths: journal
            .preview
            .changes
            .iter()
            .map(|change| MdbaseWritePathEvent {
                path: change.path.clone(),
                before_revision: change.before_revision.clone(),
                after_revision: change.after.as_deref().map(mdbase_content_revision),
            })
            .collect(),
    })
}

fn journal_outcome(journal: &WriteJournal, status: MdbaseWriteOutcomeStatus) -> MdbaseWriteOutcome {
    MdbaseWriteOutcome {
        transaction_id: journal.transaction_id.clone(),
        plan_id: journal.preview.plan_id.clone(),
        status,
        changed_paths: journal
            .preview
            .changes
            .iter()
            .map(|change| change.path.clone())
            .collect(),
        follow_up_error: journal.follow_up_error.clone(),
        replayed: false,
    }
}

fn ensure_state_layout(paths: &VaultPaths) -> Result<(), MdbaseWriteTransactionError> {
    ensure_vulcan_dir(paths)
        .map_err(|error| MdbaseWriteTransactionError::io("failed to validate .vulcan", error))?;
    #[cfg(target_os = "android")]
    {
        paths.operational_state_dir().map_err(|error| {
            MdbaseWriteTransactionError::io("failed to locate private mdbase state", error)
        })?;
        fs::create_dir_all(
            state_root(paths)
                .parent()
                .expect("mdbase state has a private parent"),
        )
        .map_err(|error| {
            MdbaseWriteTransactionError::io("failed to create private mdbase state parent", error)
        })?;
        migrate_legacy_state_directory(
            &paths.vulcan_dir().join(MDBASE_WRITE_STATE_DIR),
            &state_root(paths),
        )?;
    }
    let root = state_root(paths);
    ensure_plain_directory(&root)?;
    ensure_plain_directory(&root.join("receipts"))?;
    ensure_plain_directory(&root.join("outbox"))?;
    ensure_plain_directory(&root.join("staging"))?;
    Ok(())
}

#[cfg(any(test, target_os = "android"))]
fn migrate_legacy_state_directory(
    legacy: &Path,
    private: &Path,
) -> Result<(), MdbaseWriteTransactionError> {
    if legacy == private || private.exists() || !legacy.exists() {
        return Ok(());
    }
    let metadata = fs::symlink_metadata(legacy).map_err(|error| {
        MdbaseWriteTransactionError::io("failed to inspect legacy mdbase state", error)
    })?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(MdbaseWriteTransactionError::new(
            "state_unsafe",
            "legacy mdbase state is not a plain directory",
        ));
    }
    let parent = private.parent().expect("private mdbase state has a parent");
    fs::create_dir_all(parent).map_err(|error| {
        MdbaseWriteTransactionError::io("failed to create private mdbase state parent", error)
    })?;
    let staging = tempfile::Builder::new()
        .prefix("mdbase-migration-")
        .tempdir_in(parent)
        .map_err(|error| MdbaseWriteTransactionError::io("failed to stage mdbase state", error))?;
    copy_legacy_state_tree(legacy, staging.path(), 0)?;
    fs::rename(staging.path(), private).map_err(|error| {
        MdbaseWriteTransactionError::io("failed to publish private mdbase state", error)
    })?;
    sync_directory(parent)
}

#[cfg(any(test, target_os = "android"))]
fn copy_legacy_state_tree(
    source: &Path,
    destination: &Path,
    depth: usize,
) -> Result<(), MdbaseWriteTransactionError> {
    if depth > 8 {
        return Err(MdbaseWriteTransactionError::new(
            "state_unsafe",
            "legacy mdbase state nesting exceeds the migration limit",
        ));
    }
    for entry in fs::read_dir(source).map_err(|error| {
        MdbaseWriteTransactionError::io("failed to enumerate legacy mdbase state", error)
    })? {
        let entry = entry.map_err(|error| {
            MdbaseWriteTransactionError::io("failed to read legacy mdbase state", error)
        })?;
        let metadata = fs::symlink_metadata(entry.path()).map_err(|error| {
            MdbaseWriteTransactionError::io("failed to inspect legacy mdbase entry", error)
        })?;
        if metadata.file_type().is_symlink() {
            return Err(MdbaseWriteTransactionError::new(
                "state_unsafe",
                "legacy mdbase state contains a symlink",
            ));
        }
        let target = destination.join(entry.file_name());
        if metadata.is_dir() {
            fs::create_dir(&target).map_err(|error| {
                MdbaseWriteTransactionError::io("failed to create private mdbase directory", error)
            })?;
            copy_legacy_state_tree(&entry.path(), &target, depth + 1)?;
        } else if metadata.is_file() {
            fs::copy(entry.path(), &target).map_err(|error| {
                MdbaseWriteTransactionError::io("failed to copy legacy mdbase state", error)
            })?;
            // FlushFileBuffers on Windows needs a handle opened for writing.
            fs::OpenOptions::new()
                .write(true)
                .open(&target)
                .and_then(|file| file.sync_all())
                .map_err(|error| {
                    MdbaseWriteTransactionError::io("failed to sync private mdbase state", error)
                })?;
        } else {
            return Err(MdbaseWriteTransactionError::new(
                "state_unsafe",
                "legacy mdbase state contains a non-regular entry",
            ));
        }
    }
    sync_directory(destination)
}

fn ensure_plain_directory(path: &Path) -> Result<(), MdbaseWriteTransactionError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => Ok(()),
        Ok(_) => Err(MdbaseWriteTransactionError::new(
            "state_unsafe",
            "mdbase transaction state path is not a plain directory",
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            fs::create_dir(path).map_err(|error| {
                MdbaseWriteTransactionError::io(
                    "failed to create transaction state directory",
                    error,
                )
            })?;
            sync_directory(path.parent().expect("state directory has a parent"))
        }
        Err(error) => Err(MdbaseWriteTransactionError::io(
            "failed to inspect transaction state directory",
            error,
        )),
    }
}

fn save_journal(
    paths: &VaultPaths,
    journal: &mut WriteJournal,
) -> Result<(), MdbaseWriteTransactionError> {
    journal.digest.clear();
    journal.digest = journal_digest(journal)?;
    durable_json_replace(&journal_path(paths), journal)
}

fn load_journal(paths: &VaultPaths) -> Result<Option<WriteJournal>, MdbaseWriteTransactionError> {
    load_journal_at(&journal_path(paths))
}

fn load_journal_at(path: &Path) -> Result<Option<WriteJournal>, MdbaseWriteTransactionError> {
    let bytes = match read_bounded(path, MDBASE_WRITE_MAX_JOURNAL_BYTES) {
        Ok(bytes) => bytes,
        Err(error) if error.code == "not_found" => return Ok(None),
        Err(error) => return Err(error),
    };
    let journal: WriteJournal = serde_json::from_slice(&bytes).map_err(|error| {
        MdbaseWriteTransactionError::io("failed to parse mdbase journal", error)
    })?;
    if journal.version != MDBASE_WRITE_JOURNAL_VERSION
        || journal.digest != journal_digest(&journal)?
    {
        return Err(MdbaseWriteTransactionError::new(
            "journal_corrupt",
            "mdbase write journal failed its version or integrity check",
        ));
    }
    Ok(Some(journal))
}

fn journal_digest(journal: &WriteJournal) -> Result<String, MdbaseWriteTransactionError> {
    let mut payload = journal.clone();
    payload.digest.clear();
    serde_json::to_vec(&payload)
        .map(|bytes| sha256(&bytes))
        .map_err(|error| MdbaseWriteTransactionError::io("failed to digest mdbase journal", error))
}

fn save_receipt(
    paths: &VaultPaths,
    identity: &OperationIdentity,
    outcome: &MdbaseWriteOutcome,
) -> Result<(), MdbaseWriteTransactionError> {
    if let Some(existing) = load_receipt(paths, identity)? {
        if existing.outcome.transaction_id != outcome.transaction_id {
            return Err(MdbaseWriteTransactionError::new(
                "idempotency_conflict",
                "mdbase idempotency receipt belongs to another transaction",
            ));
        }
        return Ok(());
    }
    let receipt = IdempotencyReceipt {
        version: MDBASE_WRITE_JOURNAL_VERSION,
        identity: identity.clone(),
        outcome: outcome.clone(),
    };
    durable_json_replace(&receipt_path(paths, identity), &receipt)
}

fn load_receipt(
    paths: &VaultPaths,
    identity: &OperationIdentity,
) -> Result<Option<IdempotencyReceipt>, MdbaseWriteTransactionError> {
    let path = receipt_path(paths, identity);
    let bytes = match read_bounded(&path, 1024 * 1024) {
        Ok(bytes) => bytes,
        Err(error) if error.code == "not_found" => return Ok(None),
        Err(error) => return Err(error),
    };
    let receipt: IdempotencyReceipt = serde_json::from_slice(&bytes).map_err(|error| {
        MdbaseWriteTransactionError::io("failed to parse idempotency receipt", error)
    })?;
    if receipt.version != MDBASE_WRITE_JOURNAL_VERSION {
        return Err(MdbaseWriteTransactionError::new(
            "receipt_corrupt",
            "unsupported mdbase idempotency receipt version",
        ));
    }
    if receipt.identity != *identity {
        return Err(MdbaseWriteTransactionError::new(
            "idempotency_conflict",
            "mdbase idempotency key was already used with different exact input",
        ));
    }
    Ok(Some(receipt))
}

fn persist_outbox(
    paths: &VaultPaths,
    event: &MdbaseWriteOutboxEvent,
) -> Result<(), MdbaseWriteTransactionError> {
    let path = state_root(paths)
        .join("outbox")
        .join(format!("{}.json", event.transaction_id));
    if path.exists() {
        let current = read_bounded(&path, 4 * 1024 * 1024)?;
        let expected = serde_json::to_vec_pretty(event).map_err(|error| {
            MdbaseWriteTransactionError::io("failed to encode outbox event", error)
        })?;
        if current == expected {
            return Ok(());
        }
        return Err(MdbaseWriteTransactionError::new(
            "outbox_conflict",
            "existing mdbase outbox event does not match the committed transaction",
        ));
    }
    durable_json_replace(&path, event)
}

fn clear_transaction(
    paths: &VaultPaths,
    transaction_id: &str,
) -> Result<(), MdbaseWriteTransactionError> {
    durable_remove(&journal_path(paths))?;
    clear_stage(paths, transaction_id)
}

fn clear_stage(
    paths: &VaultPaths,
    transaction_id: &str,
) -> Result<(), MdbaseWriteTransactionError> {
    let stage = transaction_stage_dir(paths, transaction_id);
    match fs::remove_dir_all(&stage) {
        Ok(()) => sync_directory(stage.parent().expect("staging transaction has a parent")),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(MdbaseWriteTransactionError::io(
            "failed to clear staged transaction",
            error,
        )),
    }
}

fn durable_json_replace<T: Serialize>(
    path: &Path,
    value: &T,
) -> Result<(), MdbaseWriteTransactionError> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| {
        MdbaseWriteTransactionError::io("failed to encode durable state", error)
    })?;
    crate::durable::replace(path, &bytes, crate::durable::Durability::Full)
        .map_err(|error| MdbaseWriteTransactionError::io("failed to replace durable state", error))
}

fn durable_remove(path: &Path) -> Result<(), MdbaseWriteTransactionError> {
    match fs::remove_file(path) {
        Ok(()) => sync_directory(path.parent().expect("durable file has a parent")),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(MdbaseWriteTransactionError::io(
            "failed to remove durable state",
            error,
        )),
    }
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, MdbaseWriteTransactionError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Err(MdbaseWriteTransactionError::new(
                "not_found",
                "durable state was not found",
            ));
        }
        Err(error) => {
            return Err(MdbaseWriteTransactionError::io(
                "failed to open durable state",
                error,
            ))
        }
    };
    if file
        .metadata()
        .map_err(|error| MdbaseWriteTransactionError::io("failed to inspect durable state", error))?
        .len()
        > limit
    {
        return Err(MdbaseWriteTransactionError::new(
            "state_limit_exceeded",
            "durable mdbase state exceeds its byte limit",
        ));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| MdbaseWriteTransactionError::io("failed to read durable state", error))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > limit {
        return Err(MdbaseWriteTransactionError::new(
            "state_limit_exceeded",
            "durable mdbase state exceeds its byte limit",
        ));
    }
    Ok(bytes)
}

fn read_optional(
    collection: &super::MdbaseCollection,
    path: &str,
) -> Result<Option<String>, std::io::Error> {
    match secure_read_to_string(&collection.root, Path::new(path)) {
        Ok(contents) => Ok(Some(contents)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn ensure_collection_belongs_to_vault(
    paths: &VaultPaths,
    collection: &super::MdbaseCollection,
) -> Result<(), MdbaseWriteTransactionError> {
    let vault = fs::canonicalize(paths.vault_root())
        .map_err(|error| MdbaseWriteTransactionError::io("failed to resolve vault root", error))?;
    let vulcan_state = fs::canonicalize(paths.vulcan_dir()).map_err(|error| {
        MdbaseWriteTransactionError::io("failed to resolve .vulcan state root", error)
    })?;
    let collection_root = fs::canonicalize(&collection.root).map_err(|error| {
        MdbaseWriteTransactionError::io("failed to resolve collection root", error)
    })?;
    if !collection_root.starts_with(&vault) || collection_root.starts_with(vulcan_state) {
        return Err(MdbaseWriteTransactionError::new(
            "invalid_request",
            "mdbase collection must be inside the active vault",
        ));
    }
    Ok(())
}

fn ensure_collection_identity(
    collection: &super::MdbaseCollection,
    expected: &str,
) -> Result<(), MdbaseWriteTransactionError> {
    let current = fs::canonicalize(&collection.root)
        .map_err(|error| {
            MdbaseWriteTransactionError::io("failed to resolve collection during recovery", error)
        })?
        .to_string_lossy()
        .replace('\\', "/");
    if current != expected {
        return Err(MdbaseWriteTransactionError::new(
            "recovery_blocked",
            "mdbase collection identity changed while a transaction requires recovery",
        ));
    }
    Ok(())
}

fn staged_path(
    paths: &VaultPaths,
    transaction_id: &str,
    change: &MdbaseWritePreviewChange,
) -> PathBuf {
    let index = sha256(change.path.as_bytes())
        .trim_start_matches("sha256:")
        .to_string();
    transaction_stage_dir(paths, transaction_id).join(index)
}

fn state_root(paths: &VaultPaths) -> PathBuf {
    paths
        .operational_state_dir()
        .unwrap_or_else(|_| paths.vulcan_dir().to_path_buf())
        .join(MDBASE_WRITE_STATE_DIR)
}

fn journal_path(paths: &VaultPaths) -> PathBuf {
    state_root(paths).join("journal.json")
}

/// Blocked transactions moved aside so writes to other records can proceed.
fn parked_dir(paths: &VaultPaths) -> PathBuf {
    state_root(paths).join("blocked")
}

fn parked_journal_path(paths: &VaultPaths, transaction_id: &str) -> PathBuf {
    parked_dir(paths).join(format!("{transaction_id}.json"))
}

fn transaction_stage_dir(paths: &VaultPaths, transaction_id: &str) -> PathBuf {
    state_root(paths).join("staging").join(transaction_id)
}

fn receipt_path(paths: &VaultPaths, identity: &OperationIdentity) -> PathBuf {
    let key = format!(
        "{}\0{}\0{}",
        identity.caller_id, identity.instance_id, identity.idempotency_key
    );
    state_root(paths).join("receipts").join(format!(
        "{}.json",
        sha256(key.as_bytes()).trim_start_matches("sha256:")
    ))
}

fn sha256(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

fn timestamp_now() -> String {
    jiff::Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

fn bounded_message(message: &str) -> String {
    message.chars().take(2_048).collect()
}

#[cfg(unix)]
fn sync_directory(directory: &Path) -> Result<(), MdbaseWriteTransactionError> {
    File::open(directory)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| MdbaseWriteTransactionError::io("failed to sync directory", error))
}

#[cfg(not(unix))]
// Keep the fallible signature shared with Unix so durability call sites cannot
// accidentally discard Unix directory-sync failures behind platform cfgs.
#[allow(clippy::unnecessary_wraps)]
fn sync_directory(_directory: &Path) -> Result<(), MdbaseWriteTransactionError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mdbase::{
        build_mdbase_write_preview, load_mdbase_collection, MdbaseWritePreviewChangeRequest,
        MdbaseWritePreviewRequest,
    };
    use crate::paths::initialize_vulcan_dir;
    use std::cell::Cell;
    use tempfile::tempdir;

    fn ulid_at(time: SystemTime) -> String {
        Ulid::from_datetime(time).to_string()
    }

    #[test]
    fn outbox_pruning_bounds_age_and_count_but_keeps_current_event() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path();
        let now = SystemTime::now();
        let old = now - Duration::from_hours(192);
        let current = ulid_at(old);
        let expired = ulid_at(old - Duration::from_secs(60));
        fs::write(directory.join(format!("{current}.json")), "{}").unwrap();
        fs::write(directory.join(format!("{expired}.json")), "{}").unwrap();
        fs::write(directory.join("not-a-ulid.json"), "{}").unwrap();
        let mut recent = Vec::new();
        for offset in 0..(OUTBOX_MAX_EVENTS as u64 + 5) {
            let id = ulid_at(now - Duration::from_millis(offset * 10));
            fs::write(directory.join(format!("{id}.json")), "{}").unwrap();
            recent.push(id);
        }

        prune_outbox(directory, &current, now).unwrap();

        assert!(directory.join(format!("{current}.json")).exists());
        assert!(!directory.join(format!("{expired}.json")).exists());
        assert!(directory.join("not-a-ulid.json").exists());
        let kept = recent
            .iter()
            .filter(|id| directory.join(format!("{id}.json")).exists())
            .count();
        assert_eq!(
            kept,
            OUTBOX_MAX_EVENTS - 1,
            "the current event uses one slot"
        );
        // The newest events survive the cap.
        assert!(directory.join(format!("{}.json", recent[0])).exists());
        assert!(!directory
            .join(format!("{}.json", recent.last().unwrap()))
            .exists());
    }

    #[test]
    fn receipt_pruning_expires_old_receipts_at_most_hourly() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        fs::create_dir_all(&root).unwrap();
        let paths = VaultPaths::new(&root);
        initialize_vulcan_dir(&paths).unwrap();
        ensure_state_layout(&paths).unwrap();
        let receipts = state_root(&paths).join("receipts");
        let now = SystemTime::now();
        let write_receipt = |name: &str, age_days: u64| {
            let path = receipts.join(format!("{name}.json"));
            let file = File::create(&path).unwrap();
            file.set_modified(now - Duration::from_secs(age_days * 24 * 60 * 60))
                .unwrap();
            path
        };
        let fresh = write_receipt("fresh", 1);
        let stale = write_receipt("stale", 31);

        prune_operational_state(&paths, "", now);
        assert!(fresh.exists());
        assert!(!stale.exists());

        // Within the interval, receipt pruning is skipped.
        let stale = write_receipt("stale-again", 40);
        prune_operational_state(&paths, "", now + Duration::from_mins(10));
        assert!(stale.exists());
        prune_operational_state(&paths, "", now + Duration::from_hours(2));
        assert!(!stale.exists());
        assert!(fresh.exists());
    }

    #[test]
    fn legacy_mdbase_state_migrates_atomically_with_journal_and_snapshots() {
        let temporary = tempdir().expect("temporary directory");
        let legacy = temporary.path().join("shared/mdbase-write");
        let private = temporary.path().join("private/mdbase-write");
        fs::create_dir_all(legacy.join("staging/transaction")).expect("legacy staging directory");
        fs::write(legacy.join("journal.json"), b"journal").expect("legacy journal");
        fs::write(legacy.join("staging/transaction/blob"), b"staged").expect("legacy staged bytes");

        migrate_legacy_state_directory(&legacy, &private).expect("migrate state");
        assert_eq!(
            fs::read(private.join("journal.json")).expect("journal"),
            b"journal"
        );
        assert_eq!(
            fs::read(private.join("staging/transaction/blob")).expect("staged bytes"),
            b"staged"
        );
        assert!(
            legacy.join("journal.json").exists(),
            "legacy state is preserved"
        );
        migrate_legacy_state_directory(&legacy, &private).expect("repeat is idempotent");
    }

    #[cfg(unix)]
    #[test]
    fn legacy_mdbase_symlink_blocks_private_migration() {
        use std::os::unix::fs::symlink;

        let temporary = tempdir().expect("temporary directory");
        let legacy = temporary.path().join("shared/mdbase-write");
        let private = temporary.path().join("private/mdbase-write");
        fs::create_dir_all(&legacy).expect("legacy state");
        let outside = temporary.path().join("outside");
        fs::write(&outside, b"outside").expect("outside file");
        symlink(&outside, legacy.join("journal.json")).expect("legacy symlink");

        let error = migrate_legacy_state_directory(&legacy, &private).expect_err("unsafe state");
        assert_eq!(error.code, "state_unsafe");
        assert!(!private.exists());
    }

    #[test]
    fn unsupported_directory_sync_is_reported_before_transaction_state() {
        let temporary = tempdir().expect("temporary directory");
        let missing = temporary.path().join("missing-collection");
        let error = verify_android_directory_sync(&missing).expect_err("missing directory");
        assert_eq!(error.code, "unsupported_storage");
        assert!(!temporary.path().join("mdbase-write").exists());
    }

    fn write(root: &Path, path: &str, contents: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().expect("fixture parent"))
            .expect("create fixture directory");
        fs::write(path, contents).expect("write fixture");
    }

    fn directory_entry_names(root: &Path, path: &str) -> Vec<String> {
        let mut names = fs::read_dir(root.join(path))
            .expect("read fixture directory")
            .map(|entry| {
                entry
                    .expect("read fixture entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    fn fixture() -> (
        tempfile::TempDir,
        VaultPaths,
        super::super::MdbaseCollection,
    ) {
        let directory = tempdir().expect("temporary vault");
        let paths = VaultPaths::new(directory.path());
        initialize_vulcan_dir(&paths).expect("initialize vault");
        write(directory.path(), "mdbase.yaml", "spec_version: 0.3.0\n");
        write(directory.path(), "records/a.md", "before a\n");
        write(directory.path(), "records/b.md", "before b\n");
        let collection = load_mdbase_collection(directory.path())
            .expect("load collection")
            .expect("collection");
        (directory, paths, collection)
    }

    fn preview(
        collection: &super::super::MdbaseCollection,
        changes: Vec<MdbaseWritePreviewChangeRequest>,
    ) -> MdbaseWritePreview {
        build_mdbase_write_preview(
            collection,
            MdbaseWritePreviewRequest {
                plan_id: "plan-1".to_string(),
                caller_id: "caller".to_string(),
                instance_id: "instance".to_string(),
                operation: "batch".to_string(),
                issued_at: jiff::civil::date(2026, 9, 13)
                    .at(12, 0, 0, 0)
                    .to_zoned(jiff::tz::TimeZone::UTC)
                    .unwrap()
                    .timestamp(),
                expires_at: jiff::civil::date(2026, 9, 13)
                    .at(12, 10, 0, 0)
                    .to_zoned(jiff::tz::TimeZone::UTC)
                    .unwrap()
                    .timestamp(),
                permission_revision: "grant:v1".to_string(),
                config_revision: "config:v1".to_string(),
                changes,
                matched_types: vec!["task".to_string()],
                relevant_record_namespaces: vec!["records/**".to_string()],
                generated_values: BTreeMap::new(),
            },
        )
        .expect("build preview")
    }

    fn verification() -> MdbaseWritePreviewVerification<'static> {
        MdbaseWritePreviewVerification {
            caller_id: "caller",
            instance_id: "instance",
            operation: "batch",
            permission_revision: "grant:v1",
            config_revision: "config:v1",
            now: jiff::civil::date(2026, 9, 13)
                .at(12, 1, 0, 0)
                .to_zoned(jiff::tz::TimeZone::UTC)
                .unwrap()
                .timestamp(),
            known_revisions: None,
        }
    }

    #[test]
    #[cfg_attr(
        not(unix),
        ignore = "scoped and indexed paths need Unix stat fingerprints"
    )]
    #[allow(clippy::too_many_lines)]
    fn lock_free_readers_serve_the_state_from_before_an_unpublished_write() {
        use crate::mdbase::{
            compile_mdbase_prepared_query, execute_retained_mdbase_query,
            load_mdbase_contract_registry, load_mdbase_type_registry, refresh_mdbase_record_cache,
            walk_mdbase_retained_scope, MdbaseIndexedQueryMetrics, MdbaseRetainedRows,
        };
        let (directory, paths, _) = fixture();
        write(directory.path(), "records/c.md", "before c\n");
        let collection = load_mdbase_collection(directory.path()).unwrap().unwrap();
        let types = load_mdbase_type_registry(&collection).unwrap();
        let contracts = load_mdbase_contract_registry(&collection, &types).unwrap();
        let mut database = crate::CacheDatabase::open(&paths).unwrap();
        refresh_mdbase_record_cache(&mut database, &collection, &types, &contracts).unwrap();
        let connection = rusqlite::Connection::open(paths.cache_db()).unwrap();
        let query = compile_mdbase_prepared_query(&serde_json::json!({})).unwrap();
        let mut metrics = MdbaseIndexedQueryMetrics::default();
        let mut rows = MdbaseRetainedRows::default();
        let execute = |rows: &MdbaseRetainedRows,
                       proof: &crate::mdbase::MdbaseRetainedProof,
                       metrics: &mut MdbaseIndexedQueryMetrics| {
            execute_retained_mdbase_query(
                &connection,
                &collection,
                &types,
                &contracts,
                &query,
                None,
                jiff::Timestamp::now(),
                rows,
                proof,
                false,
                metrics,
            )
            .unwrap()
            .unwrap()
        };
        let walk = walk_mdbase_retained_scope(&collection, &types, &contracts, None)
            .unwrap()
            .unwrap();
        let proof = walk
            .reconcile(&connection, &collection, &mut rows, &mut metrics)
            .unwrap()
            .unwrap();
        let before = execute(&rows, &proof, &mut metrics);
        assert_eq!(before.meta.total_count, 3);

        // Replace a, delete c, and create d; the core transaction publishes
        // no record cache, so every committed boundary is an unpublished one.
        let preview = preview(
            &collection,
            vec![
                MdbaseWritePreviewChangeRequest {
                    path: "records/a.md".to_string(),
                    after: Some("after a\n".to_string()),
                    if_revision: None,
                },
                MdbaseWritePreviewChangeRequest {
                    path: "records/c.md".to_string(),
                    after: None,
                    if_revision: None,
                },
                MdbaseWritePreviewChangeRequest {
                    path: "records/d.md".to_string(),
                    after: Some("new d\n".to_string()),
                    if_revision: None,
                },
            ],
        );
        let request = MdbaseWriteApplyRequest {
            preview: &preview,
            verification: verification(),
            idempotency_key: "lock-free-reader",
        };
        let mut observed = false;
        apply_with_boundary_hook(
            &paths,
            &collection,
            &request,
            |_| Ok(()),
            |boundary| {
                if boundary != "commit_decided" {
                    return Ok(());
                }
                let walk = walk_mdbase_retained_scope(&collection, &types, &contracts, None)
                    .unwrap()
                    .unwrap();
                let mut reconciled = MdbaseIndexedQueryMetrics::default();
                assert!(walk
                    .reconcile(&connection, &collection, &mut rows, &mut reconciled)
                    .unwrap()
                    .is_none());
                assert!(reconciled.freshness_miss);
                let in_flight = load_mdbase_in_flight_write(&paths).unwrap();
                let proof = walk.proof_before_write(&rows, &in_flight, None).unwrap();
                assert_eq!(execute(&rows, &proof, &mut reconciled), before);
                // A change the write does not explain is never excused.
                write(directory.path(), "records/b.md", "external b\n");
                let walk = walk_mdbase_retained_scope(&collection, &types, &contracts, None)
                    .unwrap()
                    .unwrap();
                assert!(walk.proof_before_write(&rows, &in_flight, None).is_none());
                observed = true;
                Ok(())
            },
        )
        .unwrap();
        assert!(observed);

        // Once another request reconciles the rows to the published state, an
        // older proof is rejected instead of pairing its membership (with c,
        // without d) with newer rows.
        refresh_mdbase_record_cache(&mut database, &collection, &types, &contracts).unwrap();
        let walk = walk_mdbase_retained_scope(&collection, &types, &contracts, None)
            .unwrap()
            .unwrap();
        let fresh = walk
            .reconcile(&connection, &collection, &mut rows, &mut metrics)
            .unwrap()
            .unwrap();
        assert!(execute_retained_mdbase_query(
            &connection,
            &collection,
            &types,
            &contracts,
            &query,
            None,
            jiff::Timestamp::now(),
            &rows,
            &proof,
            true,
            &mut metrics,
        )
        .unwrap()
        .is_none());
        let after = execute(&rows, &fresh, &mut metrics);
        assert_eq!(
            after
                .results
                .iter()
                .map(|row| row.file["path"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["records/a.md", "records/b.md", "records/d.md"]
        );
        // A later change that only adds and modifies records leaves the older
        // visible set inside the rows; the version alone rejects it.
        write(directory.path(), "records/a.md", "again a\n");
        write(directory.path(), "records/e.md", "new e\n");
        refresh_mdbase_record_cache(&mut database, &collection, &types, &contracts).unwrap();
        let walk = walk_mdbase_retained_scope(&collection, &types, &contracts, None)
            .unwrap()
            .unwrap();
        let latest = walk
            .reconcile(&connection, &collection, &mut rows, &mut metrics)
            .unwrap()
            .unwrap();
        assert!(execute_retained_mdbase_query(
            &connection,
            &collection,
            &types,
            &contracts,
            &query,
            None,
            jiff::Timestamp::now(),
            &rows,
            &fresh,
            true,
            &mut metrics,
        )
        .unwrap()
        .is_none());
        assert_eq!(execute(&rows, &latest, &mut metrics).meta.total_count, 4);
    }

    #[test]
    fn control_filter_is_enforced_at_both_transaction_rechecks() {
        use crate::permissions::{PathPermission, ResourceSpecifier};
        for staged in [false, true] {
            for hidden in [None, Some("invalid: [SECRET"), Some("type: object\n")] {
                let (directory, paths, collection) = fixture();
                let preview = preview(
                    &collection,
                    vec![MdbaseWritePreviewChangeRequest {
                        path: "records/a.md".into(),
                        after: Some("after\n".into()),
                        if_revision: None,
                    }],
                );
                let filter = PermissionFilter::new(PathPermission {
                    allow: vec![ResourceSpecifier::All],
                    deny: vec![ResourceSpecifier::Note("hidden.txt".into())],
                });
                if let Some(contents) = hidden {
                    write(directory.path(), "hidden.txt", contents);
                }
                let change_control = || {
                    write(
                        directory.path(),
                        "_types/task.md",
                        "---\nschema: {ref: ../hidden.txt}\n---\n",
                    );
                };
                if !staged {
                    change_control();
                }
                let request = MdbaseWriteApplyRequest {
                    preview: &preview,
                    verification: verification(),
                    idempotency_key: "control-recheck",
                };
                let mut preflight_called = false;
                let error = apply_with_control_filter_boundary_hook(
                    &paths,
                    &collection,
                    &request,
                    Some(&filter),
                    || {
                        preflight_called = true;
                        Ok(())
                    },
                    |_| panic!("denied controls must not reconcile"),
                    |boundary| {
                        if staged && boundary == "replacements_staged" {
                            change_control();
                        }
                        Ok(())
                    },
                )
                .unwrap_err();
                assert_eq!(error.code, "permission_denied");
                assert_eq!(
                    error.message,
                    "permission denied for required mdbase controls"
                );
                assert_eq!(preflight_called, staged);
                assert_eq!(
                    fs::read_to_string(directory.path().join("records/a.md")).unwrap(),
                    "before a\n"
                );
                assert!(list_mdbase_write_outbox(&paths).unwrap().is_empty());
                assert!(acquire_mdbase_consistent_read(&paths).is_ok());
            }
        }
    }

    #[test]
    fn batch_commits_once_then_replays_durable_receipt() {
        let (directory, paths, collection) = fixture();
        let preview = preview(
            &collection,
            vec![
                MdbaseWritePreviewChangeRequest {
                    path: "records/a.md".to_string(),
                    after: Some("after a\n".to_string()),
                    if_revision: None,
                },
                MdbaseWritePreviewChangeRequest {
                    path: "records/new.md".to_string(),
                    after: Some("new\n".to_string()),
                    if_revision: None,
                },
            ],
        );
        let request = MdbaseWriteApplyRequest {
            preview: &preview,
            verification: verification(),
            idempotency_key: "key-1",
        };
        // An expired undelivered event from an earlier session is pruned by
        // the next commit instead of accumulating.
        ensure_state_layout(&paths).unwrap();
        let expired = state_root(&paths).join("outbox").join(format!(
            "{}.json",
            ulid_at(SystemTime::now() - Duration::from_hours(240))
        ));
        fs::write(&expired, "{}").unwrap();
        let mut reconciliations = 0;
        let outcome = apply_mdbase_write_transaction(&paths, &collection, &request, |_| {
            reconciliations += 1;
            Ok(())
        })
        .expect("apply");
        assert!(!expired.exists());
        assert_eq!(outcome.status, MdbaseWriteOutcomeStatus::Committed);
        assert!(!outcome.replayed);
        assert_eq!(reconciliations, 1);
        assert_eq!(
            fs::read_to_string(directory.path().join("records/a.md")).unwrap(),
            "after a\n"
        );
        assert_eq!(
            fs::read_to_string(directory.path().join("records/new.md")).unwrap(),
            "new\n"
        );
        fs::write(paths.cache_db(), "rebuildable cache bytes").expect("cache fixture");
        fs::remove_file(paths.cache_db()).expect("clear rebuildable cache");
        let replay = apply_mdbase_write_transaction(&paths, &collection, &request, |_| {
            panic!("receipt replay must not reconcile")
        })
        .expect("replay");
        assert!(replay.replayed);
        assert_eq!(replay.transaction_id, outcome.transaction_id);
        assert!(state_root(&paths)
            .join("outbox")
            .join(format!("{}.json", outcome.transaction_id))
            .is_file());
        let events = list_mdbase_write_outbox(&paths).expect("list outbox");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].transaction_id, outcome.transaction_id);
        assert!(
            acknowledge_mdbase_write_outbox(&paths, &outcome.transaction_id)
                .expect("acknowledge event")
        );
        assert!(list_mdbase_write_outbox(&paths)
            .expect("empty outbox")
            .is_empty());
        assert!(
            !acknowledge_mdbase_write_outbox(&paths, &outcome.transaction_id)
                .expect("idempotent acknowledgement")
        );
    }

    #[test]
    fn preflight_runs_once_and_is_skipped_for_idempotent_replay() {
        let (_directory, paths, collection) = fixture();
        let preview = preview(
            &collection,
            vec![MdbaseWritePreviewChangeRequest {
                path: "records/a.md".to_string(),
                after: Some("after a\n".to_string()),
                if_revision: None,
            }],
        );
        let request = MdbaseWriteApplyRequest {
            preview: &preview,
            verification: verification(),
            idempotency_key: "preflight-once",
        };
        let calls = Cell::new(0);
        apply_mdbase_write_transaction_with_preflight(
            &paths,
            &collection,
            &request,
            || {
                calls.set(calls.get() + 1);
                Ok(())
            },
            |_| Ok(()),
        )
        .expect("first apply");
        let replay = apply_mdbase_write_transaction_with_preflight(
            &paths,
            &collection,
            &request,
            || {
                calls.set(calls.get() + 1);
                Ok(())
            },
            |_| Ok(()),
        )
        .expect("replay");

        assert!(replay.replayed);
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn precommit_crash_rolls_back_and_postcommit_crash_rolls_forward() {
        let (directory, paths, collection) = fixture();
        let preview = preview(
            &collection,
            vec![
                MdbaseWritePreviewChangeRequest {
                    path: "records/a.md".to_string(),
                    after: Some("after a\n".to_string()),
                    if_revision: None,
                },
                MdbaseWritePreviewChangeRequest {
                    path: "records/b.md".to_string(),
                    after: Some("after b\n".to_string()),
                    if_revision: None,
                },
            ],
        );
        let request = MdbaseWriteApplyRequest {
            preview: &preview,
            verification: verification(),
            idempotency_key: "precommit",
        };
        let mut replacements = 0;
        let interrupted = apply_with_boundary_hook(
            &paths,
            &collection,
            &request,
            |_| Ok(()),
            |boundary| {
                if boundary == "after_replace" {
                    replacements += 1;
                }
                if replacements == 1 {
                    return Err(MdbaseWriteTransactionError::new(
                        "interrupted",
                        "fault injection",
                    ));
                }
                Ok(())
            },
        );
        assert_eq!(interrupted.unwrap_err().code, "interrupted");
        assert_eq!(
            acquire_mdbase_consistent_read(&paths).unwrap_err().code,
            "recovery_required"
        );
        // Lock-free readers report an interrupted write, but treat a journal
        // under an active writer as that writer's own transaction.
        assert_eq!(
            check_mdbase_lock_free_read(&paths).unwrap_err().code,
            "recovery_required"
        );
        {
            let _writer = acquire_write_lock(&paths).unwrap();
            check_mdbase_lock_free_read(&paths).expect("active writer");
        }
        recover_mdbase_write_transaction(&paths, &collection, |_| Ok(()))
            .expect("rollback recovery");
        check_mdbase_lock_free_read(&paths).expect("recovered");
        assert_eq!(
            fs::read_to_string(directory.path().join("records/a.md")).unwrap(),
            "before a\n"
        );
        assert_eq!(
            fs::read_to_string(directory.path().join("records/b.md")).unwrap(),
            "before b\n"
        );

        let request = MdbaseWriteApplyRequest {
            preview: &preview,
            verification: verification(),
            idempotency_key: "postcommit",
        };
        let interrupted = apply_with_boundary_hook(
            &paths,
            &collection,
            &request,
            |_| Ok(()),
            |boundary| {
                if boundary == "commit_decided" {
                    return Err(MdbaseWriteTransactionError::new(
                        "interrupted",
                        "fault injection",
                    ));
                }
                Ok(())
            },
        );
        assert_eq!(interrupted.unwrap_err().code, "interrupted");
        let recovered = recover_mdbase_write_transaction(&paths, &collection, |_| Ok(()))
            .expect("roll-forward recovery")
            .expect("committed outcome");
        assert_eq!(recovered.status, MdbaseWriteOutcomeStatus::Committed);
        assert_eq!(
            fs::read_to_string(directory.path().join("records/a.md")).unwrap(),
            "after a\n"
        );
        assert_eq!(
            fs::read_to_string(directory.path().join("records/b.md")).unwrap(),
            "after b\n"
        );
    }

    /// Interrupt a one-path write after it replaced the file, then edit the
    /// file externally so recovery blocks.
    fn blocked_write(
        directory: &Path,
        paths: &VaultPaths,
        collection: &super::super::MdbaseCollection,
        path: &str,
    ) {
        let preview = self::preview(
            collection,
            vec![MdbaseWritePreviewChangeRequest {
                path: path.to_string(),
                after: Some("after\n".to_string()),
                if_revision: None,
            }],
        );
        let request = MdbaseWriteApplyRequest {
            preview: &preview,
            verification: verification(),
            idempotency_key: "blocked",
        };
        let interrupted = apply_with_boundary_hook(
            paths,
            collection,
            &request,
            |_| Ok(()),
            |boundary| {
                if boundary == "after_replace" {
                    return Err(MdbaseWriteTransactionError::new(
                        "interrupted",
                        "fault injection",
                    ));
                }
                Ok(())
            },
        );
        assert!(interrupted.is_err());
        write(directory, path, "external\n");
        let error = recover_mdbase_write_transaction(paths, collection, |_| Ok(())).unwrap_err();
        assert_eq!(error.code, "recovery_blocked");
    }

    fn write_one(
        paths: &VaultPaths,
        collection: &super::super::MdbaseCollection,
        path: &str,
        key: &str,
    ) -> Result<MdbaseWriteOutcome, MdbaseWriteTransactionError> {
        let preview = self::preview(
            collection,
            vec![MdbaseWritePreviewChangeRequest {
                path: path.to_string(),
                after: Some(format!("{key}\n")),
                if_revision: None,
            }],
        );
        apply_mdbase_write_transaction(
            paths,
            collection,
            &MdbaseWriteApplyRequest {
                preview: &preview,
                verification: verification(),
                idempotency_key: key,
            },
            |_| Ok(()),
        )
    }

    fn review_id(paths: &VaultPaths, collection: &super::super::MdbaseCollection) -> String {
        inspect_mdbase_write_transaction(paths, collection)
            .unwrap()
            .expect("review")
            .transaction_id
    }

    #[test]
    fn a_blocked_record_write_holds_only_its_own_paths() {
        let (directory, paths, collection) = fixture();
        blocked_write(directory.path(), &paths, &collection, "records/a.md");

        // Another record can be written; the blocked transaction is set aside.
        write_one(&paths, &collection, "records/b.md", "other").expect("unrelated write");
        assert_eq!(
            fs::read_to_string(directory.path().join("records/b.md")).unwrap(),
            "other\n"
        );
        assert!(load_journal(&paths).unwrap().is_none());
        assert!(acquire_mdbase_consistent_read(&paths).unwrap().is_some());

        // Its own path stays refused, and names only that path.
        assert_eq!(
            mdbase_write_blocked_transactions(&paths),
            vec![review_id(&paths, &collection)]
        );
        let refused = write_one(&paths, &collection, "records/a.md", "again").unwrap_err();
        assert_eq!(refused.code, "recovery_blocked");
        assert!(
            refused.message.contains("records/a.md"),
            "{}",
            refused.message
        );
        assert_eq!(
            fs::read_to_string(directory.path().join("records/a.md")).unwrap(),
            "external\n"
        );

        // Review and accept-current find it where it was set aside.
        let review = inspect_mdbase_write_transaction(&paths, &collection)
            .unwrap()
            .expect("blocked review");
        assert_eq!(review.recovery, "blocked");
        accept_current_mdbase_write_transaction(
            &paths,
            &collection,
            &review.transaction_id,
            &review.review_token,
            false,
        )
        .expect("accept current");
        assert!(inspect_mdbase_write_transaction(&paths, &collection)
            .unwrap()
            .is_none());
        assert!(mdbase_write_blocked_transactions(&paths).is_empty());
        write_one(&paths, &collection, "records/a.md", "resolved").expect("path released");
    }

    #[test]
    fn a_blocked_control_write_holds_only_its_own_paths() {
        let (directory, paths, collection) = fixture();
        write(directory.path(), "_types/task.md", "before type\n");
        blocked_write(directory.path(), &paths, &collection, "_types/task.md");

        // The collection stays readable and other files writable.
        assert!(acquire_mdbase_consistent_read(&paths).unwrap().is_some());
        write_one(&paths, &collection, "records/b.md", "other").expect("unrelated write");
        assert_eq!(
            fs::read_to_string(directory.path().join("records/b.md")).unwrap(),
            "other\n"
        );
        assert!(load_journal(&paths).unwrap().is_none());

        // The control it touched stays as it is on disk, and refused.
        let id = review_id(&paths, &collection);
        assert_eq!(mdbase_write_blocked_transactions(&paths), vec![id]);
        let refused = write_one(&paths, &collection, "_types/task.md", "again").unwrap_err();
        assert_eq!(refused.code, "recovery_blocked");
        assert_eq!(
            fs::read_to_string(directory.path().join("_types/task.md")).unwrap(),
            "external\n"
        );
    }

    /// An editor that reformats a note as soon as it changes saves over the
    /// replacement before the read-back. That newer edit wins and the write
    /// commits; a mismatch the file's time does not explain still blocks.
    #[test]
    fn an_edit_saved_right_after_the_write_lets_it_commit() {
        let run = |key: &'static str, later: bool| {
            let (directory, paths, collection) = fixture();
            let preview = self::preview(
                &collection,
                vec![MdbaseWritePreviewChangeRequest {
                    path: "records/a.md".to_string(),
                    after: Some("after a\n".to_string()),
                    if_revision: None,
                }],
            );
            AFTER_WRITE.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move |path: &Path| {
                    let written = fs::metadata(path).unwrap().modified().unwrap();
                    fs::write(path, "reformatted\n").unwrap();
                    let file = File::options().write(true).open(path).unwrap();
                    file.set_modified(if later {
                        written + std::time::Duration::from_secs(1)
                    } else {
                        written
                    })
                    .unwrap();
                }));
            });
            let result = apply_mdbase_write_transaction(
                &paths,
                &collection,
                &MdbaseWriteApplyRequest {
                    preview: &preview,
                    verification: verification(),
                    idempotency_key: key,
                },
                |_| Ok(()),
            );
            AFTER_WRITE.with(|hook| *hook.borrow_mut() = None);
            assert_eq!(
                fs::read_to_string(directory.path().join("records/a.md")).unwrap(),
                "reformatted\n"
            );
            (result, load_journal(&paths).unwrap(), directory)
        };

        let (result, journal, _directory) = run("edited-after", true);
        assert_eq!(result.unwrap().status, MdbaseWriteOutcomeStatus::Committed);
        assert!(journal.is_none(), "no transaction is left behind");

        let (result, journal, _directory) = run("unexplained", false);
        assert_eq!(result.unwrap_err().code, "recovery_blocked");
        assert_eq!(journal.unwrap().phase, JournalPhase::Blocked);
    }

    #[test]
    #[allow(clippy::too_many_lines)] // One blocked journal, then its review and retirement.
    fn recovery_preserves_external_edits_and_blocks_the_transaction() {
        let (directory, paths, collection) = fixture();
        let preview = self::preview(
            &collection,
            vec![MdbaseWritePreviewChangeRequest {
                path: "records/a.md".to_string(),
                after: Some("after a\n".to_string()),
                if_revision: None,
            }],
        );
        let request = MdbaseWriteApplyRequest {
            preview: &preview,
            verification: verification(),
            idempotency_key: "blocked",
        };
        let interrupted = apply_with_boundary_hook(
            &paths,
            &collection,
            &request,
            |_| Ok(()),
            |boundary| {
                if boundary == "after_replace" {
                    return Err(MdbaseWriteTransactionError::new(
                        "interrupted",
                        "fault injection",
                    ));
                }
                Ok(())
            },
        );
        assert!(interrupted.is_err());
        assert!(mdbase_write_recovery_pending(&paths));
        write(directory.path(), "records/a.md", "external\n");
        let error = recover_mdbase_write_transaction(&paths, &collection, |_| Ok(())).unwrap_err();
        assert_eq!(error.code, "recovery_blocked");
        // A blocked transaction needs a person; automatic recovery skips it.
        assert!(!mdbase_write_recovery_pending(&paths));
        // It holds only a record, so the rest of the collection stays readable.
        assert!(acquire_mdbase_consistent_read(&paths).unwrap().is_some());
        assert_eq!(
            fs::read_to_string(directory.path().join("records/a.md")).unwrap(),
            "external\n"
        );
        let journal = load_journal(&paths)
            .expect("journal read")
            .expect("blocked journal");
        assert_eq!(journal.phase, JournalPhase::Blocked);
        assert_eq!(
            journal.conflict.unwrap().observed.as_deref(),
            Some("external\n")
        );
        // A review shows the divergence by digest only; accepting the current
        // files needs its exact token, retires the journal as evidence, and
        // leaves record bytes alone.
        let review = inspect_mdbase_write_transaction(&paths, &collection)
            .unwrap()
            .expect("pending review");
        assert_eq!(review.recovery, "blocked");
        assert!(!review.recoverable);
        assert_eq!(review.blocked_path.as_deref(), Some("records/a.md"));
        assert_eq!(review.changes[0].state, "diverged");
        assert!(!serde_json::to_string(&review).unwrap().contains("external"));
        let stale = accept_current_mdbase_write_transaction(
            &paths,
            &collection,
            &review.transaction_id,
            "wrong",
            false,
        )
        .unwrap_err();
        assert_eq!(stale.code, "review_changed");
        let preview_only = accept_current_mdbase_write_transaction(
            &paths,
            &collection,
            &review.transaction_id,
            &review.review_token,
            true,
        )
        .unwrap();
        assert!(preview_only.retired_journal.is_none());
        assert!(load_journal(&paths).unwrap().is_some());
        let accepted = accept_current_mdbase_write_transaction(
            &paths,
            &collection,
            &review.transaction_id,
            &review.review_token,
            false,
        )
        .unwrap();
        assert_eq!(accepted.changed_paths, vec!["records/a.md".to_string()]);
        let retired = fs::read_to_string(accepted.retired_journal.unwrap()).unwrap();
        assert!(retired.contains("after a"));
        assert!(load_journal(&paths).unwrap().is_none());
        acquire_mdbase_consistent_read(&paths).expect("recovered vault reads");
        assert_eq!(
            fs::read_to_string(directory.path().join("records/a.md")).unwrap(),
            "external\n"
        );

        let (directory, paths, collection) = fixture();
        let preview = self::preview(
            &collection,
            vec![MdbaseWritePreviewChangeRequest {
                path: "records/a.md".to_string(),
                after: Some("after a\n".to_string()),
                if_revision: None,
            }],
        );
        let request = MdbaseWriteApplyRequest {
            preview: &preview,
            verification: verification(),
            idempotency_key: "blocked-after-commit",
        };
        apply_with_boundary_hook(
            &paths,
            &collection,
            &request,
            |_| Ok(()),
            |boundary| {
                if boundary == "commit_decided" {
                    return Err(MdbaseWriteTransactionError::new(
                        "interrupted",
                        "fault injection",
                    ));
                }
                Ok(())
            },
        )
        .expect_err("commit boundary interruption");
        write(directory.path(), "records/a.md", "external after commit\n");
        let error = recover_mdbase_write_transaction(&paths, &collection, |_| Ok(())).unwrap_err();
        assert_eq!(error.code, "recovery_blocked");
        assert_eq!(
            fs::read_to_string(directory.path().join("records/a.md")).unwrap(),
            "external after commit\n"
        );
    }

    #[test]
    fn follow_up_failure_is_committed_and_idempotently_replayed() {
        let (directory, paths, collection) = fixture();
        let preview = preview(
            &collection,
            vec![MdbaseWritePreviewChangeRequest {
                path: "records/a.md".to_string(),
                after: Some("after a\n".to_string()),
                if_revision: None,
            }],
        );
        let request = MdbaseWriteApplyRequest {
            preview: &preview,
            verification: verification(),
            idempotency_key: "follow-up",
        };
        let outcome = apply_mdbase_write_transaction(&paths, &collection, &request, |_| {
            Err("cache refresh failed".to_string())
        })
        .expect("committed failure outcome");
        assert_eq!(
            outcome.status,
            MdbaseWriteOutcomeStatus::CommittedWithFollowUpFailure
        );
        assert!(!state_root(&paths)
            .join("outbox")
            .join(format!("{}.json", outcome.transaction_id))
            .exists());
        assert_eq!(
            fs::read_to_string(directory.path().join("records/a.md")).unwrap(),
            "after a\n"
        );
        let recovered = recover_mdbase_write_transaction(&paths, &collection, |_| Ok(()))
            .expect("recovery")
            .expect("outcome");
        assert_eq!(recovered.status, MdbaseWriteOutcomeStatus::Committed);
        assert!(state_root(&paths)
            .join("outbox")
            .join(format!("{}.json", outcome.transaction_id))
            .is_file());
        let replay = apply_mdbase_write_transaction(&paths, &collection, &request, |_| Ok(()))
            .expect("replay");
        assert!(replay.replayed);
        assert_eq!(
            replay.status,
            MdbaseWriteOutcomeStatus::CommittedWithFollowUpFailure
        );
    }

    #[test]
    fn idempotency_key_reuse_with_different_input_fails() {
        let (_directory, paths, collection) = fixture();
        let first = preview(
            &collection,
            vec![MdbaseWritePreviewChangeRequest {
                path: "records/a.md".to_string(),
                after: Some("after a\n".to_string()),
                if_revision: None,
            }],
        );
        let request = MdbaseWriteApplyRequest {
            preview: &first,
            verification: verification(),
            idempotency_key: "same-key",
        };
        apply_mdbase_write_transaction(&paths, &collection, &request, |_| Ok(()))
            .expect("first apply");
        let mut second = first.clone();
        second.plan_id = "different-plan".to_string();
        second.digest = super::super::write_preview::preview_digest_for_test(&second);
        let request = MdbaseWriteApplyRequest {
            preview: &second,
            verification: verification(),
            idempotency_key: "same-key",
        };
        let error =
            apply_mdbase_write_transaction(&paths, &collection, &request, |_| Ok(())).unwrap_err();
        assert_eq!(error.code, "idempotency_conflict");
    }

    #[test]
    fn limits_are_rejected_before_a_journal_is_created() {
        let (_directory, paths, collection) = fixture();
        let mut preview = preview(
            &collection,
            vec![MdbaseWritePreviewChangeRequest {
                path: "records/a.md".to_string(),
                after: Some("after a\n".to_string()),
                if_revision: None,
            }],
        );
        preview.changes = (0..=MDBASE_WRITE_MAX_CHANGED_FILES)
            .map(|index| MdbaseWritePreviewChange {
                path: format!("records/{index}.md"),
                before: None,
                after: Some(String::new()),
                before_revision: None,
                if_revision: None,
            })
            .collect();
        preview.digest = super::super::write_preview::preview_digest_for_test(&preview);
        let request = MdbaseWriteApplyRequest {
            preview: &preview,
            verification: verification(),
            idempotency_key: "too-many",
        };
        let error =
            apply_mdbase_write_transaction(&paths, &collection, &request, |_| Ok(())).unwrap_err();
        assert_eq!(error.code, "limit_exceeded");
        assert!(!journal_path(&paths).exists());
    }

    #[test]
    fn missing_parent_directories_are_explicit_and_removed_on_rollback() {
        let (directory, paths, collection) = fixture();
        let preview = preview(
            &collection,
            vec![MdbaseWritePreviewChangeRequest {
                path: "new/deep/record.md".to_string(),
                after: Some("new\n".to_string()),
                if_revision: None,
            }],
        );
        let request = MdbaseWriteApplyRequest {
            preview: &preview,
            verification: verification(),
            idempotency_key: "directories",
        };
        let interrupted = apply_with_boundary_hook(
            &paths,
            &collection,
            &request,
            |_| Ok(()),
            |boundary| {
                if boundary == "after_replace" {
                    return Err(MdbaseWriteTransactionError::new(
                        "interrupted",
                        "fault injection",
                    ));
                }
                Ok(())
            },
        );
        assert!(interrupted.is_err());
        let journal = load_journal(&paths).unwrap().unwrap();
        assert_eq!(journal.planned_directories, ["new", "new/deep"]);
        recover_mdbase_write_transaction(&paths, &collection, |_| Ok(())).expect("rollback");
        assert!(!directory.path().join("new").exists());
    }

    #[test]
    fn every_durable_boundary_recovers_in_the_decided_direction() {
        let boundaries = [
            ("journal_prepared", "before a\n"),
            ("replacements_staged", "before a\n"),
            ("before_replace", "before a\n"),
            ("after_replace", "before a\n"),
            ("commit_decided", "after a\n"),
            ("reconciled", "after a\n"),
            ("outbox_written", "after a\n"),
        ];
        for (fault_boundary, expected) in boundaries {
            let (directory, paths, collection) = fixture();
            let preview = preview(
                &collection,
                vec![MdbaseWritePreviewChangeRequest {
                    path: "records/a.md".to_string(),
                    after: Some("after a\n".to_string()),
                    if_revision: None,
                }],
            );
            let request = MdbaseWriteApplyRequest {
                preview: &preview,
                verification: verification(),
                idempotency_key: fault_boundary,
            };
            let interrupted = apply_with_boundary_hook(
                &paths,
                &collection,
                &request,
                |_| Ok(()),
                |boundary| {
                    if boundary == fault_boundary {
                        return Err(MdbaseWriteTransactionError::new(
                            "interrupted",
                            "fault injection",
                        ));
                    }
                    Ok(())
                },
            );
            assert_eq!(interrupted.unwrap_err().code, "interrupted");
            recover_mdbase_write_transaction(&paths, &collection, |_| Ok(()))
                .expect("boundary recovery");
            assert_eq!(
                fs::read_to_string(directory.path().join("records/a.md")).unwrap(),
                expected,
                "wrong recovery direction after {fault_boundary}"
            );
            assert!(!journal_path(&paths).exists());
        }
    }

    /// A rename with a reference rewrite is one transaction: interrupted at
    /// any durable boundary it recovers to entirely before or entirely after.
    #[test]
    fn rename_with_reference_rewrite_recovers_atomically_at_every_boundary() {
        let boundaries = [
            ("journal_prepared", false),
            ("replacements_staged", false),
            ("before_replace", false),
            ("after_replace", false),
            ("commit_decided", true),
            ("reconciled", true),
            ("outbox_written", true),
        ];
        for (fault_boundary, committed) in boundaries {
            let (directory, paths, collection) = fixture();
            let preview = preview(
                &collection,
                vec![
                    MdbaseWritePreviewChangeRequest {
                        path: "records/a.md".to_string(),
                        after: None,
                        if_revision: None,
                    },
                    MdbaseWritePreviewChangeRequest {
                        path: "records/moved/a.md".to_string(),
                        after: Some("before a\n".to_string()),
                        if_revision: None,
                    },
                    MdbaseWritePreviewChangeRequest {
                        path: "records/b.md".to_string(),
                        after: Some("links to [[moved/a]]\n".to_string()),
                        if_revision: None,
                    },
                ],
            );
            let request = MdbaseWriteApplyRequest {
                preview: &preview,
                verification: verification(),
                idempotency_key: fault_boundary,
            };
            let interrupted = apply_with_boundary_hook(
                &paths,
                &collection,
                &request,
                |_| Ok(()),
                |boundary| {
                    if boundary == fault_boundary {
                        return Err(MdbaseWriteTransactionError::new(
                            "interrupted",
                            "fault injection",
                        ));
                    }
                    Ok(())
                },
            );
            assert_eq!(interrupted.unwrap_err().code, "interrupted");
            recover_mdbase_write_transaction(&paths, &collection, |_| Ok(()))
                .expect("boundary recovery");
            let root = directory.path();
            assert_eq!(
                (
                    root.join("records/a.md").exists(),
                    root.join("records/moved/a.md").exists(),
                    fs::read_to_string(root.join("records/b.md")).unwrap(),
                ),
                if committed {
                    (false, true, "links to [[moved/a]]\n".to_string())
                } else {
                    (true, false, "before b\n".to_string())
                },
                "mixed state after {fault_boundary}"
            );
            assert_eq!(
                root.join("records/moved").exists(),
                committed,
                "{fault_boundary}"
            );
            assert!(!journal_path(&paths).exists());
        }
    }

    /// Two cooperating writers planned from the same revision: exactly one
    /// commits and the other is rejected without overwriting it.
    #[test]
    fn racing_writers_commit_exactly_once() {
        let (directory, paths, collection) = fixture();
        let plans = ["first\n", "second\n"].map(|after| {
            preview(
                &collection,
                vec![MdbaseWritePreviewChangeRequest {
                    path: "records/a.md".to_string(),
                    after: Some(after.to_string()),
                    if_revision: None,
                }],
            )
        });
        let outcomes = std::thread::scope(|threads| {
            let handles = plans
                .iter()
                .zip(["key-first", "key-second"])
                .map(|(preview, key)| {
                    let (paths, collection) = (&paths, &collection);
                    threads.spawn(move || {
                        apply_mdbase_write_transaction(
                            paths,
                            collection,
                            &MdbaseWriteApplyRequest {
                                preview,
                                verification: verification(),
                                idempotency_key: key,
                            },
                            |_| Ok(()),
                        )
                    })
                })
                .collect::<Vec<_>>();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect::<Vec<_>>()
        });
        let committed = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
        assert_eq!(committed, 1, "{outcomes:?}");
        let winner = if outcomes[0].is_ok() {
            "first\n"
        } else {
            "second\n"
        };
        assert_eq!(
            fs::read_to_string(directory.path().join("records/a.md")).unwrap(),
            winner
        );
        let loser = outcomes
            .iter()
            .find_map(|outcome| outcome.as_ref().err())
            .unwrap();
        assert!(
            matches!(
                loser.code.as_str(),
                "stale_state" | "concurrent_modification"
            ),
            "{loser:?}"
        );
    }

    #[test]
    fn first_path_revision_race_preserves_external_bytes_without_a_journal() {
        let (directory, paths, collection) = fixture();
        let preview = preview(
            &collection,
            vec![MdbaseWritePreviewChangeRequest {
                path: "records/a.md".to_string(),
                after: Some("planned\n".to_string()),
                if_revision: Some(mdbase_content_revision("before a\n")),
            }],
        );
        let request = MdbaseWriteApplyRequest {
            preview: &preview,
            verification: verification(),
            idempotency_key: "revision-race",
        };

        let error = apply_with_boundary_hook(
            &paths,
            &collection,
            &request,
            |_| Ok(()),
            |boundary| {
                if boundary == "before_replace" {
                    write(directory.path(), "records/a.md", "external\n");
                }
                Ok(())
            },
        )
        .expect_err("revision race must fail");

        assert_eq!(error.code, "concurrent_modification");
        assert_eq!(error.path.as_deref(), Some("records/a.md"));
        assert_eq!(
            fs::read_to_string(directory.path().join("records/a.md")).expect("external source"),
            "external\n"
        );
        assert!(!journal_path(&paths).exists());
        assert!(list_mdbase_write_outbox(&paths).expect("outbox").is_empty());
    }

    #[test]
    fn concurrent_creator_and_phantom_membership_are_preserved_and_rejected() {
        let (directory, paths, collection) = fixture();
        let create_preview = preview(
            &collection,
            vec![MdbaseWritePreviewChangeRequest {
                path: "records/new.md".to_string(),
                after: Some("planned\n".to_string()),
                if_revision: None,
            }],
        );
        let request = MdbaseWriteApplyRequest {
            preview: &create_preview,
            verification: verification(),
            idempotency_key: "concurrent-create",
        };
        let error = apply_with_boundary_hook(
            &paths,
            &collection,
            &request,
            |_| Ok(()),
            |boundary| {
                if boundary == "before_replace" {
                    write(directory.path(), "records/new.md", "external\n");
                }
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(error.code, "recovery_blocked");
        assert_eq!(
            fs::read_to_string(directory.path().join("records/new.md")).unwrap(),
            "external\n"
        );

        let (directory, paths, collection) = fixture();
        let update_preview = preview(
            &collection,
            vec![MdbaseWritePreviewChangeRequest {
                path: "records/a.md".to_string(),
                after: Some("planned\n".to_string()),
                if_revision: None,
            }],
        );
        write(
            directory.path(),
            "records/phantom.md",
            "duplicate candidate\n",
        );
        let request = MdbaseWriteApplyRequest {
            preview: &update_preview,
            verification: verification(),
            idempotency_key: "phantom",
        };
        let error =
            apply_mdbase_write_transaction(&paths, &collection, &request, |_| Ok(())).unwrap_err();
        assert_eq!(error.code, "stale_state");
        assert_eq!(
            fs::read_to_string(directory.path().join("records/a.md")).unwrap(),
            "before a\n"
        );
        recover_mdbase_write_transaction(&paths, &collection, |_| Ok(()))
            .expect("clear stale staged transaction");
    }

    #[test]
    fn case_only_rename_is_explicit_and_orders_delete_before_create() {
        let (directory, paths, collection) = fixture();
        write(directory.path(), "records/Name.md", "rename me\n");
        let rename_preview = preview(
            &collection,
            vec![
                MdbaseWritePreviewChangeRequest {
                    path: "records/Name.md".to_string(),
                    after: None,
                    if_revision: None,
                },
                MdbaseWritePreviewChangeRequest {
                    path: "records/name.md".to_string(),
                    after: Some("rename me\n".to_string()),
                    if_revision: None,
                },
            ],
        );
        let request = MdbaseWriteApplyRequest {
            preview: &rename_preview,
            verification: verification(),
            idempotency_key: "case-only",
        };
        let mut saw_explicit_rename = false;
        apply_with_boundary_hook(
            &paths,
            &collection,
            &request,
            |_| Ok(()),
            |boundary| {
                if boundary == "journal_prepared" {
                    let journal = load_journal(&paths)?.expect("journal exists");
                    assert_eq!(
                        journal.case_only_renames,
                        [CaseOnlyRename {
                            from: "records/Name.md".to_string(),
                            to: "records/name.md".to_string(),
                        }]
                    );
                    saw_explicit_rename = true;
                }
                Ok(())
            },
        )
        .expect("case-only rename");
        assert!(saw_explicit_rename);
        assert!(!directory_entry_names(directory.path(), "records")
            .iter()
            .any(|name| name == "Name.md"));
        assert!(directory_entry_names(directory.path(), "records")
            .iter()
            .any(|name| name == "name.md"));
        assert_eq!(
            fs::read_to_string(directory.path().join("records/name.md")).unwrap(),
            "rename me\n"
        );
    }

    #[test]
    fn interrupted_case_only_rename_restores_the_original_spelling() {
        let (directory, paths, collection) = fixture();
        write(directory.path(), "records/Name.md", "rename me\n");
        let rename_preview = preview(
            &collection,
            vec![
                MdbaseWritePreviewChangeRequest {
                    path: "records/Name.md".to_string(),
                    after: None,
                    if_revision: None,
                },
                MdbaseWritePreviewChangeRequest {
                    path: "records/name.md".to_string(),
                    after: Some("rename me\n".to_string()),
                    if_revision: None,
                },
            ],
        );
        let request = MdbaseWriteApplyRequest {
            preview: &rename_preview,
            verification: verification(),
            idempotency_key: "case-only-rollback",
        };
        let mut replacements = 0;
        let interrupted = apply_with_boundary_hook(
            &paths,
            &collection,
            &request,
            |_| Ok(()),
            |boundary| {
                if boundary == "after_replace" {
                    replacements += 1;
                    if replacements == 1 {
                        return Err(MdbaseWriteTransactionError::new(
                            "interrupted",
                            "fault injection",
                        ));
                    }
                }
                Ok(())
            },
        );
        assert_eq!(interrupted.unwrap_err().code, "interrupted");

        recover_mdbase_write_transaction(&paths, &collection, |_| Ok(()))
            .expect("roll back case-only rename");
        let names = directory_entry_names(directory.path(), "records");
        assert!(names.iter().any(|name| name == "Name.md"));
        assert!(!names.iter().any(|name| name == "name.md"));
        assert_eq!(
            fs::read_to_string(directory.path().join("records/Name.md")).unwrap(),
            "rename me\n"
        );
    }
}
