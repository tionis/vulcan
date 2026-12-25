//! Rollback journal for multi-file vault rewrites: moves, refactors, and bulk rewrites.
//!
//! Before its first mutation an operation records every step it is about to take (a file
//! move, a file rewrite from known original to known updated contents, or the creation or
//! deletion of a file with known contents) in a durable
//! journal under the operational state directory. A failure part-way through restores the
//! files already changed; a crash leaves the journal behind, and the next scan, move, or
//! refactor rolls it back before doing anything else. Rollback restores a file only while it
//! still holds the bytes this journal wrote, so edits made after an interruption win.
//!
//! The journal is device-local workflow state, never cache data, and it is read back from
//! disk as untrusted input: every path must be a normalized vault-relative path.

use crate::ordinary_write::OrdinaryWriteChange;
use crate::paths::{
    normalize_relative_input_path, secure_create_atomic, secure_read, secure_replace,
    RelativePathOptions,
};
use crate::VaultPaths;
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::fs;
use std::path::{Path, PathBuf};

/// The journal kept the moves-only journal's file name, so a journal left behind by an older
/// Vulcan is still recovered.
const JOURNAL_FILE_NAME: &str = "move-journal.json";
/// A single move and the link rewrites it implies.
const MOVE_JOURNAL_VERSION: u32 = 1;
/// An ordered list of moves and rewrites.
const JOURNAL_VERSION: u32 = 2;

/// One file rewrite: `path` holds `original_contents` before and `updated_contents` after.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournaledRewrite {
    pub path: String,
    pub original_contents: String,
    pub updated_contents: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum JournalStep {
    Move {
        source_path: String,
        destination_path: String,
        /// BLAKE3 hex digest of the source bytes, used to recognise the moved file on rollback.
        source_hash: Option<String>,
    },
    Rewrite {
        path: String,
        original_contents: String,
        updated_contents: String,
    },
    /// A new file; `path` did not exist before.
    Create { path: String, contents: String },
    /// A removed file that held `original_contents`.
    Delete {
        path: String,
        original_contents: String,
    },
}

/// A file moved as a deletion and a creation, because the move also changed its contents.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct RenameHint {
    source_path: String,
    destination_path: String,
}

/// While `applied` is false the journal is rolled back on recovery. A journal whose steps all
/// landed and that moved files is kept with `applied = true` until the rename-aware scan
/// commits, so a crash in between still preserves the moved documents' identity.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct RewriteJournal {
    version: u32,
    #[serde(default)]
    applied: bool,
    steps: Vec<JournalStep>,
    /// Moves recorded as a `Delete` of the source and a `Create` of the destination.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    renames: Vec<RenameHint>,
}

impl RewriteJournal {
    fn renames(&self) -> Vec<(String, String)> {
        self.steps
            .iter()
            .filter_map(|step| match step {
                JournalStep::Move {
                    source_path,
                    destination_path,
                    ..
                } => Some((destination_path.clone(), source_path.clone())),
                JournalStep::Rewrite { .. }
                | JournalStep::Create { .. }
                | JournalStep::Delete { .. } => None,
            })
            .chain(
                self.renames
                    .iter()
                    .map(|hint| (hint.destination_path.clone(), hint.source_path.clone())),
            )
            .collect()
    }
}

/// The version 1 layout, written by moves before the journal covered other rewrites.
#[derive(Debug, Deserialize)]
struct MoveJournalV1 {
    source_path: String,
    destination_path: String,
    #[serde(default)]
    source_hash: Option<String>,
    #[serde(default)]
    applied: bool,
    files: Vec<MoveJournalV1File>,
}

#[derive(Debug, Deserialize)]
struct MoveJournalV1File {
    path: String,
    original_contents: String,
    updated_contents: String,
}

impl From<MoveJournalV1> for RewriteJournal {
    fn from(journal: MoveJournalV1) -> Self {
        let mut steps = vec![JournalStep::Move {
            source_path: journal.source_path,
            destination_path: journal.destination_path,
            source_hash: journal.source_hash,
        }];
        steps.extend(journal.files.into_iter().map(|file| JournalStep::Rewrite {
            path: file.path,
            original_contents: file.original_contents,
            updated_contents: file.updated_contents,
        }));
        Self {
            version: JOURNAL_VERSION,
            applied: journal.applied,
            steps,
            renames: Vec::new(),
        }
    }
}

#[derive(Debug)]
pub enum RewriteJournalError {
    /// A file changed on disk between planning and applying; nothing of this step was written.
    ConcurrentModification(String),
    /// Applying failed; the files already changed were restored.
    RolledBack {
        cause: std::io::Error,
    },
    /// A test kill point stopped the operation as a crash would, leaving the journal behind.
    Interrupted,
    Io(std::io::Error),
}

impl Display for RewriteJournalError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConcurrentModification(path) => write!(
                formatter,
                "{path} changed while the change was being prepared; rerun it"
            ),
            Self::RolledBack { cause } => write!(
                formatter,
                "the change failed and its partial changes were rolled back: {cause}"
            ),
            Self::Interrupted => formatter.write_str("the change was interrupted"),
            Self::Io(error) => write!(formatter, "{error}"),
        }
    }
}

impl Error for RewriteJournalError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::RolledBack { cause } | Self::Io(cause) => Some(cause),
            Self::ConcurrentModification(_) | Self::Interrupted => None,
        }
    }
}

impl From<std::io::Error> for RewriteJournalError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// Outcome of [`recover_interrupted_rewrites`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RewriteRecovery {
    /// No journal was present.
    None,
    /// An interrupted change was rolled back.
    RolledBack,
    /// A change finished its file changes but moved files; the next scan must apply these
    /// rename hints (destination to source) and then clear the journal.
    Applied { renames: Vec<(String, String)> },
}

thread_local! {
    static INTERRUPT_AFTER_STEPS: Cell<Option<usize>> = const { Cell::new(None) };
    /// Whether a live [`RewriteSession`] on this thread owns the journal file. A scan the
    /// session runs between its steps must not mistake that journal for a crashed change.
    static SESSION_OWNS_JOURNAL: Cell<bool> = const { Cell::new(false) };
}

/// Test kill point: the next journaled change on this thread stops after `steps` file steps
/// as if the process had died, leaving its journal and partial changes behind. `None` clears it.
#[doc(hidden)]
pub fn interrupt_after_steps_for_tests(steps: Option<usize>) {
    INTERRUPT_AFTER_STEPS.with(|cell| cell.set(steps));
}

fn take_interrupt(applied_steps: usize) -> bool {
    INTERRUPT_AFTER_STEPS.with(|cell| {
        if cell.get() == Some(applied_steps) {
            cell.set(None);
            true
        } else {
            false
        }
    })
}

fn journal_path(paths: &VaultPaths) -> std::io::Result<PathBuf> {
    Ok(paths.operational_state_dir()?.join(JOURNAL_FILE_NAME))
}

fn write_journal(paths: &VaultPaths, journal: &RewriteJournal) -> std::io::Result<()> {
    validate_journal(journal)?;
    let bytes = serde_json::to_vec(journal).map_err(std::io::Error::other)?;
    crate::durable::replace(
        &journal_path(paths)?,
        &bytes,
        crate::durable::Durability::Full,
    )
}

/// Whether an interrupted change awaits recovery by the next scan.
pub(crate) fn journal_exists(paths: &VaultPaths) -> std::io::Result<bool> {
    journal_path(paths)?.try_exists()
}

/// Whether an interrupted change might need recovery, checked without the vault lock. `false`
/// means no journal existed when checked, so a caller can skip taking the lock to recover;
/// errors count as possibly pending.
#[must_use]
pub fn rewrite_journal_may_be_pending(paths: &VaultPaths) -> bool {
    journal_exists(paths).unwrap_or(true)
}

pub(crate) fn remove_journal(paths: &VaultPaths) -> std::io::Result<()> {
    match fs::remove_file(journal_path(paths)?) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Rejects journal paths that are absolute, escape the vault, or are not already in normalized
/// vault-relative form, and rename hints that do not pair a recorded deletion with a recorded
/// creation.
fn validate_journal(journal: &RewriteJournal) -> std::io::Result<()> {
    for hint in &journal.renames {
        let deleted = journal.steps.iter().any(
            |step| matches!(step, JournalStep::Delete { path, .. } if *path == hint.source_path),
        );
        let created = journal.steps.iter().any(
            |step| matches!(step, JournalStep::Create { path, .. } if *path == hint.destination_path),
        );
        if !deleted || !created {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "rewrite journal renames {:?} to {:?} without deleting and creating them",
                    hint.source_path, hint.destination_path
                ),
            ));
        }
    }
    for step in &journal.steps {
        let paths: &[&String] = match step {
            JournalStep::Move {
                source_path,
                destination_path,
                ..
            } => &[source_path, destination_path],
            JournalStep::Rewrite { path, .. }
            | JournalStep::Create { path, .. }
            | JournalStep::Delete { path, .. } => &[path],
        };
        for path in paths {
            let normalized = normalize_relative_input_path(
                path,
                RelativePathOptions {
                    expected_extension: None,
                    append_extension_if_missing: false,
                },
            )
            .ok();
            if normalized.as_deref() != Some(path.as_str()) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("rewrite journal contains an unsafe vault path: {path:?}"),
                ));
            }
        }
    }
    Ok(())
}

fn read_existing(root: &Path, relative: &str) -> std::io::Result<Option<Vec<u8>>> {
    match secure_read(root, Path::new(relative)) {
        Ok(contents) => Ok(Some(contents)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Undoes the journal's steps, newest first. A file is restored only while it still holds the
/// bytes its step wrote; a step that never ran finds its original bytes and is a no-op. Every
/// access goes through the vault-contained secure path helpers.
fn roll_back(paths: &VaultPaths, journal: &RewriteJournal) -> std::io::Result<()> {
    validate_journal(journal)?;
    let root = paths.vault_root();
    for step in journal.steps.iter().rev() {
        match step {
            JournalStep::Rewrite {
                path,
                original_contents,
                updated_contents,
            } => {
                // A file that cannot be read cannot be proven to hold Vulcan's bytes.
                let current = read_existing(root, path).ok().flatten();
                if current.as_deref() == Some(updated_contents.as_bytes()) {
                    secure_replace(root, Path::new(path), original_contents)?;
                }
            }
            JournalStep::Create { path, contents } => {
                if read_existing(root, path).ok().flatten().as_deref() == Some(contents.as_bytes())
                {
                    fs::remove_file(root.join(path))?;
                }
            }
            JournalStep::Delete {
                path,
                original_contents,
            } => {
                if read_existing(root, path)?.is_none() {
                    secure_create_atomic(root, Path::new(path), original_contents)?;
                }
            }
            JournalStep::Move {
                source_path,
                destination_path,
                source_hash,
            } => {
                let is_original_source = |bytes: &[u8]| {
                    source_hash
                        .as_deref()
                        .is_some_and(|hash| blake3::hash(bytes).to_hex().as_str() == hash)
                };
                match (
                    read_existing(root, source_path)?,
                    read_existing(root, destination_path)?,
                ) {
                    // Move the file back only while it still holds exactly the original source
                    // bytes; a destination edited after the interruption stays where it is.
                    (None, Some(contents)) if is_original_source(&contents) => {
                        secure_create_atomic(root, Path::new(source_path), contents)?;
                        fs::remove_file(root.join(destination_path))?;
                    }
                    // The source was never removed, so the destination is a complete or partial
                    // copy made by this move (it did not exist when the move started).
                    (Some(source), Some(destination)) if source.starts_with(&destination) => {
                        fs::remove_file(root.join(destination_path))?;
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

fn load_journal(paths: &VaultPaths) -> std::io::Result<Option<RewriteJournal>> {
    let path = journal_path(paths)?;
    let contents = match fs::read(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let invalid = |error: serde_json::Error| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("invalid rewrite journal {}: {error}", path.display()),
        )
    };
    let version = serde_json::from_slice::<serde_json::Value>(&contents)
        .map_err(invalid)?
        .get("version")
        .and_then(serde_json::Value::as_u64);
    let journal = match version {
        Some(version) if version == u64::from(MOVE_JOURNAL_VERSION) => {
            serde_json::from_slice::<MoveJournalV1>(&contents)
                .map_err(invalid)?
                .into()
        }
        Some(version) if version == u64::from(JOURNAL_VERSION) => {
            serde_json::from_slice::<RewriteJournal>(&contents).map_err(invalid)?
        }
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "unsupported rewrite journal version {version:?} in {}",
                    path.display()
                ),
            ))
        }
    };
    validate_journal(&journal)?;
    Ok(Some(journal))
}

/// Recovers a change interrupted by a crash, if its journal is still present.
///
/// A change that had not finished its file changes is rolled back. One whose file changes all
/// landed is reported as [`RewriteRecovery::Applied`] and its journal is kept until the
/// caller's scan applies the rename hints. Callers must hold the vault write lock.
pub fn recover_interrupted_rewrites(
    paths: &VaultPaths,
) -> Result<RewriteRecovery, RewriteJournalError> {
    if SESSION_OWNS_JOURNAL.with(Cell::get) {
        return Ok(RewriteRecovery::None);
    }
    let Some(journal) = load_journal(paths)? else {
        return Ok(RewriteRecovery::None);
    };
    if journal.applied {
        return Ok(RewriteRecovery::Applied {
            renames: journal.renames(),
        });
    }
    roll_back(paths, &journal)?;
    remove_journal(paths)?;
    Ok(RewriteRecovery::RolledBack)
}

/// Repairs the vault before a mutation plans against it: rolls back an interrupted change, or
/// finishes the rename-aware scan of an applied one. Callers must hold the vault write lock.
pub fn recover_before_mutation(paths: &VaultPaths) -> Result<(), RewriteJournalError> {
    if let RewriteRecovery::Applied { .. } = recover_interrupted_rewrites(paths)? {
        // The scan applies the journal's rename hints itself and then clears it.
        crate::scan::scan_vault_unlocked_with_renames(paths, &HashMap::new())
            .map_err(|error| RewriteJournalError::Io(std::io::Error::other(error.to_string())))?;
    }
    Ok(())
}

/// Applies `rewrites` as one journaled change, all or nothing, and clears the journal. Each
/// file must still hold its original contents. Does not scan. Callers must hold the vault
/// write lock and have run recovery.
pub fn apply_journaled_rewrites(
    paths: &VaultPaths,
    rewrites: &[JournaledRewrite],
) -> Result<(), RewriteJournalError> {
    let mut session = RewriteSession::begin(paths);
    session.rewrite(rewrites)?;
    session.commit()
}

/// One journaled change built from several steps, such as a run of moves. Steps are recorded
/// before they run, and a failure in any of them, or dropping the session before
/// [`RewriteSession::commit`], rolls back every step taken so far.
pub struct RewriteSession<'a> {
    paths: &'a VaultPaths,
    journal: RewriteJournal,
    applied_steps: usize,
    /// Whether the journal file exists and must be rolled back or cleared.
    published: bool,
}

impl<'a> RewriteSession<'a> {
    #[must_use]
    pub fn begin(paths: &'a VaultPaths) -> Self {
        Self {
            paths,
            journal: RewriteJournal {
                version: JOURNAL_VERSION,
                applied: false,
                steps: Vec::new(),
                renames: Vec::new(),
            },
            applied_steps: 0,
            published: false,
        }
    }

    /// Rewrites files in place. Refuses, before writing, any file that no longer holds its
    /// original contents.
    pub fn rewrite(&mut self, rewrites: &[JournaledRewrite]) -> Result<(), RewriteJournalError> {
        let rewrites = rewrites
            .iter()
            .filter(|rewrite| rewrite.original_contents != rewrite.updated_contents)
            .collect::<Vec<_>>();
        for rewrite in &rewrites {
            let current = read_existing(self.paths.vault_root(), &rewrite.path)?;
            if current.as_deref() != Some(rewrite.original_contents.as_bytes()) {
                return Err(RewriteJournalError::ConcurrentModification(
                    rewrite.path.clone(),
                ));
            }
        }
        self.run(
            rewrites
                .into_iter()
                .map(|rewrite| JournalStep::Rewrite {
                    path: rewrite.path.clone(),
                    original_contents: rewrite.original_contents.clone(),
                    updated_contents: rewrite.updated_contents.clone(),
                })
                .collect(),
        )
    }

    /// Creates, rewrites, and deletes files, in order: a change with no `before` creates its
    /// file, one with no `after` deletes it. Refuses, before writing, any file that no longer
    /// holds its `before` contents, or that exists when it is to be created.
    pub fn change(&mut self, changes: &[OrdinaryWriteChange]) -> Result<(), RewriteJournalError> {
        self.change_with_renames(changes, &BTreeMap::new())
    }

    /// [`RewriteSession::change`] where some changes move a file: `renames` maps each
    /// destination, created by one change, to its source, deleted by another. The rename-aware
    /// scan after [`RewriteSession::commit_pending_rename_scan`] keeps the moved documents'
    /// identity although their contents changed.
    pub fn change_with_renames(
        &mut self,
        changes: &[OrdinaryWriteChange],
        renames: &BTreeMap<String, String>,
    ) -> Result<(), RewriteJournalError> {
        let changes = changes
            .iter()
            .filter(|change| change.before != change.after)
            .collect::<Vec<_>>();
        for change in &changes {
            let current = read_existing(self.paths.vault_root(), &change.path)?;
            if current.as_deref() != change.before.as_deref().map(str::as_bytes) {
                return Err(RewriteJournalError::ConcurrentModification(
                    change.path.clone(),
                ));
            }
        }
        let steps = changes
            .into_iter()
            .map(|change| {
                let path = change.path.clone();
                match (&change.before, &change.after) {
                    (Some(original), Some(updated)) => JournalStep::Rewrite {
                        path,
                        original_contents: original.clone(),
                        updated_contents: updated.clone(),
                    },
                    (None, Some(contents)) => JournalStep::Create {
                        path,
                        contents: contents.clone(),
                    },
                    (Some(original), None) => JournalStep::Delete {
                        path,
                        original_contents: original.clone(),
                    },
                    (None, None) => unreachable!("unchanged changes are filtered out"),
                }
            })
            .collect::<Vec<_>>();
        if steps.is_empty() {
            return Ok(());
        }
        let first_hint = self.journal.renames.len();
        self.journal
            .renames
            .extend(renames.iter().map(|(destination, source)| RenameHint {
                source_path: source.clone(),
                destination_path: destination.clone(),
            }));
        let result = self.run(steps);
        if result.is_err() {
            self.journal.renames.truncate(first_hint);
        }
        result
    }

    /// Moves `source_path` to `destination_path` (which must not exist) and then applies
    /// `rewrites`, which address the moved file by its destination. The caller checks that
    /// every rewritten file, the source included, still holds the contents it planned from.
    pub fn move_file(
        &mut self,
        source_path: &str,
        destination_path: &str,
        rewrites: &[JournaledRewrite],
    ) -> Result<(), RewriteJournalError> {
        let source = secure_read(self.paths.vault_root(), Path::new(source_path))?;
        let mut steps = vec![JournalStep::Move {
            source_path: source_path.to_string(),
            destination_path: destination_path.to_string(),
            source_hash: Some(blake3::hash(&source).to_hex().to_string()),
        }];
        steps.extend(
            rewrites
                .iter()
                .filter(|rewrite| rewrite.original_contents != rewrite.updated_contents)
                .map(|rewrite| JournalStep::Rewrite {
                    path: rewrite.path.clone(),
                    original_contents: rewrite.original_contents.clone(),
                    updated_contents: rewrite.updated_contents.clone(),
                }),
        );
        self.run(steps)
    }

    fn run(&mut self, steps: Vec<JournalStep>) -> Result<(), RewriteJournalError> {
        if steps.is_empty() {
            return Ok(());
        }
        let first = self.journal.steps.len();
        self.journal.steps.extend(steps);
        if let Err(error) = write_journal(self.paths, &self.journal) {
            self.journal.steps.truncate(first);
            return Err(error.into());
        }
        self.set_published(true);
        for index in first..self.journal.steps.len() {
            if let Err(cause) = apply_step(self.paths, &self.journal.steps[index]) {
                self.abort()?;
                return Err(RewriteJournalError::RolledBack { cause });
            }
            self.applied_steps += 1;
            if take_interrupt(self.applied_steps) {
                // Leave everything behind, as a crash would.
                self.set_published(false);
                return Err(RewriteJournalError::Interrupted);
            }
        }
        Ok(())
    }

    fn set_published(&mut self, published: bool) {
        self.published = published;
        SESSION_OWNS_JOURNAL.with(|cell| cell.set(published));
    }

    /// Rolls back every step taken so far and clears the journal.
    pub fn abort(&mut self) -> Result<(), RewriteJournalError> {
        if self.published {
            self.set_published(false);
            roll_back(self.paths, &self.journal)?;
            remove_journal(self.paths)?;
        }
        Ok(())
    }

    /// Whether any recorded step moved a file.
    #[must_use]
    pub fn moved_files(&self) -> bool {
        !self.journal.renames().is_empty()
    }

    /// Finishes the change and clears the journal. Use it when nothing moved or the caller
    /// has already scanned every move with its rename hint.
    pub fn commit(mut self) -> Result<(), RewriteJournalError> {
        if self.published {
            self.set_published(false);
            remove_journal(self.paths)?;
        }
        Ok(())
    }

    /// Finishes a change that moved files but keeps the journal, marked applied, until the
    /// caller's rename-aware scan clears it; a crash before that scan still preserves the
    /// moved documents' identity.
    pub fn commit_pending_rename_scan(mut self) -> Result<(), RewriteJournalError> {
        if self.published {
            self.journal.applied = true;
            write_journal(self.paths, &self.journal)?;
            self.set_published(false);
        }
        Ok(())
    }
}

impl Drop for RewriteSession<'_> {
    fn drop(&mut self) {
        // An early return between steps must not leave a half-applied change in place.
        let _ = self.abort();
    }
}

fn apply_step(paths: &VaultPaths, step: &JournalStep) -> std::io::Result<()> {
    let root = paths.vault_root();
    match step {
        JournalStep::Rewrite {
            path,
            updated_contents,
            ..
        } => secure_replace(root, Path::new(path), updated_contents),
        JournalStep::Create { path, contents } => {
            secure_create_atomic(root, Path::new(path), contents)
        }
        JournalStep::Delete { path, .. } => fs::remove_file(root.join(path)),
        JournalStep::Move {
            source_path,
            destination_path,
            ..
        } => {
            let contents = secure_read(root, Path::new(source_path))?;
            secure_create_atomic(root, Path::new(destination_path), contents)?;
            fs::remove_file(root.join(source_path))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn vault() -> (TempDir, VaultPaths) {
        let temp_dir = TempDir::new().expect("temp dir");
        let root = temp_dir.path().join("vault");
        fs::create_dir_all(root.join(".vulcan")).expect(".vulcan");
        for (name, contents) in [("A.md", "a\n"), ("B.md", "b\n"), ("C.md", "c\n")] {
            fs::write(root.join(name), contents).expect("note");
        }
        let paths = VaultPaths::new(&root);
        (temp_dir, paths)
    }

    fn rewrite(path: &str, before: &str, after: &str) -> JournaledRewrite {
        JournaledRewrite {
            path: path.to_string(),
            original_contents: before.to_string(),
            updated_contents: after.to_string(),
        }
    }

    fn read(paths: &VaultPaths, path: &str) -> String {
        fs::read_to_string(paths.vault_root().join(path)).expect("read")
    }

    fn three_rewrites() -> Vec<JournaledRewrite> {
        vec![
            rewrite("A.md", "a\n", "A\n"),
            rewrite("B.md", "b\n", "B\n"),
            rewrite("C.md", "c\n", "C\n"),
        ]
    }

    #[test]
    fn rewrites_apply_and_clear_the_journal() {
        let (_temp_dir, paths) = vault();
        apply_journaled_rewrites(&paths, &three_rewrites()).expect("apply");
        assert_eq!(read(&paths, "A.md"), "A\n");
        assert_eq!(read(&paths, "C.md"), "C\n");
        assert!(!journal_exists(&paths).expect("exists"));
    }

    #[test]
    fn a_stale_file_refuses_the_whole_batch() {
        let (_temp_dir, paths) = vault();
        fs::write(paths.vault_root().join("C.md"), "edited\n").expect("edit");
        let error = apply_journaled_rewrites(&paths, &three_rewrites()).expect_err("stale");
        assert!(
            matches!(error, RewriteJournalError::ConcurrentModification(ref path) if path == "C.md")
        );
        assert_eq!(read(&paths, "A.md"), "a\n");
        assert!(!journal_exists(&paths).expect("exists"));
    }

    #[test]
    fn a_failing_write_rolls_back_the_files_already_written() {
        let (_temp_dir, paths) = vault();
        // A directory where a note should be: its write fails after A.md landed.
        fs::remove_file(paths.vault_root().join("B.md")).expect("remove");
        fs::create_dir(paths.vault_root().join("B.md")).expect("dir");
        let mut session = RewriteSession::begin(&paths);
        let steps = three_rewrites()
            .into_iter()
            .map(|rewrite| JournalStep::Rewrite {
                path: rewrite.path,
                original_contents: rewrite.original_contents,
                updated_contents: rewrite.updated_contents,
            })
            .collect();
        let error = session.run(steps).expect_err("blocked");
        assert!(
            matches!(error, RewriteJournalError::RolledBack { .. }),
            "{error}"
        );
        assert_eq!(read(&paths, "A.md"), "a\n");
        assert!(!journal_exists(&paths).expect("exists"));
    }

    #[test]
    fn every_kill_point_rolls_back_at_recovery() {
        for kill_after in 1..=3 {
            let (_temp_dir, paths) = vault();
            interrupt_after_steps_for_tests(Some(kill_after));
            let error = apply_journaled_rewrites(&paths, &three_rewrites()).expect_err("killed");
            assert!(matches!(error, RewriteJournalError::Interrupted));
            assert!(
                journal_exists(&paths).expect("exists"),
                "kill point {kill_after}"
            );

            assert_eq!(
                recover_interrupted_rewrites(&paths).expect("recover"),
                RewriteRecovery::RolledBack
            );
            for (path, original) in [("A.md", "a\n"), ("B.md", "b\n"), ("C.md", "c\n")] {
                assert_eq!(read(&paths, path), original, "kill point {kill_after}");
            }
            assert_eq!(
                recover_interrupted_rewrites(&paths).expect("second recovery"),
                RewriteRecovery::None
            );
        }
    }

    #[test]
    fn recovery_keeps_edits_made_after_the_crash() {
        let (_temp_dir, paths) = vault();
        interrupt_after_steps_for_tests(Some(2));
        apply_journaled_rewrites(&paths, &three_rewrites()).expect_err("killed");
        fs::write(paths.vault_root().join("B.md"), "user\n").expect("edit");

        recover_interrupted_rewrites(&paths).expect("recover");

        assert_eq!(read(&paths, "A.md"), "a\n");
        assert_eq!(read(&paths, "B.md"), "user\n");
    }

    #[test]
    fn dropping_a_session_between_steps_rolls_it_back() {
        let (_temp_dir, paths) = vault();
        {
            let mut session = RewriteSession::begin(&paths);
            session
                .move_file("A.md", "Moved.md", &[rewrite("B.md", "b\n", "B\n")])
                .expect("move");
            session
                .rewrite(&[rewrite("B.md", "B\n", "BB\n")])
                .expect("second rewrite of the same file");
        }
        assert_eq!(read(&paths, "A.md"), "a\n");
        assert!(!paths.vault_root().join("Moved.md").exists());
        assert_eq!(read(&paths, "B.md"), "b\n");
        assert!(!journal_exists(&paths).expect("exists"));
    }

    #[test]
    fn an_applied_session_with_moves_reports_its_renames() {
        let (_temp_dir, paths) = vault();
        let mut session = RewriteSession::begin(&paths);
        session.move_file("A.md", "X.md", &[]).expect("first");
        session.move_file("B.md", "Y.md", &[]).expect("second");
        session.commit_pending_rename_scan().expect("commit");
        assert_eq!(
            recover_interrupted_rewrites(&paths).expect("recover"),
            RewriteRecovery::Applied {
                renames: vec![
                    ("X.md".to_string(), "A.md".to_string()),
                    ("Y.md".to_string(), "B.md".to_string()),
                ]
            }
        );
    }

    #[test]
    fn a_version_1_move_journal_is_still_rolled_back() {
        let (_temp_dir, paths) = vault();
        let root = paths.vault_root();
        fs::rename(root.join("A.md"), root.join("New.md")).expect("move");
        fs::write(root.join("B.md"), "B\n").expect("rewrite");
        let journal = serde_json::json!({
            "version": 1,
            "source_path": "A.md",
            "destination_path": "New.md",
            "source_hash": blake3::hash(b"a\n").to_hex().to_string(),
            "applied": false,
            "files": [{"path": "B.md", "original_contents": "b\n", "updated_contents": "B\n"}],
        });
        let path = journal_path(&paths).expect("path");
        fs::create_dir_all(path.parent().expect("parent")).expect("state dir");
        fs::write(path, serde_json::to_vec(&journal).expect("json")).expect("journal");

        assert_eq!(
            recover_interrupted_rewrites(&paths).expect("recover"),
            RewriteRecovery::RolledBack
        );
        assert_eq!(read(&paths, "A.md"), "a\n");
        assert!(!root.join("New.md").exists());
        assert_eq!(read(&paths, "B.md"), "b\n");
    }

    #[test]
    fn recovery_rejects_paths_outside_the_vault() {
        let (temp_dir, paths) = vault();
        let outside = temp_dir.path().join("outside.md");
        fs::write(&outside, "keep me\n").expect("outside");
        let journal = serde_json::json!({
            "version": 2,
            "steps": [{"kind": "rewrite", "path": "../outside.md",
                       "original_contents": "x", "updated_contents": "keep me\n"}],
        });
        let path = journal_path(&paths).expect("path");
        fs::create_dir_all(path.parent().expect("parent")).expect("state dir");
        fs::write(path, serde_json::to_vec(&journal).expect("json")).expect("journal");

        let error = recover_interrupted_rewrites(&paths).expect_err("unsafe");
        assert!(error.to_string().contains("unsafe vault path"), "{error}");
        assert_eq!(fs::read_to_string(&outside).expect("outside"), "keep me\n");
    }

    fn file_changes() -> Vec<OrdinaryWriteChange> {
        let change = |path: &str, before: Option<&str>, after: Option<&str>| OrdinaryWriteChange {
            path: path.to_string(),
            before: before.map(str::to_string),
            after: after.map(str::to_string),
        };
        vec![
            change("New/D.md", None, Some("d\n")),
            change("A.md", Some("a\n"), Some("A\n")),
            change("B.md", Some("b\n"), None),
        ]
    }

    #[test]
    fn creations_and_deletions_apply_and_roll_back_at_every_kill_point() {
        let (_temp_dir, paths) = vault();
        let mut session = RewriteSession::begin(&paths);
        session.change(&file_changes()).expect("apply");
        session.commit().expect("commit");
        assert_eq!(read(&paths, "New/D.md"), "d\n");
        assert_eq!(read(&paths, "A.md"), "A\n");
        assert!(!paths.vault_root().join("B.md").exists());

        for kill_after in 1..=3 {
            let (_temp_dir, paths) = vault();
            interrupt_after_steps_for_tests(Some(kill_after));
            let mut session = RewriteSession::begin(&paths);
            let error = session.change(&file_changes()).expect_err("killed");
            assert!(matches!(error, RewriteJournalError::Interrupted));
            drop(session);
            assert!(journal_exists(&paths).expect("exists"));

            assert_eq!(
                recover_interrupted_rewrites(&paths).expect("recover"),
                RewriteRecovery::RolledBack
            );
            assert!(
                !paths.vault_root().join("New/D.md").exists(),
                "kill point {kill_after}"
            );
            assert_eq!(read(&paths, "A.md"), "a\n", "kill point {kill_after}");
            assert_eq!(read(&paths, "B.md"), "b\n", "kill point {kill_after}");
        }
    }

    #[test]
    fn changes_refuse_stale_files_before_writing() {
        let (_temp_dir, paths) = vault();
        fs::create_dir_all(paths.vault_root().join("New")).expect("dir");
        fs::write(paths.vault_root().join("New/D.md"), "someone else\n").expect("write");
        let error = RewriteSession::begin(&paths)
            .change(&file_changes())
            .expect_err("exists");
        assert!(
            matches!(error, RewriteJournalError::ConcurrentModification(ref path) if path == "New/D.md")
        );
        assert_eq!(read(&paths, "A.md"), "a\n");

        let (_temp_dir, paths) = vault();
        fs::write(paths.vault_root().join("B.md"), "edited\n").expect("write");
        let error = RewriteSession::begin(&paths)
            .change(&file_changes())
            .expect_err("stale");
        assert!(
            matches!(error, RewriteJournalError::ConcurrentModification(ref path) if path == "B.md")
        );
        assert!(!paths.vault_root().join("New/D.md").exists());
        assert!(!journal_exists(&paths).expect("exists"));
    }

    #[test]
    fn rollback_keeps_files_edited_or_recreated_after_a_crash() {
        let (_temp_dir, paths) = vault();
        interrupt_after_steps_for_tests(Some(3));
        let mut session = RewriteSession::begin(&paths);
        session.change(&file_changes()).expect_err("killed");
        drop(session);
        fs::write(paths.vault_root().join("New/D.md"), "user\n").expect("edit");
        fs::write(paths.vault_root().join("B.md"), "recreated\n").expect("recreate");

        recover_interrupted_rewrites(&paths).expect("recover");

        assert_eq!(read(&paths, "New/D.md"), "user\n");
        assert_eq!(read(&paths, "B.md"), "recreated\n");
        assert_eq!(read(&paths, "A.md"), "a\n");
    }

    fn archive_move() -> (Vec<OrdinaryWriteChange>, BTreeMap<String, String>) {
        let changes = vec![
            OrdinaryWriteChange {
                path: "Archive/A.md".to_string(),
                before: None,
                after: Some("archived a\n".to_string()),
            },
            OrdinaryWriteChange {
                path: "A.md".to_string(),
                before: Some("a\n".to_string()),
                after: None,
            },
        ];
        let renames = BTreeMap::from([("Archive/A.md".to_string(), "A.md".to_string())]);
        (changes, renames)
    }

    #[test]
    fn a_rewritten_move_keeps_its_rename_hint_until_the_scan() {
        let (_temp_dir, paths) = vault();
        let (changes, renames) = archive_move();
        let mut session = RewriteSession::begin(&paths);
        session
            .change_with_renames(&changes, &renames)
            .expect("apply");
        assert!(session.moved_files());
        session.commit_pending_rename_scan().expect("commit");

        assert_eq!(read(&paths, "Archive/A.md"), "archived a\n");
        assert!(!paths.vault_root().join("A.md").exists());
        assert_eq!(
            recover_interrupted_rewrites(&paths).expect("recover"),
            RewriteRecovery::Applied {
                renames: vec![("Archive/A.md".to_string(), "A.md".to_string())]
            }
        );
    }

    #[test]
    fn an_interrupted_rewritten_move_rolls_back() {
        for kill_after in 1..=2 {
            let (_temp_dir, paths) = vault();
            let (changes, renames) = archive_move();
            interrupt_after_steps_for_tests(Some(kill_after));
            let mut session = RewriteSession::begin(&paths);
            let error = session
                .change_with_renames(&changes, &renames)
                .expect_err("killed");
            assert!(matches!(error, RewriteJournalError::Interrupted));
            drop(session);

            assert_eq!(
                recover_interrupted_rewrites(&paths).expect("recover"),
                RewriteRecovery::RolledBack
            );
            assert_eq!(read(&paths, "A.md"), "a\n", "kill point {kill_after}");
            assert!(
                !paths.vault_root().join("Archive/A.md").exists(),
                "kill point {kill_after}"
            );
        }
    }

    #[test]
    fn a_rename_hint_must_pair_a_deletion_with_a_creation() {
        let (_temp_dir, paths) = vault();
        let (changes, _) = archive_move();
        let renames = BTreeMap::from([("Archive/A.md".to_string(), "B.md".to_string())]);
        let error = RewriteSession::begin(&paths)
            .change_with_renames(&changes, &renames)
            .expect_err("unpaired hint");
        assert!(error.to_string().contains("without deleting"), "{error}");
        assert_eq!(read(&paths, "A.md"), "a\n");
        assert!(!journal_exists(&paths).expect("exists"));
    }
}
