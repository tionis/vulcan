use crate::graph::resolve_note_reference;
use crate::ordinary_write::{ensure_no_pending_ordinary_write_batch, OrdinaryWriteError};
use crate::parser::{parse_document, RawLink};
use crate::paths::{
    normalize_relative_input_path, secure_create, secure_read, secure_write, RelativePathError,
    RelativePathOptions,
};
use crate::scan::scan_vault_unlocked_with_renames;
use crate::write_lock::acquire_write_lock;
use crate::{
    load_vault_config, GraphQueryError, LinkResolutionMode, LinkStylePreference, ScanError,
    VaultPaths,
};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::fs;
use std::path::{Component, Path, PathBuf};

#[derive(Debug)]
pub enum MoveError {
    DestinationExists(PathBuf),
    Graph(GraphQueryError),
    InvalidDestination(RelativePathError),
    Io(std::io::Error),
    OrdinaryWrite(OrdinaryWriteError),
    MissingLinkSpan {
        path: String,
        byte_offset: usize,
    },
    /// A file changed on disk between planning and applying the move.
    ConcurrentModification(String),
    /// Applying the move failed; the files already changed were restored.
    RolledBack {
        cause: Box<MoveError>,
    },
    Scan(ScanError),
    Sqlite(rusqlite::Error),
}

impl Display for MoveError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DestinationExists(path) => {
                write!(formatter, "destination already exists: {}", path.display())
            }
            Self::Graph(error) => write!(formatter, "{error}"),
            Self::InvalidDestination(error) => {
                write!(formatter, "invalid destination path: {error}")
            }
            Self::Io(error) => write!(formatter, "{error}"),
            Self::OrdinaryWrite(error) => write!(formatter, "{error}"),
            Self::MissingLinkSpan { path, byte_offset } => {
                write!(
                    formatter,
                    "failed to locate cached link at byte offset {byte_offset} in {path}"
                )
            }
            Self::ConcurrentModification(path) => write!(
                formatter,
                "{path} changed while the move was being prepared; rerun the move"
            ),
            Self::RolledBack { cause } => write!(
                formatter,
                "move failed and its partial changes were rolled back: {cause}"
            ),
            Self::Scan(error) => write!(formatter, "{error}"),
            Self::Sqlite(error) => write!(formatter, "{error}"),
        }
    }
}

impl Error for MoveError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Graph(error) => Some(error),
            Self::InvalidDestination(error) => Some(error),
            Self::Io(error) => Some(error),
            Self::OrdinaryWrite(error) => Some(error),
            Self::Scan(error) => Some(error),
            Self::Sqlite(error) => Some(error),
            Self::RolledBack { cause } => Some(cause.as_ref()),
            Self::DestinationExists(_)
            | Self::MissingLinkSpan { .. }
            | Self::ConcurrentModification(_) => None,
        }
    }
}

impl From<GraphQueryError> for MoveError {
    fn from(error: GraphQueryError) -> Self {
        Self::Graph(error)
    }
}

impl From<std::io::Error> for MoveError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<OrdinaryWriteError> for MoveError {
    fn from(error: OrdinaryWriteError) -> Self {
        Self::OrdinaryWrite(error)
    }
}

impl From<rusqlite::Error> for MoveError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<ScanError> for MoveError {
    fn from(error: ScanError) -> Self {
        Self::Scan(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MoveSummary {
    pub dry_run: bool,
    pub source_path: String,
    pub destination_path: String,
    pub rewritten_files: Vec<RewrittenFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RewrittenFile {
    pub path: String,
    pub changes: Vec<LinkChange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkChange {
    pub before: String,
    pub after: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CachedMoveLink {
    source_path: String,
    target_path: String,
    raw_text: String,
    byte_offset: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TextEdit {
    start: usize,
    end: usize,
    replacement: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileRewritePlan {
    original_path: String,
    output_path: String,
    original_contents: String,
    updated_contents: String,
    changes: Vec<LinkChange>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MoveSource {
    id: String,
    path: String,
    extension: String,
}

pub fn move_note(
    paths: &VaultPaths,
    source_identifier: &str,
    destination: &str,
    dry_run: bool,
) -> Result<MoveSummary, MoveError> {
    let _lock = acquire_write_lock(paths)?;
    move_note_unlocked(paths, source_identifier, destination, dry_run)
}

/// Moves a note without acquiring the vault write lock.
///
/// Callers must already hold [`crate::write_lock::WriteLockGuard`] for the full mutation.
pub fn move_note_unlocked(
    paths: &VaultPaths,
    source_identifier: &str,
    destination: &str,
    dry_run: bool,
) -> Result<MoveSummary, MoveError> {
    ensure_no_pending_ordinary_write_batch(paths)?;
    if !dry_run {
        if let MoveRecovery::Applied { .. } = recover_interrupted_move(paths)? {
            scan_vault_unlocked_with_renames(paths, &HashMap::new())?;
        }
    }
    let (mut summary, rewrite_plans) = prepare_note_move(paths, source_identifier, destination)?;
    summary.dry_run = dry_run;
    if dry_run || summary.source_path == summary.destination_path {
        return Ok(summary);
    }
    apply_move(
        paths,
        &summary.source_path,
        &summary.destination_path,
        &rewrite_plans,
    )?;
    scan_vault_unlocked_with_renames(
        paths,
        &HashMap::from([(
            summary.destination_path.clone(),
            summary.source_path.clone(),
        )]),
    )?;
    Ok(summary)
}

fn prepare_note_move(
    paths: &VaultPaths,
    source_identifier: &str,
    destination: &str,
) -> Result<(MoveSummary, Vec<FileRewritePlan>), MoveError> {
    let connection = open_existing_cache(paths)?;
    let source = resolve_move_source(paths, &connection, source_identifier)?;
    let destination_path = normalize_destination_path(destination, &source.extension)?;
    if source.path == destination_path {
        return Ok((
            MoveSummary {
                dry_run: true,
                source_path: source.path,
                destination_path,
                rewritten_files: Vec::new(),
            },
            Vec::new(),
        ));
    }

    let destination_absolute = paths.vault_root().join(&destination_path);
    if destination_absolute.exists() {
        return Err(MoveError::DestinationExists(destination_absolute));
    }

    let config = load_vault_config(paths).config;
    let move_links = load_move_links(&connection, &source.id)?;
    let document_paths = load_document_paths(&connection)?;
    let document_paths_after_move = document_paths
        .into_iter()
        .map(|path| {
            if path == source.path {
                destination_path.clone()
            } else {
                path
            }
        })
        .collect::<Vec<_>>();
    let rewrite_plans = plan_rewrites(
        paths,
        &source.path,
        &destination_path,
        &move_links,
        &document_paths_after_move,
        &config,
        config.link_resolution,
    )?;
    let rewritten_files = rewrite_plans
        .iter()
        .filter(|plan| !plan.changes.is_empty())
        .map(|plan| RewrittenFile {
            path: plan.output_path.clone(),
            changes: plan.changes.clone(),
        })
        .collect::<Vec<_>>();

    Ok((
        MoveSummary {
            dry_run: true,
            source_path: source.path,
            destination_path,
            rewritten_files,
        },
        rewrite_plans,
    ))
}

/// Every file a move of `source_identifier` could write: the source, the
/// destination, and each note with a link to or from the source, read from
/// the link cache without opening any of them. Callers use it to decide how
/// to route a move before paying for the full rewrite plan.
pub fn move_candidate_paths(
    paths: &VaultPaths,
    source_identifier: &str,
    destination: &str,
) -> Result<Vec<String>, MoveError> {
    let connection = open_existing_cache(paths)?;
    let source = resolve_move_source(paths, &connection, source_identifier)?;
    let destination_path = normalize_destination_path(destination, &source.extension)?;
    let mut candidates = load_move_links(&connection, &source.id)?
        .into_iter()
        .map(|link| link.source_path)
        .collect::<BTreeSet<_>>();
    candidates.insert(source.path);
    candidates.insert(destination_path);
    Ok(candidates.into_iter().collect())
}

/// Immutable file preimages for composing a move with a larger ordinary-write
/// batch. Planning does not publish files or mutate the cache.
#[derive(Debug, Clone)]
pub struct OrdinaryNoteMovePlan {
    pub summary: MoveSummary,
    pub changes: Vec<crate::ordinary_write::OrdinaryWriteChange>,
}

pub fn plan_ordinary_note_move(
    paths: &VaultPaths,
    source_identifier: &str,
    destination: &str,
) -> Result<OrdinaryNoteMovePlan, MoveError> {
    use crate::ordinary_write::OrdinaryWriteChange;
    let _lock = acquire_write_lock(paths)?;
    ensure_no_pending_ordinary_write_batch(paths)?;
    let (summary, rewrites) = prepare_note_move(paths, source_identifier, destination)?;
    if summary.source_path == summary.destination_path {
        return Ok(OrdinaryNoteMovePlan {
            summary,
            changes: Vec::new(),
        });
    }
    let source = String::from_utf8(secure_read(
        paths.vault_root(),
        Path::new(&summary.source_path),
    )?)
    .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    if rewrites.iter().any(|rewrite| {
        rewrite.original_path == summary.source_path && rewrite.original_contents != source
    }) {
        return Err(MoveError::ConcurrentModification(summary.source_path));
    }
    let moved = rewrites
        .iter()
        .find(|rewrite| rewrite.original_path == summary.source_path)
        .map_or_else(
            || source.clone(),
            |rewrite| rewrite.updated_contents.clone(),
        );
    let mut changes = vec![
        OrdinaryWriteChange {
            path: summary.source_path.clone(),
            before: Some(source),
            after: None,
        },
        OrdinaryWriteChange {
            path: summary.destination_path.clone(),
            before: None,
            after: Some(moved),
        },
    ];
    changes.extend(
        rewrites
            .into_iter()
            .filter(|rewrite| {
                rewrite.original_path != summary.source_path && !rewrite.changes.is_empty()
            })
            .map(|rewrite| OrdinaryWriteChange {
                path: rewrite.output_path,
                before: Some(rewrite.original_contents),
                after: Some(rewrite.updated_contents),
            }),
    );
    Ok(OrdinaryNoteMovePlan { summary, changes })
}

const MOVE_JOURNAL_FILE_NAME: &str = "move-journal.json";
const MOVE_JOURNAL_VERSION: u32 = 1;

/// Crash-recovery record for one in-flight move, written before the first vault mutation.
///
/// While `applied` is false the move is rolled back on recovery. Once every file change has
/// landed, the journal is rewritten with `applied = true` and kept until the rename-aware scan
/// commits, so a crash in between still preserves the moved document's identity.
#[derive(Debug, Serialize, Deserialize)]
struct MoveJournal {
    version: u32,
    source_path: String,
    destination_path: String,
    /// BLAKE3 hex digest of the source bytes, used to recognise the moved file on rollback.
    #[serde(default)]
    source_hash: Option<String>,
    #[serde(default)]
    applied: bool,
    files: Vec<MoveJournalFile>,
}

/// Outcome of [`recover_interrupted_move`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveRecovery {
    /// No journal was present.
    None,
    /// An interrupted move was rolled back.
    RolledBack,
    /// A move finished its file changes; the next scan must apply this rename hint and then
    /// clear the journal.
    Applied {
        source_path: String,
        destination_path: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct MoveJournalFile {
    /// Where the rewritten contents are written (the destination for the moved note).
    path: String,
    original_contents: String,
    updated_contents: String,
}

fn move_journal_path(paths: &VaultPaths) -> std::io::Result<PathBuf> {
    Ok(paths.operational_state_dir()?.join(MOVE_JOURNAL_FILE_NAME))
}

fn write_move_journal(paths: &VaultPaths, journal: &MoveJournal) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(journal).map_err(std::io::Error::other)?;
    crate::durable::replace(
        &move_journal_path(paths)?,
        &bytes,
        crate::durable::Durability::Full,
    )
}

/// Whether an interrupted move awaits recovery by the next scan.
pub(crate) fn move_journal_exists(paths: &VaultPaths) -> std::io::Result<bool> {
    move_journal_path(paths)?.try_exists()
}

pub(crate) fn remove_move_journal(paths: &VaultPaths) -> std::io::Result<()> {
    match fs::remove_file(move_journal_path(paths)?) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Applies a planned move: verify preconditions, journal, then mutate. Any failure after the
/// first mutation restores the files already changed before returning.
fn apply_move(
    paths: &VaultPaths,
    source_path: &str,
    destination_path: &str,
    plans: &[FileRewritePlan],
) -> Result<(), MoveError> {
    let changed_plans = plans
        .iter()
        .filter(|plan| !plan.changes.is_empty())
        .collect::<Vec<_>>();
    // External editors do not honor Vulcan's write lock, so refuse to overwrite edits made
    // after planning instead of silently discarding them.
    for plan in &changed_plans {
        let current = fs::read_to_string(paths.vault_root().join(&plan.original_path))?;
        if current != plan.original_contents {
            return Err(MoveError::ConcurrentModification(
                plan.original_path.clone(),
            ));
        }
    }
    let source_contents = secure_read(paths.vault_root(), Path::new(source_path))?;
    let mut journal = MoveJournal {
        version: MOVE_JOURNAL_VERSION,
        source_path: source_path.to_string(),
        destination_path: destination_path.to_string(),
        source_hash: Some(blake3::hash(&source_contents).to_hex().to_string()),
        applied: false,
        files: changed_plans
            .iter()
            .map(|plan| MoveJournalFile {
                path: plan.output_path.clone(),
                original_contents: plan.original_contents.clone(),
                updated_contents: plan.updated_contents.clone(),
            })
            .collect(),
    };
    write_move_journal(paths, &journal)?;

    let applied = (|| -> Result<(), MoveError> {
        secure_create(
            paths.vault_root(),
            Path::new(destination_path),
            source_contents,
        )?;
        fs::remove_file(paths.vault_root().join(source_path))?;
        for plan in &changed_plans {
            secure_write(
                paths.vault_root(),
                Path::new(&plan.output_path),
                &plan.updated_contents,
            )?;
        }
        Ok(())
    })();
    if let Err(cause) = applied {
        roll_back_move(paths, &journal)?;
        remove_move_journal(paths)?;
        return Err(MoveError::RolledBack {
            cause: Box::new(cause),
        });
    }
    journal.applied = true;
    write_move_journal(paths, &journal)?;
    Ok(())
}

/// Rejects journal paths that are absolute, escape the vault, or are not already in normalized
/// vault-relative form. The journal is read back from disk, so it is untrusted input.
fn validate_move_journal(journal: &MoveJournal) -> std::io::Result<()> {
    let paths = [&journal.source_path, &journal.destination_path]
        .into_iter()
        .chain(journal.files.iter().map(|file| &file.path));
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
                format!("move journal contains an unsafe vault path: {path:?}"),
            ));
        }
    }
    Ok(())
}

/// Restores a move recorded in the journal. A file is restored only while it still holds
/// either its original or Vulcan's planned contents, so edits made after an interruption win.
/// Every access goes through the vault-contained secure path helpers.
fn roll_back_move(paths: &VaultPaths, journal: &MoveJournal) -> Result<(), MoveError> {
    validate_move_journal(journal)?;
    let root = paths.vault_root();
    let read_existing = |relative: &str| -> std::io::Result<Option<Vec<u8>>> {
        match secure_read(root, Path::new(relative)) {
            Ok(contents) => Ok(Some(contents)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    };
    for file in &journal.files {
        // A file that cannot be read cannot be proven to hold Vulcan's bytes; leave it alone.
        let current = read_existing(&file.path).ok().flatten();
        if current.as_deref() == Some(file.updated_contents.as_bytes()) {
            secure_write(root, Path::new(&file.path), &file.original_contents)?;
        }
    }
    let is_original_source = |bytes: &[u8]| {
        journal
            .source_hash
            .as_deref()
            .is_some_and(|hash| blake3::hash(bytes).to_hex().as_str() == hash)
    };
    let source = read_existing(&journal.source_path)?;
    let destination = read_existing(&journal.destination_path)?;
    match (source, destination) {
        // Move the file back only while it still holds exactly the original source bytes; a
        // destination edited after the interruption stays where it is.
        (None, Some(contents)) if is_original_source(&contents) => {
            secure_create(root, Path::new(&journal.source_path), contents)?;
            fs::remove_file(root.join(&journal.destination_path))?;
        }
        // The source was never removed, so the destination is a complete or partial copy made
        // by this move (it did not exist when the move started).
        (Some(source), Some(destination)) if source.starts_with(&destination) => {
            fs::remove_file(root.join(&journal.destination_path))?;
        }
        _ => {}
    }
    Ok(())
}

/// Recovers a move interrupted by a crash, if its journal is still present.
///
/// A move that had not finished its file changes is rolled back. A move whose file changes all
/// landed is reported as [`MoveRecovery::Applied`] and its journal is kept until the caller's
/// scan applies the rename hint. Callers must hold the vault write lock.
pub fn recover_interrupted_move(paths: &VaultPaths) -> Result<MoveRecovery, MoveError> {
    let path = move_journal_path(paths)?;
    let contents = match fs::read(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(MoveRecovery::None)
        }
        Err(error) => return Err(error.into()),
    };
    let journal: MoveJournal = serde_json::from_slice(&contents).map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("invalid move journal {}: {error}", path.display()),
        )
    })?;
    if journal.version != MOVE_JOURNAL_VERSION {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "unsupported move journal version {} in {}",
                journal.version,
                path.display()
            ),
        )
        .into());
    }
    if journal.applied {
        validate_move_journal(&journal)?;
        return Ok(MoveRecovery::Applied {
            source_path: journal.source_path,
            destination_path: journal.destination_path,
        });
    }
    roll_back_move(paths, &journal)?;
    remove_move_journal(paths)?;
    Ok(MoveRecovery::RolledBack)
}

fn open_existing_cache(paths: &VaultPaths) -> Result<Connection, MoveError> {
    if !paths.cache_db().exists() {
        return Err(MoveError::Graph(GraphQueryError::CacheMissing));
    }

    Ok(crate::open_cache_connection(paths)?)
}

fn resolve_move_source(
    paths: &VaultPaths,
    connection: &Connection,
    source_identifier: &str,
) -> Result<MoveSource, MoveError> {
    if let Ok(source_path) = normalize_relative_input_path(
        source_identifier,
        RelativePathOptions {
            expected_extension: None,
            append_extension_if_missing: false,
        },
    ) {
        let cached = connection.query_row(
            "
            SELECT id, path, extension
            FROM documents
            WHERE path = ?1
            ",
            params![source_path],
            |row| {
                Ok(MoveSource {
                    id: row.get(0)?,
                    path: row.get(1)?,
                    extension: row.get(2)?,
                })
            },
        );
        match cached {
            Ok(source) => return Ok(source),
            Err(rusqlite::Error::QueryReturnedNoRows) => {}
            Err(error) => return Err(MoveError::Sqlite(error)),
        }
    }

    let resolved = resolve_note_reference(paths, source_identifier)?;
    Ok(MoveSource {
        id: resolved.id,
        path: resolved.path,
        extension: "md".to_string(),
    })
}

fn normalize_destination_path(
    destination: &str,
    source_extension: &str,
) -> Result<String, MoveError> {
    let mut normalized = normalize_relative_input_path(
        destination,
        RelativePathOptions {
            expected_extension: None,
            append_extension_if_missing: false,
        },
    )
    .map_err(MoveError::InvalidDestination)?;

    if Path::new(&normalized).extension().is_none() && source_extension != "md" {
        normalized.push('.');
        normalized.push_str(source_extension);
    }

    if source_extension == "md" {
        normalize_relative_input_path(
            &normalized,
            RelativePathOptions {
                expected_extension: Some("md"),
                append_extension_if_missing: true,
            },
        )
        .map_err(MoveError::InvalidDestination)
    } else {
        Ok(normalized)
    }
}

fn load_move_links(
    connection: &Connection,
    document_id: &str,
) -> Result<Vec<CachedMoveLink>, MoveError> {
    let mut statement = connection.prepare(
        "
        SELECT source.path, target.path, links.raw_text, links.byte_offset
        FROM links
        JOIN documents AS source ON source.id = links.source_document_id
        JOIN documents AS target ON target.id = links.resolved_target_id
        WHERE links.resolved_target_id = ?1 OR links.source_document_id = ?1
        ORDER BY source.path, links.byte_offset
        ",
    )?;
    let rows = statement.query_map(params![document_id], |row| {
        Ok(CachedMoveLink {
            source_path: row.get(0)?,
            target_path: row.get(1)?,
            raw_text: row.get(2)?,
            byte_offset: row.get(3)?,
        })
    })?;

    rows.collect::<Result<Vec<_>, _>>().map_err(MoveError::from)
}

fn load_document_paths(connection: &Connection) -> Result<Vec<String>, MoveError> {
    let mut statement = connection.prepare("SELECT path FROM documents ORDER BY path")?;
    let rows = statement.query_map([], |row| row.get(0))?;

    rows.collect::<Result<Vec<_>, _>>().map_err(MoveError::from)
}

fn plan_rewrites(
    paths: &VaultPaths,
    source_path: &str,
    destination_path: &str,
    move_links: &[CachedMoveLink],
    document_paths_after_move: &[String],
    config: &crate::VaultConfig,
    resolution_mode: LinkResolutionMode,
) -> Result<Vec<FileRewritePlan>, MoveError> {
    let mut links_by_file = BTreeMap::<String, Vec<CachedMoveLink>>::new();
    for move_link in move_links {
        links_by_file
            .entry(move_link.source_path.clone())
            .or_default()
            .push(move_link.clone());
    }

    let mut plans = Vec::new();
    for (original_path, links) in links_by_file {
        let source_contents =
            crate::paths::secure_read_to_string(paths.vault_root(), Path::new(&original_path))?;
        if is_canvas_path(&original_path) {
            plans.push(plan_canvas_rewrite(
                &CanvasMove {
                    source_path,
                    destination_path,
                    document_paths_after_move,
                    config,
                    resolution_mode,
                },
                &original_path,
                &links,
                source_contents,
            ));
            continue;
        }
        let parsed = parse_document(&source_contents, config);
        let output_path = if original_path == source_path {
            destination_path.to_string()
        } else {
            original_path.clone()
        };
        let mut edits = Vec::new();
        let mut changes = Vec::new();

        for move_link in links {
            let raw_link = parsed
                .links
                .iter()
                .find(|link| {
                    link.byte_offset == move_link.byte_offset && link.raw_text == move_link.raw_text
                })
                .ok_or_else(|| MoveError::MissingLinkSpan {
                    path: original_path.clone(),
                    byte_offset: move_link.byte_offset,
                })?;
            let target_path = if move_link.target_path == source_path {
                destination_path
            } else {
                &move_link.target_path
            };
            let link_resolution_mode =
                if raw_link
                    .target_path_candidate
                    .as_deref()
                    .is_some_and(|authored| {
                        keeps_vault_path(
                            resolution_mode,
                            authored,
                            &original_path,
                            &move_link.target_path,
                        )
                    })
                {
                    LinkResolutionMode::Absolute
                } else {
                    resolution_mode
                };
            let replacement = rewrite_link(
                raw_link,
                &output_path,
                target_path,
                document_paths_after_move,
                link_resolution_mode,
                config.link_style,
            );
            if replacement != raw_link.raw_text {
                edits.push(TextEdit {
                    start: raw_link.byte_offset,
                    end: raw_link.byte_offset + raw_link.raw_text.len(),
                    replacement: replacement.clone(),
                });
                changes.push(LinkChange {
                    before: raw_link.raw_text.clone(),
                    after: replacement,
                });
            }
        }

        let updated_contents = apply_edits(&source_contents, &edits);
        plans.push(FileRewritePlan {
            original_path,
            output_path,
            original_contents: source_contents,
            updated_contents,
            changes,
        });
    }

    Ok(plans)
}

fn is_canvas_path(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("canvas"))
}

/// A move as a canvas rewrite sees it.
struct CanvasMove<'a> {
    source_path: &'a str,
    destination_path: &'a str,
    document_paths_after_move: &'a [String],
    config: &'a crate::VaultConfig,
    resolution_mode: LinkResolutionMode,
}

/// A canvas names files by vault path, so only references to the moved
/// file change, wherever the canvas itself lives: their `file` (or group
/// `background`) becomes the destination, keeping the rest of the JSON.
/// Links written in text nodes are rewritten as a note's are (relative ones
/// follow a moved canvas too), inside the node's JSON string, so the rest of
/// the file stays byte for byte.
fn plan_canvas_rewrite(
    canvas_move: &CanvasMove<'_>,
    canvas_path: &str,
    links: &[CachedMoveLink],
    source_contents: String,
) -> FileRewritePlan {
    let CanvasMove {
        source_path,
        destination_path,
        ..
    } = *canvas_move;
    let output_path = if canvas_path == source_path {
        destination_path.to_string()
    } else {
        canvas_path.to_string()
    };
    let mut changes = Vec::new();
    let (edits, text_changes) = canvas_text_link_edits(
        canvas_move,
        canvas_path,
        &output_path,
        links,
        &source_contents,
    );
    changes.extend(text_changes);
    let mut updated_contents = apply_edits(&source_contents, &edits);
    if links.iter().any(|link| link.target_path == source_path) {
        let (rewritten, count) =
            crate::canvas::rewrite_file_paths(&updated_contents, source_path, destination_path);
        updated_contents = rewritten;
        changes.extend((0..count).map(|_| LinkChange {
            before: source_path.to_string(),
            after: destination_path.to_string(),
        }));
    }
    FileRewritePlan {
        original_path: canvas_path.to_string(),
        output_path,
        original_contents: source_contents,
        updated_contents,
        changes,
    }
}

/// Edits to the links in a canvas's text nodes that the move affects, as
/// JSON-escaped replacements of the link's bytes in the canvas source.
fn canvas_text_link_edits(
    canvas_move: &CanvasMove<'_>,
    canvas_path: &str,
    output_path: &str,
    links: &[CachedMoveLink],
    source_contents: &str,
) -> (Vec<TextEdit>, Vec<LinkChange>) {
    let mut edits = Vec::new();
    let mut changes = Vec::new();
    let Ok(canvas) = crate::canvas::parse_canvas(source_contents) else {
        return (edits, changes);
    };
    let text_links = crate::canvas::text_links(source_contents, &canvas, canvas_move.config);
    for move_link in links {
        let Some(text_link) = text_links.iter().find(|text_link| {
            text_link.link.byte_offset == move_link.byte_offset
                && text_link.link.raw_text == move_link.raw_text
        }) else {
            // A file node or background, rewritten as a vault path.
            continue;
        };
        let raw_link = &text_link.link;
        let target_path = if move_link.target_path == canvas_move.source_path {
            canvas_move.destination_path
        } else {
            &move_link.target_path
        };
        let link_resolution_mode =
            if raw_link
                .target_path_candidate
                .as_deref()
                .is_some_and(|authored| {
                    keeps_vault_path(
                        canvas_move.resolution_mode,
                        authored,
                        canvas_path,
                        &move_link.target_path,
                    )
                })
            {
                LinkResolutionMode::Absolute
            } else {
                canvas_move.resolution_mode
            };
        let replacement = rewrite_link(
            raw_link,
            output_path,
            target_path,
            canvas_move.document_paths_after_move,
            link_resolution_mode,
            canvas_move.config.link_style,
        );
        if replacement == raw_link.raw_text {
            continue;
        }
        let escaped = serde_json::to_string(&replacement).unwrap_or_default();
        edits.push(TextEdit {
            start: raw_link.byte_offset,
            end: crate::canvas::literal_source_offset(
                source_contents,
                &text_link.literal,
                text_link.text_offset + raw_link.raw_text.len(),
            ),
            replacement: escaped[1..escaped.len().saturating_sub(1)].to_string(),
        });
        changes.push(LinkChange {
            before: raw_link.raw_text.clone(),
            after: replacement,
        });
    }
    (edits, changes)
}

fn rewrite_link(
    link: &RawLink,
    source_path: &str,
    destination_path: &str,
    document_paths_after_move: &[String],
    resolution_mode: LinkResolutionMode,
    preferred_style: LinkStylePreference,
) -> String {
    if link.target_path_candidate.is_none() {
        return link.raw_text.clone();
    }
    rewrite_link_destination(
        link,
        source_path,
        Some(destination_path),
        link.target_heading.as_deref(),
        link.target_block.as_deref(),
        document_paths_after_move,
        resolution_mode,
        existing_link_style(link).unwrap_or(preferred_style),
    )
}

/// The style `link` is written in. A rewrite keeps it: the configured
/// preference only applies to links Vulcan writes new, so a moved target
/// never turns a wikilink that a plugin expects (such as a `TaskNotes`
/// `blockedBy` entry) into a Markdown link, or the other way round.
fn existing_link_style(link: &RawLink) -> Option<LinkStylePreference> {
    let text = link.raw_text.strip_prefix('!').unwrap_or(&link.raw_text);
    if text.starts_with("[[") {
        Some(LinkStylePreference::Wikilink)
    } else if text.starts_with('[') {
        Some(LinkStylePreference::Markdown)
    } else {
        None
    }
}

/// `link` rewritten in the other style: a wikilink as a Markdown link and a
/// Markdown link as a wikilink, pointing at `target_path` with the vault's
/// path style and keeping its heading, block, and display text. Embeds are
/// not converted and return `None`.
#[must_use]
pub fn convert_link_style(
    link: &RawLink,
    source_path: &str,
    target_path: &str,
    document_paths: &[String],
    resolution_mode: LinkResolutionMode,
) -> Option<String> {
    if link.raw_text.starts_with('!') || matches!(link.link_kind, crate::LinkKind::External) {
        return None;
    }
    let to_markdown = link.raw_text.starts_with("[[");
    let mut plain = link.clone();
    plain.display_text = None;
    let preferred = if to_markdown {
        LinkStylePreference::Markdown
    } else {
        LinkStylePreference::Wikilink
    };
    let converted = rewrite_link_destination(
        &plain,
        source_path,
        Some(target_path),
        link.target_heading.as_deref(),
        link.target_block.as_deref(),
        document_paths,
        resolution_mode,
        preferred,
    );
    // Wikilinks name notes without their `.md` extension.
    let converted = if to_markdown {
        converted
    } else {
        let inner = converted.trim_start_matches("[[").trim_end_matches("]]");
        let (path, fragment) = inner
            .find('#')
            .map_or((inner, ""), |at| (&inner[..at], &inner[at..]));
        let path = path
            .strip_suffix(".md")
            .or_else(|| path.strip_suffix(".MD"))
            .unwrap_or(path);
        format!("[[{path}{fragment}]]")
    };
    let label = link
        .display_text
        .as_deref()
        .filter(|label| !label.is_empty());
    Some(match (to_markdown, label) {
        (true, Some(label)) => {
            let destination = converted.find("](").map_or("", |at| &converted[at..]);
            format!("[{label}{destination}")
        }
        (false, Some(label)) => {
            let target = converted.trim_start_matches("[[").trim_end_matches("]]");
            let name = target.rsplit('/').next().unwrap_or(target);
            if label == name || label == target {
                converted
            } else {
                format!("[[{target}|{label}]]")
            }
        }
        (_, None) => converted,
    })
}

/// Rewrites one parsed link to a resolved destination while preserving its authored form.
///
/// `destination_path` is vault-relative. Pass `None` for a fragment that remains local to
/// `source_path`. Callers may replace or remove the original heading/block suffix, which is
/// useful when a heading is materialized as the root of a new note.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn rewrite_link_destination(
    link: &RawLink,
    source_path: &str,
    destination_path: Option<&str>,
    target_heading: Option<&str>,
    target_block: Option<&str>,
    document_paths: &[String],
    resolution_mode: LinkResolutionMode,
    preferred_style: LinkStylePreference,
) -> String {
    let original_target = link.target_path_candidate.as_deref().unwrap_or("");
    let target_style = destination_path.map_or(TargetPathStyle::NoteWithoutExtension, |path| {
        target_path_style(path, original_target)
    });
    let rewritten_target =
        destination_path.map_or_else(String::new, |destination_path| match resolution_mode {
            LinkResolutionMode::Absolute => format_target_path(destination_path, target_style),
            LinkResolutionMode::Relative => {
                let relative = relative_path_from_source(source_path, destination_path);
                format_target_path(&relative, target_style)
            }
            LinkResolutionMode::Shortest => {
                shortest_unique_path(destination_path, document_paths, target_style)
            }
        });
    let suffix = if let Some(heading) = target_heading {
        format!("#{heading}")
    } else if let Some(block) = target_block {
        format!("#^{block}")
    } else {
        String::new()
    };
    let target = format!("{rewritten_target}{suffix}");
    let is_embed = link.raw_text.starts_with("![[") || link.raw_text.starts_with("![");
    let has_explicit_display = link.display_text.is_some();

    if is_embed || has_explicit_display {
        // An alias is kept byte for byte: the parsed display text drops
        // formatting such as `**bold**`, and a table's `\|` delimiter must
        // stay escaped.
        let wikilink_alias = || {
            raw_wikilink_alias(&link.raw_text)
                .map(|(delimiter, alias)| format!("{delimiter}{alias}"))
                .or_else(|| {
                    link.display_text
                        .as_deref()
                        .map(|display_text| format!("|{display_text}"))
                })
                .unwrap_or_default()
        };
        return if link.raw_text.starts_with("![[") {
            format!("![[{target}{}]]", wikilink_alias())
        } else if link.raw_text.starts_with("[[") {
            format!("[[{target}{}]]", wikilink_alias())
        } else if link.raw_text.starts_with("![") {
            let label = link
                .display_text
                .clone()
                .unwrap_or_else(|| extract_markdown_label(&link.raw_text));
            let markdown_target = if original_target.is_empty() {
                markdown_rewrite_target(destination_path, &rewritten_target, &suffix, target_style)
            } else {
                target.clone()
            };
            format!(
                "![{label}]({})",
                safe_markdown_destination(&markdown_target)
            )
        } else if link.raw_text.starts_with('[') {
            let label = link
                .display_text
                .clone()
                .unwrap_or_else(|| extract_markdown_label(&link.raw_text));
            let markdown_target = if original_target.is_empty() {
                markdown_rewrite_target(destination_path, &rewritten_target, &suffix, target_style)
            } else {
                target.clone()
            };
            format!("[{label}]({})", safe_markdown_destination(&markdown_target))
        } else {
            link.raw_text.clone()
        };
    }

    match preferred_style {
        LinkStylePreference::Wikilink => format!("[[{target}]]"),
        LinkStylePreference::Markdown => {
            let markdown_target =
                markdown_rewrite_target(destination_path, &rewritten_target, &suffix, target_style);
            format!(
                "[{}]({})",
                default_markdown_label(
                    link,
                    if original_target.is_empty() {
                        destination_path.unwrap_or("")
                    } else {
                        original_target
                    }
                ),
                safe_markdown_destination(&markdown_target)
            )
        }
    }
}

fn markdown_rewrite_target(
    destination_path: Option<&str>,
    rewritten_target: &str,
    suffix: &str,
    target_style: TargetPathStyle,
) -> String {
    if destination_path.is_none() {
        suffix.to_string()
    } else {
        markdown_target_path(rewritten_target, suffix, target_style)
    }
}

fn safe_markdown_destination(target: &str) -> String {
    let escaped = target
        .replace('<', "%3C")
        .replace('>', "%3E")
        .replace('\n', "%0A")
        .replace('\r', "%0D")
        .replace('\t', "%09");
    if escaped
        .chars()
        .any(|character| character.is_whitespace() || matches!(character, '(' | ')'))
    {
        format!("<{escaped}>")
    } else {
        escaped
    }
}

/// The alias of a wikilink as written, with its delimiter (`|`, or `\|`
/// inside a table).
fn raw_wikilink_alias(raw_text: &str) -> Option<(&'static str, &str)> {
    let inner = raw_text
        .strip_prefix('!')
        .unwrap_or(raw_text)
        .strip_prefix("[[")?
        .strip_suffix("]]")?;
    let at = inner.find('|')?;
    let delimiter = if inner[..at].ends_with('\\') {
        "\\|"
    } else {
        "|"
    };
    Some((delimiter, &inner[at + 1..]))
}

/// In a vault set to relative links, a link written as a full vault path
/// (and not merely relative from a note at the vault root) stays a vault
/// path when its target moves, instead of becoming `../../..`. Shortest and
/// absolute vaults already rewrite to the style they configure.
fn keeps_vault_path(
    configured: LinkResolutionMode,
    authored_target: &str,
    link_source_path: &str,
    resolved_path: &str,
) -> bool {
    if configured != LinkResolutionMode::Relative {
        return false;
    }
    let authored = authored_target.trim();
    if authored.starts_with("./") || authored.starts_with("../") || !authored.contains('/') {
        return false;
    }
    let without_extension = |path: &str| {
        path.strip_suffix(".md")
            .or_else(|| path.strip_suffix(".MD"))
            .unwrap_or(path)
            .trim_start_matches('/')
            .to_string()
    };
    let authored = without_extension(authored);
    authored == without_extension(resolved_path)
        && authored
            != without_extension(&relative_path_from_source(link_source_path, resolved_path))
}

fn extract_markdown_label(raw_text: &str) -> String {
    let start = if raw_text.starts_with("![") { 2 } else { 1 };
    raw_text[start..]
        .split("](")
        .next()
        .unwrap_or_default()
        .to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetPathStyle {
    NoteWithMarkdownExtension,
    NoteWithoutExtension,
    Attachment,
}

fn target_path_style(destination_path: &str, original_target: &str) -> TargetPathStyle {
    if !Path::new(destination_path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
    {
        TargetPathStyle::Attachment
    } else if Path::new(original_target)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
    {
        TargetPathStyle::NoteWithMarkdownExtension
    } else {
        TargetPathStyle::NoteWithoutExtension
    }
}

fn format_target_path(path: &str, style: TargetPathStyle) -> String {
    match style {
        TargetPathStyle::Attachment => path.to_string(),
        TargetPathStyle::NoteWithMarkdownExtension => {
            if Path::new(path)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
            {
                path.to_string()
            } else {
                format!("{path}.md")
            }
        }
        TargetPathStyle::NoteWithoutExtension => {
            path.strip_suffix(".md").unwrap_or(path).to_string()
        }
    }
}

fn markdown_target_path(rewritten_target: &str, suffix: &str, style: TargetPathStyle) -> String {
    match style {
        TargetPathStyle::Attachment | TargetPathStyle::NoteWithMarkdownExtension => {
            format!("{rewritten_target}{suffix}")
        }
        TargetPathStyle::NoteWithoutExtension => format!("{rewritten_target}.md{suffix}"),
    }
}

fn default_markdown_label(link: &RawLink, original_target: &str) -> String {
    let base = Path::new(original_target)
        .file_stem()
        .or_else(|| Path::new(original_target).file_name())
        .and_then(|value| value.to_str())
        .unwrap_or(original_target)
        .to_string();
    if let Some(heading) = link.target_heading.as_deref() {
        format!("{base} > {heading}")
    } else if let Some(block) = link.target_block.as_deref() {
        format!("{base} > ^{block}")
    } else {
        base
    }
}

#[must_use]
pub fn relative_path_from_source(source_path: &str, destination_path: &str) -> String {
    let source_dir = Path::new(source_path)
        .parent()
        .unwrap_or_else(|| Path::new(""));
    let source_parts = source_dir
        .components()
        .filter_map(component_to_string)
        .collect::<Vec<_>>();
    let destination_parts = Path::new(destination_path)
        .components()
        .filter_map(component_to_string)
        .collect::<Vec<_>>();
    let shared = source_parts
        .iter()
        .zip(destination_parts.iter())
        .take_while(|(left, right)| left == right)
        .count();
    let mut parts = Vec::new();
    for _ in 0..(source_parts.len() - shared) {
        parts.push("..".to_string());
    }
    parts.extend(destination_parts.into_iter().skip(shared));
    parts.join("/")
}

fn component_to_string(component: Component<'_>) -> Option<String> {
    match component {
        Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
        Component::CurDir | Component::ParentDir | Component::Prefix(_) | Component::RootDir => {
            None
        }
    }
}

fn shortest_unique_path(
    destination_path: &str,
    document_paths: &[String],
    style: TargetPathStyle,
) -> String {
    let destination = destination_identity(destination_path, style);
    let destination_parts = destination.split('/').collect::<Vec<_>>();
    for suffix_len in 1..=destination_parts.len() {
        let candidate_parts = &destination_parts[destination_parts.len() - suffix_len..];
        let matches = document_paths
            .iter()
            .filter(|path| path_suffix_matches(path, candidate_parts, style))
            .count();
        if matches == 1 {
            return format_target_path(&candidate_parts.join("/"), style);
        }
    }

    format_target_path(destination_path, style)
}

fn destination_identity(path: &str, style: TargetPathStyle) -> &str {
    match style {
        TargetPathStyle::Attachment | TargetPathStyle::NoteWithMarkdownExtension => path,
        TargetPathStyle::NoteWithoutExtension => strip_markdown_extension(path),
    }
}

fn strip_markdown_extension(path: &str) -> &str {
    path.strip_suffix(".md").unwrap_or(path)
}

fn path_suffix_matches(path: &str, candidate_parts: &[&str], style: TargetPathStyle) -> bool {
    let identity = destination_identity(path, style);
    let path_parts = identity.split('/').collect::<Vec<_>>();
    path_parts.ends_with(candidate_parts)
}

fn apply_edits(source: &str, edits: &[TextEdit]) -> String {
    let mut updated = source.to_string();
    let mut sorted = edits.to_vec();
    sorted.sort_by_key(|edit| std::cmp::Reverse(edit.start));
    for edit in sorted {
        updated.replace_range(edit.start..edit.end, &edit.replacement);
    }
    updated
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{doctor_vault, scan_vault, ScanMode};
    use serde::Serialize;
    use std::path::Path;
    use std::sync::{Arc, Barrier};
    use std::thread;
    use tempfile::TempDir;

    #[test]
    fn moving_a_file_a_canvas_names_rewrites_the_canvas_reference() {
        let temporary = TempDir::new().expect("temporary vault");
        let vault_root = temporary.path().join("vault");
        copy_fixture_vault("canvas", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan");
        let before = fs::read_to_string(vault_root.join("Boards/Plan.canvas")).unwrap();

        let preview =
            move_note(&paths, "Projects/Alpha.md", "Archive/Alpha.md", true).expect("preview");
        assert_eq!(
            preview.rewritten_files,
            vec![RewrittenFile {
                path: "Boards/Plan.canvas".to_string(),
                changes: vec![LinkChange {
                    before: "Projects/Alpha.md".to_string(),
                    after: "Archive/Alpha.md".to_string(),
                }],
            }]
        );
        move_note(&paths, "Projects/Alpha.md", "Archive/Alpha.md", false).expect("move");
        let after = fs::read_to_string(vault_root.join("Boards/Plan.canvas")).unwrap();
        assert_eq!(
            after,
            before.replace(
                "\"file\":\"Projects/Alpha.md\"",
                "\"file\":\"Archive/Alpha.md\""
            )
        );
        let backlinks = crate::query_backlinks(&paths, "Archive/Alpha").expect("backlinks");
        assert_eq!(backlinks.backlinks[0].source_path, "Boards/Plan.canvas");

        // Group backgrounds follow too, and a moved canvas keeps its
        // vault paths while links to it are rewritten.
        move_note(&paths, "Assets/backdrop.png", "Assets/bg.png", false).expect("move image");
        assert!(fs::read_to_string(vault_root.join("Boards/Plan.canvas"))
            .unwrap()
            .contains("\"background\":\"Assets/bg.png\""));
        let canvas = fs::read_to_string(vault_root.join("Boards/Plan.canvas")).unwrap();
        move_note(&paths, "Boards/Plan.canvas", "Old/Plan.canvas", false).expect("move canvas");
        assert_eq!(
            fs::read_to_string(vault_root.join("Old/Plan.canvas")).unwrap(),
            canvas
        );
        let report = crate::doctor_vault(&paths).expect("doctor");
        assert_eq!(report.summary.unresolved_links, 0);
        assert_eq!(report.summary.broken_canvas_refs, 1);
    }

    #[test]
    fn moves_rewrite_links_in_canvas_text_nodes_inside_their_json_string() {
        let temporary = TempDir::new().expect("temporary vault");
        let vault_root = temporary.path().join("vault");
        copy_fixture_vault("canvas", &vault_root);
        let source = concat!(
            "{\"nodes\":[\n",
            "{\"id\":\"t\",\"type\":\"text\",\"text\":\"\\u00e9 [beta](../Projects/Beta.md)\\n",
            "and [[Projects/Alpha|\\\"A\\\"]]\",\"x\":0,\"y\":0,\"width\":1,\"height\":1}\n",
            "],\"edges\":[]}\n"
        );
        fs::write(vault_root.join("Boards/Links.canvas"), source).unwrap();
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan");

        let preview =
            move_note(&paths, "Projects/Alpha.md", "Archive/Alpha.md", true).expect("preview");
        let links_changes = preview
            .rewritten_files
            .iter()
            .find(|file| file.path == "Boards/Links.canvas")
            .expect("text node links are rewritten");
        assert_eq!(
            links_changes.changes,
            vec![LinkChange {
                before: "[[Projects/Alpha|\"A\"]]".to_string(),
                after: "[[Alpha|\"A\"]]".to_string(),
            }]
        );
        move_note(&paths, "Projects/Alpha.md", "Archive/Alpha.md", false).expect("move");
        let after = fs::read_to_string(vault_root.join("Boards/Links.canvas")).unwrap();
        assert_eq!(after, source.replace("[[Projects/Alpha|", "[[Alpha|"));

        // A moved canvas's relative links follow it, written as the link
        // style says, as a note's are.
        move_note(
            &paths,
            "Boards/Links.canvas",
            "Old/Deep/Links.canvas",
            false,
        )
        .expect("move canvas");
        let moved = fs::read_to_string(vault_root.join("Old/Deep/Links.canvas")).unwrap();
        assert_eq!(moved, after.replace("(../Projects/Beta.md)", "(Beta.md)"));
        let report = crate::doctor_vault(&paths).expect("doctor");
        assert_eq!(report.summary.unresolved_links, 0);
    }

    #[test]
    fn move_candidates_list_every_file_the_move_could_write() {
        let temporary = TempDir::new().expect("temporary vault");
        let paths = VaultPaths::new(temporary.path());
        crate::initialize_vulcan_dir(&paths).expect("initialize vault");
        fs::write(temporary.path().join("Source.md"), "[[Out]]\n").expect("source");
        fs::write(temporary.path().join("Out.md"), "# Out\n").expect("outgoing target");
        fs::write(temporary.path().join("Backlink.md"), "[[Source]]\n").expect("backlink");
        fs::write(temporary.path().join("Other.md"), "[[Out]]\n").expect("unrelated");
        scan_vault(&paths, ScanMode::Full).expect("scan");

        assert_eq!(
            move_candidate_paths(&paths, "Source", "Archive/Source.md").expect("candidates"),
            vec!["Archive/Source.md", "Backlink.md", "Source.md"]
        );
        // Every file the full plan rewrites is among the candidates.
        let summary = move_note(&paths, "Source.md", "Archive/Source.md", true).expect("plan");
        for file in summary.rewritten_files {
            assert!(
                ["Archive/Source.md", "Backlink.md", "Source.md"].contains(&file.path.as_str()),
                "{}",
                file.path
            );
        }
    }

    #[test]
    fn move_and_preview_refuse_a_pending_ordinary_write_journal() {
        #[derive(Serialize)]
        struct JournalFixture<'a> {
            version: u32,
            transaction_id: &'a str,
            changes: Vec<crate::ordinary_write::OrdinaryWriteChange>,
            digest: String,
        }

        let temporary = TempDir::new().expect("temporary vault");
        let paths = VaultPaths::new(temporary.path());
        crate::initialize_vulcan_dir(&paths).expect("initialize vault");
        fs::write(temporary.path().join("Source.md"), "# Source\n").expect("source");
        fs::write(temporary.path().join("Backlink.md"), "[[Source]]\n").expect("backlink");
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
            changes: vec![crate::ordinary_write::OrdinaryWriteChange {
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
            let error = move_note(&paths, "Source.md", "Moved.md", dry_run)
                .expect_err("move must fail closed");
            assert!(matches!(
                error,
                MoveError::OrdinaryWrite(ref pending) if pending.code == "ordinary_write_pending"
            ));
        }
        assert!(temporary.path().join("Source.md").is_file());
        assert!(!temporary.path().join("Moved.md").exists());
        assert_eq!(
            fs::read_to_string(temporary.path().join("Backlink.md")).expect("untouched backlink"),
            "[[Source]]\n"
        );

        crate::ordinary_write::recover_ordinary_write_batch(&paths)
            .expect("recover pending batch")
            .expect("pending batch");
        move_note(&paths, "Source.md", "Moved.md", false).expect("move after recovery");
        assert!(temporary.path().join("Moved.md").is_file());
    }

    #[test]
    fn reusable_link_rewrite_supports_new_note_roots_and_local_fragments() {
        let config = crate::VaultConfig::default();
        let parsed = parse_document("See [[Rulebook#Combat]] and [damage](#Damage).", &config);
        let documents = vec!["Rules/Combat.md".to_string()];

        assert_eq!(
            rewrite_link_destination(
                &parsed.links[0],
                "Index.md",
                Some("Rules/Combat.md"),
                None,
                None,
                &documents,
                LinkResolutionMode::Shortest,
                LinkStylePreference::Wikilink,
            ),
            "[[Combat]]"
        );
        assert_eq!(
            rewrite_link_destination(
                &parsed.links[1],
                "Rules/Combat.md",
                None,
                Some("Damage"),
                None,
                &documents,
                LinkResolutionMode::Relative,
                LinkStylePreference::Markdown,
            ),
            "[damage](#Damage)"
        );
    }

    #[test]
    fn converts_links_between_styles() {
        let config = crate::VaultConfig::default();
        let parsed = parse_document(
            "[[Rules/Combat#Damage|hits]] [[Combat]] [rules](Rules/Combat.md#^b1) [Combat](Rules/Combat.md) ![[img.png]]",
            &config,
        );
        let documents = vec!["Rules/Combat.md".to_string(), "img.png".to_string()];
        let convert = |index: usize| {
            convert_link_style(
                &parsed.links[index],
                "Index.md",
                "Rules/Combat.md",
                &documents,
                LinkResolutionMode::Shortest,
            )
        };
        // Shortest mode writes the shortest unique path, in either style.
        assert_eq!(convert(0).as_deref(), Some("[hits](Combat.md#Damage)"));
        assert_eq!(convert(1).as_deref(), Some("[Combat](Combat.md)"));
        assert_eq!(convert(2).as_deref(), Some("[[Combat#^b1|rules]]"));
        assert_eq!(convert(3).as_deref(), Some("[[Combat]]"));
        assert_eq!(convert(4), None);
    }

    #[cfg(unix)]
    #[test]
    fn move_note_rejects_a_symlinked_source() {
        use std::os::unix::fs::symlink;

        let temp_dir = TempDir::new().expect("temp dir");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
        fs::write(vault_root.join("Source.md"), "# Source\n").expect("source note");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan");
        let outside = temp_dir.path().join("outside.md");
        fs::write(&outside, "# Outside\n").expect("outside note");
        fs::remove_file(vault_root.join("Source.md")).expect("remove source");
        symlink(&outside, vault_root.join("Source.md")).expect("source symlink");

        move_note(&paths, "Source.md", "Moved.md", false)
            .expect_err("symlinked source must be rejected");
        assert_eq!(
            fs::read_to_string(outside).expect("outside note"),
            "# Outside\n"
        );
        assert!(!vault_root.join("Moved.md").exists());
    }

    #[test]
    fn rewrite_link_preserves_style_and_subpaths() {
        let link = RawLink {
            raw_text: "[[Projects/Alpha#Status|Project Alpha]]".to_string(),
            link_kind: crate::LinkKind::Wikilink,
            display_text: Some("Project Alpha".to_string()),
            target_path_candidate: Some("Projects/Alpha".to_string()),
            target_heading: Some("Status".to_string()),
            target_block: None,
            origin_context: crate::OriginContext::Body,
            byte_offset: 0,
            is_note_embed: false,
        };

        assert_eq!(
            rewrite_link(
                &link,
                "People/Bob.md",
                "Archive/Alpha.md",
                &["Archive/Alpha.md".to_string(), "People/Bob.md".to_string()],
                LinkResolutionMode::Relative,
                LinkStylePreference::Wikilink,
            ),
            "[[../Archive/Alpha#Status|Project Alpha]]"
        );
    }

    #[test]
    fn rewrite_link_keeps_a_formatted_or_escaped_alias_byte_for_byte() {
        let link = |raw: &str| RawLink {
            raw_text: raw.to_string(),
            link_kind: crate::LinkKind::Wikilink,
            display_text: Some("Label".to_string()),
            target_path_candidate: Some("Old/Yggdrasil".to_string()),
            target_heading: None,
            target_block: None,
            origin_context: crate::OriginContext::Body,
            byte_offset: 0,
            is_note_embed: false,
        };
        let documents = ["Worlds/Yggdrasil.md".to_string()];
        let rewrite = |raw: &str| {
            rewrite_link(
                &link(raw),
                "Index.md",
                "Worlds/Yggdrasil.md",
                &documents,
                LinkResolutionMode::Absolute,
                LinkStylePreference::Wikilink,
            )
        };
        assert_eq!(
            rewrite("[[Old/Yggdrasil|**Label**]]"),
            "[[Worlds/Yggdrasil|**Label**]]"
        );
        assert_eq!(
            rewrite("[[Old/Yggdrasil\\|Label]]"),
            "[[Worlds/Yggdrasil\\|Label]]"
        );
        assert_eq!(
            rewrite("![[Old/Yggdrasil|*x*]]"),
            "![[Worlds/Yggdrasil|*x*]]"
        );
    }

    #[test]
    fn a_relative_vault_keeps_links_written_as_vault_paths() {
        let relative = LinkResolutionMode::Relative;
        let path = "Worlds/Chronicles/Yggdrasil.md";
        assert!(keeps_vault_path(
            relative,
            "Worlds/Chronicles/Yggdrasil",
            "Worlds/Chronicles/Orte/Midgard.md",
            path
        ));
        // From a note at the vault root the path is relative too.
        assert!(!keeps_vault_path(
            relative,
            "Worlds/Chronicles/Yggdrasil",
            "Index.md",
            path
        ));
        assert!(!keeps_vault_path(
            relative,
            "../Yggdrasil",
            "Worlds/Chronicles/Orte/Midgard.md",
            path
        ));
        assert!(!keeps_vault_path(
            relative,
            "Yggdrasil",
            "Worlds/Chronicles/Orte/Midgard.md",
            path
        ));
        assert!(!keeps_vault_path(
            LinkResolutionMode::Shortest,
            "Worlds/Chronicles/Yggdrasil",
            "Worlds/Chronicles/Orte/Midgard.md",
            path
        ));
    }

    #[test]
    fn rewrite_link_keeps_the_existing_style_over_the_configured_one() {
        let wikilink = RawLink {
            raw_text: "[[Projects/Alpha]]".to_string(),
            link_kind: crate::LinkKind::Wikilink,
            display_text: None,
            target_path_candidate: Some("Projects/Alpha".to_string()),
            target_heading: None,
            target_block: None,
            origin_context: crate::OriginContext::Body,
            byte_offset: 0,
            is_note_embed: false,
        };
        let markdown = RawLink {
            raw_text: "[Alpha](../Projects/Alpha.md)".to_string(),
            link_kind: crate::LinkKind::Markdown,
            target_path_candidate: Some("../Projects/Alpha.md".to_string()),
            ..wikilink.clone()
        };
        let documents = ["Archive/Alpha.md".to_string(), "People/Bob.md".to_string()];
        let rewrite = |link: &RawLink, preferred| {
            rewrite_link(
                link,
                "People/Bob.md",
                "Archive/Alpha.md",
                &documents,
                LinkResolutionMode::Relative,
                preferred,
            )
        };
        for preferred in [LinkStylePreference::Markdown, LinkStylePreference::Wikilink] {
            assert_eq!(rewrite(&wikilink, preferred), "[[../Archive/Alpha]]");
            assert_eq!(
                rewrite(&markdown, preferred),
                "[Alpha](../Archive/Alpha.md)"
            );
        }
    }

    #[test]
    fn shortest_unique_path_uses_smallest_unique_suffix() {
        assert_eq!(
            shortest_unique_path(
                "Projects/Alpha.md",
                &[
                    "Projects/Alpha.md".to_string(),
                    "Archive/Alpha.md".to_string(),
                    "Projects/Beta.md".to_string()
                ],
                TargetPathStyle::NoteWithoutExtension,
            ),
            "Projects/Alpha"
        );
    }

    #[test]
    fn rewrite_link_preserves_attachment_extensions() {
        let link = RawLink {
            raw_text: "![Logo](assets/logo.png)".to_string(),
            link_kind: crate::LinkKind::Embed,
            display_text: Some("Logo".to_string()),
            target_path_candidate: Some("assets/logo.png".to_string()),
            target_heading: None,
            target_block: None,
            origin_context: crate::OriginContext::Body,
            byte_offset: 0,
            is_note_embed: false,
        };

        assert_eq!(
            rewrite_link(
                &link,
                "Notes/Guide.md",
                "media/logo.png",
                &[
                    "Home.md".to_string(),
                    "Notes/Guide.md".to_string(),
                    "media/logo.png".to_string()
                ],
                LinkResolutionMode::Relative,
                LinkStylePreference::Markdown,
            ),
            "![Logo](../media/logo.png)"
        );
    }

    #[test]
    fn rewritten_markdown_destinations_with_spaces_are_commonmark_safe() {
        let link = RawLink {
            raw_text: "[Chapter One](#page-135-0)".to_string(),
            link_kind: crate::LinkKind::Markdown,
            display_text: Some("Chapter One".to_string()),
            target_path_candidate: None,
            target_heading: Some("page-135-0".to_string()),
            target_block: None,
            origin_context: crate::OriginContext::Body,
            byte_offset: 0,
            is_note_embed: false,
        };
        let rewritten = rewrite_link_destination(
            &link,
            "Books/Setting.md",
            Some("Books/CHAPTER ONE —.md"),
            Some("page-135-0"),
            None,
            &["Books/CHAPTER ONE —.md".to_string()],
            LinkResolutionMode::Relative,
            LinkStylePreference::Markdown,
        );

        assert_eq!(rewritten, "[Chapter One](<CHAPTER ONE —.md#page-135-0>)");
        let parsed = crate::parse_document(&rewritten, &crate::VaultConfig::default());
        assert_eq!(parsed.links.len(), 1);
        assert_eq!(
            parsed.links[0].target_path_candidate.as_deref(),
            Some("CHAPTER ONE —.md")
        );
        assert_eq!(
            parsed.links[0].target_heading.as_deref(),
            Some("page-135-0")
        );
    }

    #[test]
    fn apply_edits_runs_back_to_front() {
        let source = "[[One]] and [[Two]]";
        let updated = apply_edits(
            source,
            &[
                TextEdit {
                    start: 0,
                    end: 7,
                    replacement: "[[Alpha]]".to_string(),
                },
                TextEdit {
                    start: 12,
                    end: 19,
                    replacement: "[[Beta]]".to_string(),
                },
            ],
        );

        assert_eq!(updated, "[[Alpha]] and [[Beta]]");
    }

    /// A move rewrites where links point, never how they are written: with
    /// Markdown links preferred, wikilinks (including frontmatter values a
    /// plugin such as `TaskNotes` reads) stay wikilinks and Markdown links stay
    /// Markdown links.
    #[test]
    fn move_rewrite_keeps_each_links_style() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("move-rewrite", &vault_root);
        fs::create_dir_all(vault_root.join(".obsidian")).expect("obsidian dir should be created");
        fs::write(
            vault_root.join(".obsidian/app.json"),
            r#"{
              "useMarkdownLinks": true,
              "newLinkFormat": "relative"
            }"#,
        )
        .expect("app config should write");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        move_note(&paths, "Projects/Alpha.md", "Archive/Alpha.md", false)
            .expect("move should succeed");

        let home = fs::read_to_string(vault_root.join("Home.md")).expect("home should be readable");
        let bob =
            fs::read_to_string(vault_root.join("People/Bob.md")).expect("bob should be readable");

        assert!(
            home.contains("  - \"[[Archive/Alpha]]\"\n  - \"[[Archive/Alpha#Status]]\"\n"),
            "{home}"
        );
        assert!(home.contains("reference: \"[Alpha doc](Archive/Alpha.md)\""));
        assert!(home.contains("- [[Archive/Alpha]]\n- [[Archive/Alpha#Status]]\n"));
        assert!(home.contains("- [Alpha doc](Archive/Alpha.md)"));
        assert!(home.contains("![[Archive/Alpha]]"));
        assert!(!home.contains("[Alpha](") && !home.contains("[Alpha > Status]("));
        assert!(bob.contains("[[../Archive/Alpha|Project Alpha]]"));
    }

    #[test]
    fn move_rewrites_links_inside_nested_frontmatter_objects() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir");
        fs::create_dir_all(vault_root.join("Maps")).expect("maps dir");
        fs::write(vault_root.join("Maps/Karte A.md"), "# Karte A\n").expect("map");
        fs::write(
            vault_root.join("Npc.md"),
            "---\nplacements:\n  - map: \"[[Karte A]]\"\n    coords:\n      - 1\n      - 2\n  - map: \"[[Maps/Karte A]]\"\nrelations:\n  - nested:\n      deeper: \"[[Karte A|die Karte]]\"\n---\nBody\n",
        )
        .expect("npc");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        move_note(&paths, "Maps/Karte A.md", "Maps/Karte Neu.md", false)
            .expect("move should succeed");

        let npc = fs::read_to_string(vault_root.join("Npc.md")).expect("npc should be readable");
        assert_eq!(
            npc,
            "---\nplacements:\n  - map: \"[[Karte Neu]]\"\n    coords:\n      - 1\n      - 2\n  - map: \"[[Karte Neu]]\"\nrelations:\n  - nested:\n      deeper: \"[[Karte Neu|die Karte]]\"\n---\nBody\n"
        );
    }

    #[test]
    fn moving_a_folder_note_keeps_vault_paths_and_formatted_aliases() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir");
        fs::create_dir_all(vault_root.join("Worlds/Chronicles/Yggdrasil")).expect("folder");
        fs::create_dir_all(vault_root.join("Worlds/Chronicles/Orte")).expect("folder");
        fs::write(
            vault_root.join(".vulcan/config.toml"),
            "[links]\nresolution = \"relative\"\n",
        )
        .expect("config");
        fs::write(
            vault_root.join("Worlds/Chronicles/Yggdrasil/Yggdrasil.md"),
            "# Yggdrasil\n",
        )
        .expect("folder note");
        fs::write(
            vault_root.join("Worlds/Chronicles/Orte/Midgard.md"),
            "See [[Worlds/Chronicles/Yggdrasil/Yggdrasil|**the tree**]].\n",
        )
        .expect("linking note");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan");

        move_note(
            &paths,
            "Worlds/Chronicles/Yggdrasil/Yggdrasil.md",
            "Worlds/Chronicles/Yggdrasil.md",
            false,
        )
        .expect("move");

        assert_eq!(
            fs::read_to_string(vault_root.join("Worlds/Chronicles/Orte/Midgard.md")).unwrap(),
            "See [[Worlds/Chronicles/Yggdrasil|**the tree**]].\n"
        );
    }

    #[test]
    fn moving_a_note_rewrites_its_outbound_relative_links() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(vault_root.join("Projects")).expect("projects dir should be created");
        fs::write(
            vault_root.join(".vulcan/config.toml"),
            "[links]\nresolution = \"relative\"\nstyle = \"markdown\"\n",
        )
        .expect("config should be written");
        fs::write(
            vault_root.join("Projects.md"),
            "# Projects\n\n[Child](Projects/Child.md)\n",
        )
        .expect("folder note should be written");
        fs::write(vault_root.join("Projects/Child.md"), "# Child\n")
            .expect("child should be written");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let dry_run = move_note(&paths, "Projects.md", "Projects/Projects.md", true)
            .expect("dry run should succeed");
        assert_eq!(dry_run.rewritten_files.len(), 1);
        assert_eq!(dry_run.rewritten_files[0].path, "Projects/Projects.md");
        assert_eq!(
            dry_run.rewritten_files[0].changes,
            vec![LinkChange {
                before: "[Child](Projects/Child.md)".to_string(),
                after: "[Child](Child.md)".to_string(),
            }]
        );

        move_note(&paths, "Projects.md", "Projects/Projects.md", false)
            .expect("move should succeed");
        assert_eq!(
            fs::read_to_string(vault_root.join("Projects/Projects.md"))
                .expect("moved note should be readable"),
            "# Projects\n\n[Child](Child.md)\n"
        );
        assert_eq!(
            doctor_vault(&paths)
                .expect("doctor should succeed")
                .summary
                .unresolved_links,
            0
        );
    }

    #[test]
    fn move_rewrite_fixture_updates_inbound_links_and_roundtrips() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("move-rewrite", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let dry_run = move_note(&paths, "Projects/Alpha.md", "Archive/Alpha.md", true)
            .expect("dry run should succeed");
        assert_eq!(dry_run.rewritten_files.len(), 2);
        assert!(vault_root.join("Projects/Alpha.md").exists());

        move_note(&paths, "Projects/Alpha.md", "Archive/Alpha.md", false)
            .expect("move should succeed");
        assert!(!vault_root.join("Projects/Alpha.md").exists());
        assert!(vault_root.join("Archive/Alpha.md").exists());
        let home_contents =
            fs::read_to_string(vault_root.join("Home.md")).expect("home should be readable");
        assert!(home_contents.contains("[[Archive/Alpha#Status]]"));
        assert!(home_contents.contains("reference: \"[Alpha doc](Archive/Alpha.md)\""));
        assert!(home_contents.contains("embed: \"![[Archive/Alpha]]\""));
        assert!(fs::read_to_string(vault_root.join("People/Bob.md"))
            .expect("bob should be readable")
            .contains("[[../Archive/Alpha|Project Alpha]]"));
        assert_eq!(
            doctor_vault(&paths)
                .expect("doctor should succeed")
                .summary
                .unresolved_links,
            0
        );

        move_note(&paths, "Archive/Alpha.md", "Projects/Alpha.md", false)
            .expect("roundtrip move should succeed");
        assert_eq!(
            fs::read_to_string(vault_root.join("Home.md")).expect("home should be readable"),
            fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../tests/fixtures/vaults/move-rewrite/Home.md")
            )
            .expect("fixture should be readable")
        );
    }

    #[test]
    fn concurrent_scan_and_move_produce_consistent_state() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("move-rewrite", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let barrier = Arc::new(Barrier::new(2));
        let move_paths = paths.clone();
        let scan_paths = paths.clone();
        let move_barrier = Arc::clone(&barrier);
        let scan_barrier = Arc::clone(&barrier);

        let move_thread = thread::spawn(move || {
            move_barrier.wait();
            move_note(&move_paths, "Projects/Alpha.md", "Archive/Alpha.md", false)
                .expect("move should succeed");
        });
        let scan_thread = thread::spawn(move || {
            scan_barrier.wait();
            scan_vault(&scan_paths, ScanMode::Incremental).expect("scan should succeed");
        });

        move_thread.join().expect("move thread should join");
        scan_thread.join().expect("scan thread should join");

        assert!(vault_root.join("Archive/Alpha.md").exists());
        assert_eq!(
            doctor_vault(&paths)
                .expect("doctor should succeed")
                .summary
                .unresolved_links,
            0
        );
    }

    #[test]
    fn move_keeps_document_identity_when_moved_note_links_are_rewritten() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(vault_root.join("Projects")).expect("dir should be created");
        fs::write(
            vault_root.join("Projects/Alpha.md"),
            "# Alpha\n\nSee [Beta](./Beta.md).\n",
        )
        .expect("alpha should be written");
        fs::write(vault_root.join("Projects/Beta.md"), "# Beta\n").expect("beta");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let id_at = |path: &str| -> Option<String> {
            let connection = open_existing_cache(&paths).expect("cache");
            connection
                .query_row("SELECT id FROM documents WHERE path = ?1", [path], |row| {
                    row.get(0)
                })
                .ok()
        };
        let before = id_at("Projects/Alpha.md").expect("alpha id");

        move_note(&paths, "Projects/Alpha.md", "Archive/Alpha.md", false)
            .expect("move should succeed");

        assert_ne!(
            fs::read_to_string(vault_root.join("Archive/Alpha.md")).expect("moved note"),
            "# Alpha\n\nSee [Beta](./Beta.md).\n",
            "the moved note's relative link should be rewritten"
        );
        assert_eq!(id_at("Archive/Alpha.md"), Some(before));
        assert_eq!(id_at("Projects/Alpha.md"), None);
    }

    fn rewrite_plan(original: &str, output: &str, before: &str, after: &str) -> FileRewritePlan {
        FileRewritePlan {
            original_path: original.to_string(),
            output_path: output.to_string(),
            original_contents: before.to_string(),
            updated_contents: after.to_string(),
            changes: vec![LinkChange {
                before: "[[Old]]".to_string(),
                after: "[[New]]".to_string(),
            }],
        }
    }

    fn move_test_vault() -> (TempDir, VaultPaths) {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::write(vault_root.join("Old.md"), "# Old\n").expect("source");
        fs::write(vault_root.join("B.md"), "[[Old]]\n").expect("b");
        fs::write(vault_root.join("C.md"), "[[Old]] too\n").expect("c");
        let paths = VaultPaths::new(&vault_root);
        (temp_dir, paths)
    }

    #[test]
    fn apply_move_refuses_files_edited_after_planning() {
        let (_temp_dir, paths) = move_test_vault();
        let plans = [rewrite_plan("B.md", "B.md", "stale\n", "[[New]]\n")];

        let error = apply_move(&paths, "Old.md", "New.md", &plans).expect_err("should refuse");

        assert!(matches!(error, MoveError::ConcurrentModification(path) if path == "B.md"));
        assert!(paths.vault_root().join("Old.md").exists());
        assert!(!paths.vault_root().join("New.md").exists());
        assert_eq!(
            fs::read_to_string(paths.vault_root().join("B.md")).expect("b"),
            "[[Old]]\n"
        );
    }

    #[test]
    fn apply_move_rolls_back_partial_rewrites_on_failure() {
        let (_temp_dir, paths) = move_test_vault();
        let root = paths.vault_root().to_path_buf();
        // Writing to a directory fails after the first rewrite has already landed.
        fs::create_dir_all(root.join("Blocked.md")).expect("blocking dir");
        let plans = [
            rewrite_plan("B.md", "B.md", "[[Old]]\n", "[[New]]\n"),
            rewrite_plan("C.md", "Blocked.md", "[[Old]] too\n", "[[New]] too\n"),
        ];

        let error = apply_move(&paths, "Old.md", "New.md", &plans).expect_err("should fail");

        assert!(matches!(error, MoveError::RolledBack { .. }), "{error}");
        assert_eq!(
            fs::read_to_string(root.join("Old.md")).expect("old"),
            "# Old\n"
        );
        assert!(!root.join("New.md").exists());
        assert_eq!(
            fs::read_to_string(root.join("B.md")).expect("b"),
            "[[Old]]\n"
        );
        assert!(!move_journal_path(&paths).expect("journal path").exists());
    }

    #[test]
    fn interrupted_move_is_rolled_back_but_later_edits_win() {
        let (_temp_dir, paths) = move_test_vault();
        let root = paths.vault_root().to_path_buf();
        // Simulate a crash after the move and both rewrites; the user then edited C.md.
        fs::rename(root.join("Old.md"), root.join("New.md")).expect("move");
        fs::write(root.join("B.md"), "[[New]]\n").expect("b rewritten");
        fs::write(root.join("C.md"), "user edit\n").expect("c edited");
        write_move_journal(
            &paths,
            &MoveJournal {
                version: MOVE_JOURNAL_VERSION,
                source_path: "Old.md".to_string(),
                destination_path: "New.md".to_string(),
                source_hash: Some(blake3::hash(b"# Old\n").to_hex().to_string()),
                applied: false,
                files: vec![
                    MoveJournalFile {
                        path: "B.md".to_string(),
                        original_contents: "[[Old]]\n".to_string(),
                        updated_contents: "[[New]]\n".to_string(),
                    },
                    MoveJournalFile {
                        path: "C.md".to_string(),
                        original_contents: "[[Old]] too\n".to_string(),
                        updated_contents: "[[New]] too\n".to_string(),
                    },
                ],
            },
        )
        .expect("journal");

        assert_eq!(
            recover_interrupted_move(&paths).expect("recovery"),
            MoveRecovery::RolledBack
        );

        assert!(root.join("Old.md").exists());
        assert!(!root.join("New.md").exists());
        assert_eq!(
            fs::read_to_string(root.join("B.md")).expect("b"),
            "[[Old]]\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("C.md")).expect("c"),
            "user edit\n"
        );
        assert_eq!(
            recover_interrupted_move(&paths).expect("second recovery"),
            MoveRecovery::None
        );
    }

    fn journal_for_old_to_new(applied: bool) -> MoveJournal {
        MoveJournal {
            version: MOVE_JOURNAL_VERSION,
            source_path: "Old.md".to_string(),
            destination_path: "New.md".to_string(),
            source_hash: Some(blake3::hash(b"# Old\n").to_hex().to_string()),
            applied,
            files: Vec::new(),
        }
    }

    #[test]
    fn interrupted_move_leaves_a_destination_edited_after_the_crash() {
        let (_temp_dir, paths) = move_test_vault();
        let root = paths.vault_root().to_path_buf();
        fs::rename(root.join("Old.md"), root.join("New.md")).expect("move");
        fs::write(root.join("New.md"), "# Old\n\nedited later\n").expect("user edit");
        write_move_journal(&paths, &journal_for_old_to_new(false)).expect("journal");

        recover_interrupted_move(&paths).expect("recovery");

        assert!(!root.join("Old.md").exists());
        assert_eq!(
            fs::read_to_string(root.join("New.md")).expect("new"),
            "# Old\n\nedited later\n"
        );
    }

    #[test]
    fn interrupted_move_removes_a_partial_destination_copy() {
        let (_temp_dir, paths) = move_test_vault();
        let root = paths.vault_root().to_path_buf();
        fs::write(root.join("New.md"), "# O").expect("partial copy");
        write_move_journal(&paths, &journal_for_old_to_new(false)).expect("journal");

        recover_interrupted_move(&paths).expect("recovery");

        assert!(!root.join("New.md").exists());
        assert_eq!(
            fs::read_to_string(root.join("Old.md")).expect("old"),
            "# Old\n"
        );
    }

    #[test]
    fn applied_move_journal_preserves_identity_when_its_scan_was_interrupted() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::write(vault_root.join("Old.md"), "# Old\n\nSee [B](./B.md).\n").expect("old");
        fs::write(vault_root.join("B.md"), "# B\n").expect("b");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let id_at = |path: &str| -> Option<String> {
            let connection = open_existing_cache(&paths).expect("cache");
            connection
                .query_row("SELECT id FROM documents WHERE path = ?1", [path], |row| {
                    row.get(0)
                })
                .ok()
        };
        let before = id_at("Old.md").expect("old id");
        // Simulate a crash after the move's file changes (which also changed the moved note's
        // content) but before its rename-aware scan.
        fs::create_dir_all(vault_root.join("Archive")).expect("archive dir");
        fs::rename(vault_root.join("Old.md"), vault_root.join("Archive/New.md")).expect("move");
        fs::write(
            vault_root.join("Archive/New.md"),
            "# Old\n\nSee [B](../B.md).\n",
        )
        .expect("rewrite");
        let mut journal = journal_for_old_to_new(true);
        journal.destination_path = "Archive/New.md".to_string();
        write_move_journal(&paths, &journal).expect("journal");

        scan_vault(&paths, ScanMode::Incremental).expect("scan should succeed");

        assert_eq!(id_at("Archive/New.md"), Some(before));
        assert!(!move_journal_path(&paths).expect("journal path").exists());
    }

    #[test]
    fn interrupted_move_recovery_rejects_paths_outside_the_vault() {
        let (temp_dir, paths) = move_test_vault();
        let outside = temp_dir.path().join("outside.md");
        fs::write(&outside, "keep me\n").expect("outside file");
        for (source, destination) in [
            ("../outside.md", "New.md"),
            ("Old.md", "../outside.md"),
            (outside.to_str().expect("utf-8 path"), "New.md"),
            ("Old.md", "./New.md"),
        ] {
            write_move_journal(
                &paths,
                &MoveJournal {
                    version: MOVE_JOURNAL_VERSION,
                    source_path: source.to_string(),
                    destination_path: destination.to_string(),
                    source_hash: None,
                    applied: false,
                    files: Vec::new(),
                },
            )
            .expect("journal");

            let error = recover_interrupted_move(&paths).expect_err("unsafe journal");

            assert!(error.to_string().contains("unsafe vault path"), "{error}");
            assert_eq!(fs::read_to_string(&outside).expect("outside"), "keep me\n");
            assert!(paths.vault_root().join("Old.md").exists());
        }
    }

    #[test]
    fn move_rewrite_updates_attachment_embeds() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("attachments", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        move_note(&paths, "assets/logo.png", "media/logo.png", false)
            .expect("attachment move should succeed");

        assert!(!vault_root.join("assets/logo.png").exists());
        assert!(vault_root.join("media/logo.png").exists());
        assert!(fs::read_to_string(vault_root.join("Home.md"))
            .expect("home should be readable")
            .contains("![[logo.png]]"));
        assert!(fs::read_to_string(vault_root.join("Notes/Guide.md"))
            .expect("guide should be readable")
            .contains("![Logo](logo.png)"));
        assert_eq!(
            doctor_vault(&paths)
                .expect("doctor should succeed")
                .summary
                .broken_embeds,
            0
        );
    }

    fn copy_fixture_vault(name: &str, destination: &Path) {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/vaults")
            .join(name);

        copy_dir_recursive(&source, destination);
        fs::create_dir_all(destination.join(".vulcan")).expect(".vulcan dir should be created");
    }

    fn copy_dir_recursive(source: &Path, destination: &Path) {
        fs::create_dir_all(destination).expect("destination directory should be created");

        for entry in fs::read_dir(source).expect("source directory should be readable") {
            let entry = entry.expect("directory entry should be readable");
            let file_type = entry.file_type().expect("file type should be readable");
            let target = destination.join(entry.file_name());

            if file_type.is_dir() {
                copy_dir_recursive(&entry.path(), &target);
            } else if file_type.is_file() {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).expect("parent directory should exist");
                }
                fs::copy(entry.path(), target).expect("file should be copied");
            }
        }
    }
}
