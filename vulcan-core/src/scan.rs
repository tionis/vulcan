use crate::cache::{drop_fts_triggers, rebuild_fts_index, restore_fts_triggers, CacheError};
use crate::canvas::CanvasNode;
use crate::extraction::{extract_attachment_chunks, ExtractionOutcome};
use crate::ordinary_write::{recover_ordinary_write_batch_unlocked, OrdinaryWriteError};
use crate::parser::{LinkKind, OriginContext, ParseDiagnosticKind, ParsedDocument};
use crate::periodic::match_periodic_note_path;
use crate::properties::{
    apply_property_catalog_deltas, extract_indexed_properties, indexed_inline_property_value,
    rebuild_property_catalog, IndexedProperties,
};
use crate::resolver::{LinkResolutionProblem, ResolverDocument, ResolverIndex, ResolverLink};
use crate::tasknotes::extract_tasknote;
use crate::tasks::task_recurrence_properties;
use crate::write_lock::acquire_write_lock;
use crate::{load_vault_config, CacheDatabase, VaultPaths, PARSER_VERSION};
use ignore::WalkBuilder;
use rayon::prelude::*;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, SystemTimeError, UNIX_EPOCH};
use ulid::Ulid;

/// When the number of changed + deleted files exceeds this threshold during an incremental
/// scan, FTS triggers are dropped and the FTS index is rebuilt in one pass. Below this
/// threshold, triggers handle FTS updates incrementally per row (avoiding an O(N) full rebuild).
const FTS_BULK_THRESHOLD: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ScanMode {
    Full,
    Incremental,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentKind {
    Note,
    Base,
    Attachment,
    /// A JSON Canvas file (`.canvas`).
    Canvas,
    /// An Excalidraw drawing stored as JSON (`.excalidraw`); drawings in
    /// `.excalidraw.md` notes are notes.
    Excalidraw,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScanSummary {
    pub mode: ScanMode,
    pub discovered: usize,
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub deleted: usize,
    /// Attachments whose configured extractor failed in this scan. They are
    /// indexed without text, and `vulcan doctor` lists them until a later
    /// scan extracts them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub extraction_failures: Vec<ScanExtractionFailure>,
}

/// One attachment the configured extractor could not read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScanExtractionFailure {
    pub path: String,
    /// `failed`, `timed_out`, `output_too_large`, or `tool_missing`.
    pub outcome: ExtractionOutcome,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanPhase {
    PreparingFiles,
    ScanningFiles,
    RefreshingPropertyCatalog,
    ResolvingLinks,
    Completed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScanProgress {
    pub mode: ScanMode,
    pub phase: ScanPhase,
    pub discovered: usize,
    pub processed: usize,
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub deleted: usize,
}

#[derive(Debug)]
pub enum ScanError {
    Cache(CacheError),
    Checkpoint(String),
    Ignore(ignore::Error),
    Io(std::io::Error),
    MetadataOverflow {
        field: &'static str,
        path: PathBuf,
    },
    OrdinaryWrite(OrdinaryWriteError),
    Sqlite(rusqlite::Error),
    Time(SystemTimeError),
    /// The caller asked the scan to stop; nothing it did was committed.
    Cancelled,
}

impl Display for ScanError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cache(error) => write!(formatter, "{error}"),
            Self::Checkpoint(error) => write!(formatter, "{error}"),
            Self::Ignore(error) => write!(formatter, "{error}"),
            Self::Io(error) => write!(formatter, "{error}"),
            Self::MetadataOverflow { field, path } => {
                write!(formatter, "{field} overflowed for {}", path.display())
            }
            Self::OrdinaryWrite(error) => write!(formatter, "{error}"),
            Self::Sqlite(error) => write!(formatter, "{error}"),
            Self::Time(error) => write!(formatter, "{error}"),
            Self::Cancelled => write!(
                formatter,
                "scan cancelled before it finished; the index is unchanged"
            ),
        }
    }
}

impl Error for ScanError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Cache(error) => Some(error),
            Self::Ignore(error) => Some(error),
            Self::Io(error) => Some(error),
            Self::OrdinaryWrite(error) => Some(error),
            Self::Checkpoint(_) | Self::MetadataOverflow { .. } | Self::Cancelled => None,
            Self::Sqlite(error) => Some(error),
            Self::Time(error) => Some(error),
        }
    }
}

impl From<CacheError> for ScanError {
    fn from(error: CacheError) -> Self {
        Self::Cache(error)
    }
}

impl From<ignore::Error> for ScanError {
    fn from(error: ignore::Error) -> Self {
        Self::Ignore(error)
    }
}

impl From<std::io::Error> for ScanError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<rusqlite::Error> for ScanError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<SystemTimeError> for ScanError {
    fn from(error: SystemTimeError) -> Self {
        Self::Time(error)
    }
}

impl From<crate::history::CheckpointError> for ScanError {
    fn from(error: crate::history::CheckpointError) -> Self {
        Self::Checkpoint(error.to_string())
    }
}

impl From<OrdinaryWriteError> for ScanError {
    fn from(error: OrdinaryWriteError) -> Self {
        Self::OrdinaryWrite(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DiscoveredFile {
    absolute_path: PathBuf,
    relative_path: String,
    filename: String,
    extension: String,
    kind: DocumentKind,
    file_size: i64,
    file_mtime: i64,
    /// Birth time, else modification time, as `file.ctime` reports it.
    file_ctime: i64,
    /// Freshness evidence (QRY.4); `None` off Unix.
    stat_fingerprint: Option<crate::fingerprint::StatFingerprint>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CachedDocument {
    id: String,
    file_size: i64,
    file_mtime: i64,
    /// `None` until a scan records it (caches from before schema v26).
    file_ctime: Option<i64>,
    /// `None` until a scan records it (caches from before schema v27).
    stat_fingerprint: Option<Vec<u8>>,
    content_hash: Vec<u8>,
    parser_version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
struct IncrementalScanResult {
    summary: ScanSummary,
    requires_link_resolution: bool,
    /// When true, the target pool changed (adds, deletes, renames, alias
    /// changes): links sharing a resolution key with `target_keys` may
    /// resolve differently. When false but `requires_link_resolution` is
    /// true, only links from changed documents need re-resolution.
    target_pool_changed: bool,
    /// Old and new resolution keys of every document whose target identity
    /// changed.
    target_keys: crate::resolver::ResolutionKeys,
    /// Document IDs that were added, updated, or deleted.
    changed_document_ids: Vec<String>,
    requires_property_catalog_refresh: bool,
    /// Usage-count changes per `(key, observed type, namespace)`.
    property_catalog_deltas: BTreeMap<(String, String, String), i64>,
    requires_fts_rebuild: bool,
    /// `(old_path, new_path)` pairs whose document identity was preserved.
    renamed: Vec<(String, String)>,
    /// Each changed path and how, for followers of the index owner.
    journal: Vec<(String, crate::scan_journal::ScanChangeStatus)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ChunkReuseKey {
    heading_path: Vec<String>,
    content_hash: Vec<u8>,
    chunk_strategy: String,
    chunk_version: u32,
}

#[derive(Debug, Clone, PartialEq)]
struct PreparedFullScanDocument {
    file: DiscoveredFile,
    content_hash: Vec<u8>,
    derived: PreparedDerivedContent,
}

#[derive(Debug, Clone, PartialEq)]
struct PreparedNoteContent {
    source: String,
    parsed: Box<ParsedDocument>,
    periodic: Option<crate::PeriodicNoteMatch>,
    /// The note's Excalidraw drawing, when it is one.
    drawing: Option<Box<PreparedDrawing>>,
}

impl PreparedNoteContent {
    fn new(file: &DiscoveredFile, source: String, config: &crate::VaultConfig) -> Self {
        let dialect = if silverbullet_note_version(&file.relative_path, config).is_some() {
            crate::parser::MarkdownDialect::SilverBullet
        } else {
            crate::parser::MarkdownDialect::Obsidian
        };
        let parsed = crate::parser::parse_document_in_dialect(&source, config, dialect);
        let drawing =
            crate::excalidraw::is_drawing_note(&file.relative_path, parsed.frontmatter.as_ref())
                .then(|| {
                    Box::new(PreparedDrawing::of_note(
                        &file.relative_path,
                        &source,
                        &parsed,
                        config,
                    ))
                });
        Self {
            periodic: match_periodic_note_path(&config.periodic, &file.relative_path),
            parsed: Box::new(parsed),
            source,
            drawing,
        }
    }
}

/// An Excalidraw drawing as read for indexing: its scene, or why it could
/// not be read, and the links and search chunks it adds to its document.
#[derive(Debug, Clone, PartialEq)]
struct PreparedDrawing {
    drawing: Result<crate::excalidraw::Drawing, String>,
    embedded: Vec<crate::excalidraw::EmbeddedFile>,
    links: Vec<crate::RawLink>,
    chunks: Vec<crate::ChunkText>,
}

impl PreparedDrawing {
    /// A `.excalidraw.md` note's drawing. Its visible sections already
    /// give the note the plugin's text and links; the drawing adds the
    /// links they lack, and its text when `## Text Elements` is hidden.
    fn of_note(
        path: &str,
        source: &str,
        parsed: &ParsedDocument,
        config: &crate::VaultConfig,
    ) -> Self {
        let drawing =
            crate::excalidraw::parse_excalidraw_markdown(source).map_err(|error| error.to_string());
        let embedded = crate::excalidraw::embedded_files(source);
        let (links, chunks) = match &drawing {
            Ok(drawing) => (
                crate::excalidraw::drawing_links(drawing, &embedded, source, config, &parsed.links),
                if crate::excalidraw::text_elements_visible(source) {
                    Vec::new()
                } else {
                    crate::excalidraw::drawing_chunks(
                        drawing,
                        path,
                        source,
                        parsed.chunk_texts.len(),
                    )
                },
            ),
            Err(_) => (Vec::new(), Vec::new()),
        };
        Self {
            drawing,
            embedded,
            links,
            chunks,
        }
    }

    /// A `.excalidraw` file's drawing.
    fn of_file(path: &str, bytes: Vec<u8>, config: &crate::VaultConfig) -> Self {
        let drawing = String::from_utf8(bytes)
            .map_err(|error| format!("not UTF-8: {error}"))
            .and_then(|source| {
                let drawing = crate::excalidraw::parse_excalidraw(&source)
                    .map_err(|error| error.to_string())?;
                Ok((source, drawing))
            });
        match drawing {
            Ok((source, drawing)) => Self {
                links: crate::excalidraw::drawing_links(&drawing, &[], &source, config, &[]),
                chunks: crate::excalidraw::drawing_chunks(&drawing, path, &source, 0),
                drawing: Ok(drawing),
                embedded: Vec::new(),
            },
            Err(error) => Self {
                drawing: Err(error),
                embedded: Vec::new(),
                links: Vec::new(),
                chunks: Vec::new(),
            },
        }
    }

    /// The `parse_error` diagnostic of a drawing that could not be read.
    fn diagnostic(&self) -> Option<crate::ParseDiagnostic> {
        self.drawing
            .as_ref()
            .err()
            .map(|message| crate::ParseDiagnostic {
                kind: ParseDiagnosticKind::MalformedFrontmatter,
                message: format!("Invalid Excalidraw drawing: {message}"),
                byte_range: None,
            })
    }
}

/// A canvas as read: its source and the parsed canvas, or why it could
/// not be parsed (including a file that is not UTF-8).
#[derive(Debug, Clone, PartialEq)]
struct PreparedCanvasContent {
    source: String,
    canvas: Result<crate::canvas::Canvas, String>,
    /// The links written in text nodes, at their place in the JSON.
    text_links: Vec<crate::RawLink>,
}

impl PreparedCanvasContent {
    fn new(bytes: Vec<u8>, config: &crate::VaultConfig) -> Self {
        match String::from_utf8(bytes) {
            Ok(source) => {
                let canvas =
                    crate::canvas::parse_canvas(&source).map_err(|error| error.to_string());
                let text_links = canvas.as_ref().map_or_else(
                    |_| Vec::new(),
                    |canvas| {
                        crate::canvas::text_links(&source, canvas, config)
                            .into_iter()
                            .map(|text_link| text_link.link)
                            .collect()
                    },
                );
                Self {
                    source,
                    canvas,
                    text_links,
                }
            }
            Err(error) => Self {
                source: String::new(),
                canvas: Err(format!("not UTF-8: {error}")),
                text_links: Vec::new(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum PreparedDerivedContent {
    None,
    Note(PreparedNoteContent),
    Attachment(PreparedAttachment),
    Canvas(PreparedCanvasContent),
    Drawing(Box<PreparedDrawing>),
}

/// What a scan derived from one attachment: its text chunks and, when the
/// configured extractor covers it, the outcome, with the reason for a
/// failure. A failure is a per-file diagnostic, never a scan error, so one
/// unreadable file cannot block the vault.
#[derive(Debug, Clone, PartialEq)]
struct PreparedAttachment {
    chunks: Vec<crate::ChunkText>,
    outcome: Option<(ExtractionOutcome, Option<String>)>,
}

impl PreparedAttachment {
    fn extract(file: &DiscoveredFile, config: &crate::VaultConfig) -> Self {
        match extract_attachment_chunks(config, &file.absolute_path, &file.relative_path) {
            None => Self {
                chunks: Vec::new(),
                outcome: None,
            },
            Some(Ok(chunks)) => Self {
                outcome: Some((
                    if chunks.is_empty() {
                        ExtractionOutcome::NoText
                    } else {
                        ExtractionOutcome::Extracted
                    },
                    None,
                )),
                chunks,
            },
            Some(Err(error)) => Self {
                chunks: Vec::new(),
                outcome: Some((error.outcome(), Some(error.to_string()))),
            },
        }
    }

    fn failure_for(&self, file: &DiscoveredFile) -> Option<ScanExtractionFailure> {
        match &self.outcome {
            Some((outcome, Some(message))) if outcome.is_failure() => Some(ScanExtractionFailure {
                path: file.relative_path.clone(),
                outcome: *outcome,
                message: message.clone(),
            }),
            _ => None,
        }
    }
}

#[must_use]
pub fn detect_document_kind(path: &Path) -> DocumentKind {
    path.extension()
        .and_then(|value| value.to_str())
        .map_or(DocumentKind::Attachment, DocumentKind::from_extension)
}

pub fn scan_vault(paths: &VaultPaths, mode: ScanMode) -> Result<ScanSummary, ScanError> {
    scan_vault_with_progress(paths, mode, |_| {})
}

pub fn scan_vault_with_progress<F>(
    paths: &VaultPaths,
    mode: ScanMode,
    mut on_progress: F,
) -> Result<ScanSummary, ScanError>
where
    F: FnMut(ScanProgress),
{
    scan_vault_with_progress_until(paths, mode, &mut on_progress, &|| false)
}

/// [`scan_vault_with_progress`] that stops when `stop` returns `true`, checked
/// between files. A stopped scan returns [`ScanError::Cancelled`] and commits
/// nothing: its whole index change is one transaction.
pub fn scan_vault_with_progress_until<F>(
    paths: &VaultPaths,
    mode: ScanMode,
    on_progress: &mut F,
    stop: &dyn Fn() -> bool,
) -> Result<ScanSummary, ScanError>
where
    F: FnMut(ScanProgress),
{
    let _lock = acquire_write_lock(paths)?;
    recover_ordinary_write_batch_unlocked(paths)?;
    scan_inventory(paths, mode, on_progress, None, &HashMap::new(), stop)
}

/// Scans without acquiring the vault write lock.
///
/// Callers must already hold [`crate::write_lock::WriteLockGuard`].
pub fn scan_vault_unlocked(paths: &VaultPaths, mode: ScanMode) -> Result<ScanSummary, ScanError> {
    let mut noop = |_| {};
    scan_vault_unlocked_with_progress(paths, mode, &mut noop)
}

#[allow(clippy::too_many_lines)]
/// Scans with progress without acquiring the vault write lock.
///
/// Callers must already hold [`crate::write_lock::WriteLockGuard`].
pub fn scan_vault_unlocked_with_progress<F>(
    paths: &VaultPaths,
    mode: ScanMode,
    on_progress: &mut F,
) -> Result<ScanSummary, ScanError>
where
    F: FnMut(ScanProgress),
{
    recover_ordinary_write_batch_unlocked(paths)?;
    scan_inventory(paths, mode, on_progress, None, &HashMap::new(), &|| false)
}

/// Incremental scan that carries explicit rename hints from a Vulcan move.
///
/// `renames` maps each new vault-relative path to the path it replaced. A hinted pair keeps the
/// cached document identity even when the move also rewrote the note's own links. Callers must
/// already hold [`crate::write_lock::WriteLockGuard`].
pub(crate) fn scan_vault_unlocked_with_renames(
    paths: &VaultPaths,
    renames: &HashMap<String, String>,
) -> Result<ScanSummary, ScanError> {
    scan_inventory(
        paths,
        ScanMode::Incremental,
        &mut |_| {},
        None,
        renames,
        &|| false,
    )
}

/// Incremental scan of vault-relative paths the caller just wrote. Updates
/// of already indexed documents skip discovery; creates, deletes, renames,
/// and uncertain paths fall back to ordinary discovery. Callers must already
/// hold [`crate::write_lock::WriteLockGuard`].
pub fn scan_vault_paths_unlocked(
    paths: &VaultPaths,
    changed: &BTreeSet<String>,
) -> Result<ScanSummary, ScanError> {
    scan_vault_paths_unlocked_with_renames(paths, changed, &HashMap::new())
}

/// [`scan_vault_paths_unlocked`] with rename hints (destination to source),
/// so a moved document keeps its identity and incoming links.
#[allow(clippy::implicit_hasher)]
pub fn scan_vault_paths_unlocked_with_renames(
    paths: &VaultPaths,
    changed: &BTreeSet<String>,
    renames: &HashMap<String, String>,
) -> Result<ScanSummary, ScanError> {
    let recovered = recover_ordinary_write_batch_unlocked(paths)?;
    scan_inventory(
        paths,
        ScanMode::Incremental,
        &mut |_| {},
        recovered.is_none().then_some(changed),
        renames,
        &|| false,
    )
}

/// Update known files directly. Structural/ignore changes and uncertain paths
/// use ordinary discovery so ignored files and deleted subtrees stay correct.
pub(crate) fn scan_watched_paths(
    paths: &VaultPaths,
    changed: &BTreeSet<String>,
) -> Result<ScanSummary, ScanError> {
    let _lock = acquire_write_lock(paths)?;
    let recovered = recover_ordinary_write_batch_unlocked(paths)?;
    scan_inventory(
        paths,
        ScanMode::Incremental,
        &mut |_| {},
        recovered.is_none().then_some(changed),
        &HashMap::new(),
        &|| false,
    )
}

#[allow(clippy::too_many_lines)]
fn scan_inventory<F>(
    paths: &VaultPaths,
    mode: ScanMode,
    on_progress: &mut F,
    changed: Option<&BTreeSet<String>>,
    rename_hints: &HashMap<String, String>,
    stop: &dyn Fn() -> bool,
) -> Result<ScanSummary, ScanError>
where
    F: FnMut(ScanProgress),
{
    // Repair the vault before indexing it: a move or refactor interrupted by a crash would
    // otherwise be indexed half-rewritten. A move whose file changes all landed contributes
    // its rename hints instead, and its journal is cleared once this scan succeeds.
    let recovery = crate::rewrite_journal::recover_interrupted_rewrites(paths)
        .map_err(|error| ScanError::Io(std::io::Error::other(error.to_string())))?;
    let mut rename_hints = rename_hints.clone();
    let completes_applied_move = match recovery {
        crate::rewrite_journal::RewriteRecovery::Applied { renames } => {
            for (destination_path, source_path) in renames {
                rename_hints.entry(destination_path).or_insert(source_path);
            }
            true
        }
        _ => false,
    };
    let config = load_vault_config(paths).config;
    let mut database = CacheDatabase::open(paths)?;
    let targeted = changed
        .map(|changed| watched_inventory(paths, database.connection(), changed))
        .transpose()?
        .flatten();
    let (discovered, existing) = match targeted {
        Some(inventory) => inventory,
        None => (
            discover_files(paths.vault_root())?,
            load_cached_documents(database.connection())?,
        ),
    };
    emit_scan_progress(
        on_progress,
        ScanProgress {
            mode,
            phase: ScanPhase::PreparingFiles,
            discovered: discovered.len(),
            processed: 0,
            added: 0,
            updated: 0,
            unchanged: 0,
            deleted: 0,
        },
    );
    let current_paths = discovered
        .iter()
        .map(|file| file.relative_path.clone())
        .collect::<HashSet<_>>();
    let deleted_paths = existing
        .keys()
        .filter(|path| !current_paths.contains(*path))
        .cloned()
        .collect::<Vec<_>>();

    // A scan into an empty cache writes it through a rollback journal, once,
    // instead of through the WAL and its checkpoint (QRY.10).
    let summary = database.with_journal_for_first_fill(|database| {
        Ok::<_, ScanError>(match mode {
            ScanMode::Full => {
                let discovered_count = discovered.len();
                let deleted_count = deleted_paths.len();
                let prepared = prepare_full_scan_documents(&discovered, &config)?;
                if stop() {
                    return Err(ScanError::Cancelled);
                }
                // Disable FK checks for the bulk insert phase.  FK integrity is guaranteed
                // because documents are inserted before all derived rows (headings, links,
                // tags, etc.) within the same transaction.  The pragma must be set outside
                // the transaction.
                database.set_foreign_keys(false).map_err(ScanError::Cache)?;
                let rebuild_result =
                    database.rebuild_with(|transaction| -> Result<ScanSummary, ScanError> {
                        // Disable FTS triggers — we'll rebuild the index in one pass at the end.
                        drop_fts_triggers(transaction)?;
                        emit_scan_progress(
                            on_progress,
                            ScanProgress {
                                mode,
                                phase: ScanPhase::ScanningFiles,
                                discovered: discovered_count,
                                processed: 0,
                                added: 0,
                                updated: 0,
                                unchanged: 0,
                                deleted: deleted_count,
                            },
                        );
                        for (index, prepared_document) in prepared.iter().enumerate() {
                            if stop() {
                                return Err(ScanError::Cancelled);
                            }
                            let id = Ulid::new().to_string();
                            apply_prepared_full_scan_document(
                                transaction,
                                &config,
                                &id,
                                prepared_document,
                            )?;
                            emit_scan_progress(
                                on_progress,
                                ScanProgress {
                                    mode,
                                    phase: ScanPhase::ScanningFiles,
                                    discovered: discovered_count,
                                    processed: index + 1,
                                    added: index + 1,
                                    updated: 0,
                                    unchanged: 0,
                                    deleted: deleted_count,
                                },
                            );
                        }
                        // The rebuild suspends the row triggers that maintain
                        // `note_query`; link resolution below reads it.
                        crate::cache::rebuild_note_store(transaction)?;
                        emit_scan_progress(
                            on_progress,
                            ScanProgress {
                                mode,
                                phase: ScanPhase::RefreshingPropertyCatalog,
                                discovered: discovered_count,
                                processed: discovered_count,
                                added: discovered_count,
                                updated: 0,
                                unchanged: 0,
                                deleted: deleted_count,
                            },
                        );
                        rebuild_property_catalog(transaction, &config.property_types)?;
                        sync_property_catalog_config(transaction, &config)?;
                        emit_scan_progress(
                            on_progress,
                            ScanProgress {
                                mode,
                                phase: ScanPhase::ResolvingLinks,
                                discovered: discovered_count,
                                processed: discovered_count,
                                added: discovered_count,
                                updated: 0,
                                unchanged: 0,
                                deleted: deleted_count,
                            },
                        );
                        resolve_all_links(transaction, config.link_resolution)?;
                        resolve_silverbullet_links(transaction, &config, true)?;
                        rebuild_fts_index(transaction)?;
                        restore_fts_triggers(transaction)?;
                        // Durable link decisions join the same commit, so a reader
                        // never sees the rebuilt cache without them.
                        crate::link_feedback::restore(paths, transaction)?;
                        // Foreign keys are off during a rebuild, so recount every source.
                        crate::graph_confidence::recompute_all(transaction)?;
                        crate::scan_journal::record_reconcile(transaction)?;
                        crate::cache::advance_note_store_clock(transaction)?;

                        Ok(ScanSummary {
                            mode,
                            discovered: discovered_count,
                            added: discovered_count,
                            updated: 0,
                            unchanged: 0,
                            deleted: deleted_count,
                            extraction_failures: prepared
                                .iter()
                                .filter_map(|document| match &document.derived {
                                    PreparedDerivedContent::Attachment(attachment) => {
                                        attachment.failure_for(&document.file)
                                    }
                                    _ => None,
                                })
                                .collect(),
                        })
                    });
                // Restore FK checks regardless of rebuild outcome.
                let _ = database.set_foreign_keys(true);
                let summary = rebuild_result?;
                emit_scan_progress(
                    on_progress,
                    ScanProgress {
                        mode,
                        phase: ScanPhase::Completed,
                        discovered: summary.discovered,
                        processed: summary.discovered,
                        added: summary.added,
                        updated: summary.updated,
                        unchanged: summary.unchanged,
                        deleted: summary.deleted,
                    },
                );
                crate::history::record_scan_checkpoint(database.connection())?;
                summary
            }
            ScanMode::Incremental => {
                let result = database.with_transaction(
                    |transaction| -> Result<IncrementalScanResult, ScanError> {
                        let result = apply_incremental_scan(
                            transaction,
                            &config,
                            &discovered,
                            &existing,
                            &deleted_paths,
                            &rename_hints,
                            mode,
                            on_progress,
                            stop,
                        )?;
                        // Follow renames in durable feedback before the cache commits them. If the
                        // commit then fails, the files are still at their new paths on disk and the
                        // next scan re-detects the same renames, so the two cannot drift apart.
                        crate::link_feedback::rename_paths(paths, &result.renamed)?;
                        let catalog_config_changed =
                            sync_property_catalog_config(transaction, &config)?;
                        if result.requires_property_catalog_refresh || catalog_config_changed {
                            emit_scan_progress(
                                on_progress,
                                ScanProgress {
                                    mode,
                                    phase: ScanPhase::RefreshingPropertyCatalog,
                                    discovered: result.summary.discovered,
                                    processed: result.summary.discovered,
                                    added: result.summary.added,
                                    updated: result.summary.updated,
                                    unchanged: result.summary.unchanged,
                                    deleted: result.summary.deleted,
                                },
                            );
                            if catalog_config_changed {
                                // Configured-type changes also remove obsolete zero-use
                                // declarations, including keys absent from every note.
                                rebuild_property_catalog(transaction, &config.property_types)?;
                            } else {
                                // Apply each changed note's usage difference: the counts a
                                // rebuild would produce, without recounting unchanged notes.
                                apply_property_catalog_deltas(
                                    transaction,
                                    &result.property_catalog_deltas,
                                    &config.property_types,
                                )?;
                            }
                        }
                        if result.requires_link_resolution {
                            emit_scan_progress(
                                on_progress,
                                ScanProgress {
                                    mode,
                                    phase: ScanPhase::ResolvingLinks,
                                    discovered: result.summary.discovered,
                                    processed: result.summary.discovered,
                                    added: result.summary.added,
                                    updated: result.summary.updated,
                                    unchanged: result.summary.unchanged,
                                    deleted: result.summary.deleted,
                                },
                            );
                            // A target-pool change can only alter links that share a
                            // resolution key with an old or new target identity.
                            let mut documents = result.changed_document_ids.clone();
                            if result.target_pool_changed {
                                documents.extend(documents_with_link_keys(
                                    transaction,
                                    &result.target_keys,
                                )?);
                                documents.sort();
                                documents.dedup();
                            }
                            resolve_changed_links(transaction, config.link_resolution, &documents)?;
                        }
                        resolve_silverbullet_links(
                            transaction,
                            &config,
                            result.requires_link_resolution,
                        )?;
                        if result.requires_fts_rebuild {
                            rebuild_fts_index(transaction)?;
                            restore_fts_triggers(transaction)?;
                        }
                        // Everything a reader sees changes in this one commit: rows,
                        // link resolution, durable link decisions, and the clock.
                        if result.summary.added > 0
                            || result.summary.updated > 0
                            || result.summary.deleted > 0
                        {
                            crate::link_feedback::restore(paths, transaction)?;
                            crate::cache::advance_note_store_clock(transaction)?;
                        }
                        crate::graph_confidence::recompute_dirty(transaction)?;
                        crate::scan_journal::record(transaction, &result.journal)?;
                        emit_scan_progress(
                            on_progress,
                            ScanProgress {
                                mode,
                                phase: ScanPhase::Completed,
                                discovered: result.summary.discovered,
                                processed: result.summary.discovered,
                                added: result.summary.added,
                                updated: result.summary.updated,
                                unchanged: result.summary.unchanged,
                                deleted: result.summary.deleted,
                            },
                        );
                        Ok(result)
                    },
                )?;
                let has_changes = result.summary.added > 0
                    || result.summary.updated > 0
                    || result.summary.deleted > 0;
                if has_changes {
                    crate::history::record_scan_checkpoint_incremental(
                        database.connection(),
                        &result.changed_document_ids,
                    )?;
                }
                result.summary
            }
        })
    })?;
    if completes_applied_move {
        crate::rewrite_journal::remove_journal(paths)?;
    }
    Ok(summary)
}

/// Whether the note store is provably current (QRY.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteStoreFreshness {
    /// An incremental scan would add, update, and delete nothing.
    Fresh,
    /// A scan is needed; the reason names the first difference found.
    Stale(String),
}

/// Prove without writing that an incremental scan would change nothing:
/// no recovery journal is pending, the scanned configuration is unchanged,
/// the walked files are exactly the indexed ones, and every file's stat
/// fingerprint and expected parser version match its `note_query` row. Uses
/// the scan's own discovery, so ignore rules and file kinds agree. Two
/// writes within one timestamp tick that keep a file's size and inode are
/// indistinguishable ([`crate::fingerprint::scan_fingerprint`]); on Windows
/// the proof trusts what the scan trusts there, and on platforms without
/// scan fingerprints the store is never proven fresh.
pub fn prove_note_store_fresh(paths: &VaultPaths) -> Result<NoteStoreFreshness, ScanError> {
    let stale = |reason: &str| Ok(NoteStoreFreshness::Stale(reason.to_string()));
    if !paths.cache_db().exists() {
        return stale("no cache");
    }
    if crate::rewrite_journal::journal_exists(paths)? {
        return stale("an interrupted move or refactor awaits recovery");
    }
    if crate::ordinary_write::ensure_no_pending_ordinary_write_batch(paths).is_err() {
        return stale("an ordinary write batch awaits recovery");
    }
    let config = crate::load_vault_config(paths).config;
    // Reading the indexed fingerprints and walking the vault are independent
    // and take about the same time at 100K notes, so they overlap.
    let (indexed, discovered) = std::thread::scope(|scope| {
        let indexed = scope.spawn(|| indexed_fingerprints(paths, &config));
        let discovered = discover_files(paths.vault_root());
        let indexed = indexed
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        (indexed, discovered)
    });
    let Some(indexed) = indexed? else {
        return stale("configured property types changed");
    };
    let discovered = discovered?;
    if discovered.len() != indexed.len() {
        return stale("files were added or removed");
    }
    for file in &discovered {
        let Some((fingerprint, version)) = indexed.get(&file.relative_path) else {
            return stale("files were added or renamed");
        };
        let Some(current) = &file.stat_fingerprint else {
            return stale("this platform records no stat fingerprints");
        };
        if fingerprint.as_deref() != Some(current.as_slice()) {
            return stale("a file changed");
        }
        if *version != document_index_version(file.kind, &file.relative_path, &config) {
            return stale("indexing rules changed");
        }
    }
    Ok(NoteStoreFreshness::Fresh)
}

/// Each indexed path's stat fingerprint and parser version, or `None` when
/// the configured property types differ from the ones the index was built
/// with.
#[allow(clippy::type_complexity)]
fn indexed_fingerprints(
    paths: &VaultPaths,
    config: &crate::config::VaultConfig,
) -> Result<Option<HashMap<String, (Option<Vec<u8>>, u32)>>, ScanError> {
    let database = CacheDatabase::open(paths)?;
    let connection = database.connection();
    let signature = serde_json::to_string(&config.property_types)
        .map_err(|error| ScanError::Io(std::io::Error::other(error)))?;
    let recorded: Option<String> = connection
        .query_row(
            "SELECT value FROM meta WHERE key = 'property_catalog_config'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if recorded.as_ref() != Some(&signature) {
        return Ok(None);
    }
    let mut statement =
        connection.prepare("SELECT path, stat_fingerprint, parser_version FROM note_query")?;
    let indexed = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                (row.get::<_, Option<Vec<u8>>>(1)?, row.get::<_, u32>(2)?),
            ))
        })?
        .collect::<Result<HashMap<_, _>, _>>()?;
    Ok(Some(indexed))
}

type ScanInventory = (Vec<DiscoveredFile>, HashMap<String, CachedDocument>);

fn watched_inventory(
    paths: &VaultPaths,
    connection: &Connection,
    changed: &BTreeSet<String>,
) -> Result<Option<ScanInventory>, ScanError> {
    if changed.is_empty() {
        return Ok(None);
    }
    let mut statement = connection.prepare("SELECT id, file_size, file_mtime, content_hash, parser_version, file_ctime, stat_fingerprint FROM documents WHERE path = ?1")?;
    let mut files = Vec::new();
    let mut cached = HashMap::new();
    let root = fs::canonicalize(paths.vault_root())?;
    for relative in changed {
        let path = Path::new(relative);
        if path
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
            || path
                .components()
                .any(|part| part.as_os_str().to_string_lossy().starts_with('.'))
        {
            return Ok(None);
        }
        let document = statement
            .query_row([relative], |row| {
                Ok(CachedDocument {
                    id: row.get(0)?,
                    file_size: row.get(1)?,
                    file_mtime: row.get(2)?,
                    file_ctime: row.get(5)?,
                    stat_fingerprint: row.get(6)?,
                    content_hash: row.get(3)?,
                    parser_version: row.get(4)?,
                })
            })
            .optional()?;
        let absolute_path = root.join(path);
        let metadata = match fs::symlink_metadata(&absolute_path) {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // A deleted indexed file: listed without a discovered file,
                // the scan removes it. A missing unindexed path may be a
                // deleted directory, whose files only discovery can remove.
                let Some(document) = document else {
                    return Ok(None);
                };
                cached.insert(relative.clone(), document);
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        if fs::canonicalize(&absolute_path)? != absolute_path {
            return Ok(None);
        }
        // A new file is indexed exactly when full discovery would find it;
        // an ignored one stays out of the index as it would after a walk.
        if document.is_none() {
            match discovery_includes(&root, &absolute_path) {
                Some(true) => {}
                Some(false) => continue,
                None => return Ok(None),
            }
        }
        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .map_or_default(str::to_ascii_lowercase);
        let Some(filename) = path.file_stem().and_then(|value| value.to_str()) else {
            return Ok(None);
        };
        files.push(DiscoveredFile {
            relative_path: relative.clone(),
            filename: filename.to_string(),
            kind: detect_document_kind(path),
            extension,
            file_size: i64::try_from(metadata.len()).map_err(|_| ScanError::MetadataOverflow {
                field: "file_size",
                path: absolute_path.clone(),
            })?,
            file_mtime: system_time_to_millis(metadata.modified()?, &absolute_path)?,
            file_ctime: file_ctime_millis(&metadata, &absolute_path)?,
            stat_fingerprint: crate::fingerprint::scan_fingerprint(&metadata),
            absolute_path,
        });
        // A native write signal is evidence even when size and timestamp were
        // preserved. Hash this file rather than trusting its cached metadata.
        if let Some(mut document) = document {
            document.file_mtime = -1;
            cached.insert(relative.clone(), document);
        }
    }
    Ok(Some((files, cached)))
}

/// File that needs I/O work during incremental scan.
struct IncrementalWorkItem<'a> {
    file: &'a DiscoveredFile,
    cached: Option<&'a CachedDocument>,
}

/// Result of preparing an incremental file (parallel phase).
enum IncrementalPrepResult {
    /// Content hash unchanged — only mtime/size metadata needs updating.
    MetadataOnly { cached_id: String },
    /// Needs full reindex (content or parser version changed, or new file).
    Reindex {
        id: String,
        content_hash: Vec<u8>,
        derived: PreparedDerivedContent,
        is_new: bool,
    },
}

fn prepare_incremental_file(
    file: &DiscoveredFile,
    config: &crate::VaultConfig,
    cached: Option<&CachedDocument>,
) -> Result<IncrementalPrepResult, ScanError> {
    let current_version = document_index_version(file.kind, &file.relative_path, config);

    if let Some(cached) = cached {
        // Determine hash: reuse cached if mtime+size unchanged, otherwise read+hash.
        let (hash, content_bytes) = if cached.file_size == file.file_size
            && cached.file_mtime == file.file_mtime
            && fingerprint_matches(cached, file)
        {
            (cached.content_hash.clone(), None)
        } else {
            let bytes = fs::read(&file.absolute_path)?;
            let hash = blake3::hash(&bytes).as_bytes().to_vec();
            (hash, Some(bytes))
        };

        let needs_reindex = hash != cached.content_hash || cached.parser_version != current_version;

        if !needs_reindex {
            return Ok(IncrementalPrepResult::MetadataOnly {
                cached_id: cached.id.clone(),
            });
        }

        let derived = prepare_derived_content(file, config, content_bytes)?;
        Ok(IncrementalPrepResult::Reindex {
            id: cached.id.clone(),
            content_hash: hash,
            derived,
            is_new: false,
        })
    } else {
        let bytes = fs::read(&file.absolute_path)?;
        let content_hash = blake3::hash(&bytes).as_bytes().to_vec();
        let derived = prepare_derived_content(file, config, Some(bytes))?;
        Ok(IncrementalPrepResult::Reindex {
            id: Ulid::new().to_string(),
            content_hash,
            derived,
            is_new: true,
        })
    }
}

fn prepare_derived_content(
    file: &DiscoveredFile,
    config: &crate::VaultConfig,
    content_bytes: Option<Vec<u8>>,
) -> Result<PreparedDerivedContent, ScanError> {
    match file.kind {
        DocumentKind::Note => {
            let bytes = match content_bytes {
                Some(b) => b,
                None => fs::read(&file.absolute_path)?,
            };
            let source = decode_note_source(bytes, &file.absolute_path)?;
            Ok(PreparedDerivedContent::Note(PreparedNoteContent::new(
                file, source, config,
            )))
        }
        DocumentKind::Attachment => Ok(PreparedDerivedContent::Attachment(
            PreparedAttachment::extract(file, config),
        )),
        DocumentKind::Canvas => Ok(PreparedDerivedContent::Canvas(PreparedCanvasContent::new(
            match content_bytes {
                Some(bytes) => bytes,
                None => fs::read(&file.absolute_path)?,
            },
            config,
        ))),
        DocumentKind::Excalidraw => Ok(PreparedDerivedContent::Drawing(Box::new(
            PreparedDrawing::of_file(
                &file.relative_path,
                match content_bytes {
                    Some(bytes) => bytes,
                    None => fs::read(&file.absolute_path)?,
                },
                config,
            ),
        ))),
        DocumentKind::Base => Ok(PreparedDerivedContent::None),
    }
}

/// Configuration can add or remove zero-use declarations without changing any
/// document's observed types. Compare one indexed metadata row on normal scans;
/// a changed configuration (or a pre-optimization cache) needs one full recount.
fn sync_property_catalog_config(
    transaction: &Transaction<'_>,
    config: &crate::VaultConfig,
) -> Result<bool, ScanError> {
    let signature = serde_json::to_string(&config.property_types)
        .map_err(|error| ScanError::Io(std::io::Error::other(error)))?;
    let previous: Option<String> = transaction
        .query_row(
            "SELECT value FROM meta WHERE key = 'property_catalog_config'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if previous.as_ref() == Some(&signature) {
        return Ok(false);
    }
    transaction.execute(
        "INSERT INTO meta(key, value) VALUES ('property_catalog_config', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [&signature],
    )?;
    Ok(true)
}

/// Only catalog membership matters here, not property values. Grouping keeps
/// repeated inline fields' multiplicity and the same namespace rules as rebuild.
fn catalog_membership(
    transaction: &Transaction<'_>,
    id: &str,
) -> Result<Vec<(String, String, String, i64)>, rusqlite::Error> {
    let mut statement = transaction.prepare_cached(
        "SELECT key, value_type,
             CASE WHEN origin = 'frontmatter' THEN 'frontmatter' ELSE 'inline' END AS namespace,
             COUNT(*) FROM property_values WHERE document_id = ?1
         GROUP BY key, value_type, namespace ORDER BY key, value_type, namespace",
    )?;
    let rows = statement.query_map([id], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
    })?;
    rows.collect()
}

fn add_catalog_deltas(
    deltas: &mut BTreeMap<(String, String, String), i64>,
    membership: &[(String, String, String, i64)],
    sign: i64,
) {
    for (key, value_type, namespace, count) in membership {
        *deltas
            .entry((key.clone(), value_type.clone(), namespace.clone()))
            .or_default() += sign * count;
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn apply_incremental_scan(
    transaction: &Transaction<'_>,
    config: &crate::VaultConfig,
    discovered: &[DiscoveredFile],
    existing: &HashMap<String, CachedDocument>,
    deleted_paths: &[String],
    rename_hints: &HashMap<String, String>,
    mode: ScanMode,
    on_progress: &mut impl FnMut(ScanProgress),
    stop: &dyn Fn() -> bool,
) -> Result<IncrementalScanResult, ScanError> {
    let mut result = IncrementalScanResult {
        summary: ScanSummary {
            mode,
            discovered: discovered.len(),
            added: 0,
            updated: 0,
            unchanged: 0,
            deleted: 0,
            extraction_failures: Vec::new(),
        },
        requires_link_resolution: false,
        target_pool_changed: false,
        target_keys: crate::resolver::ResolutionKeys::default(),
        changed_document_ids: Vec::new(),
        requires_property_catalog_refresh: false,
        property_catalog_deltas: BTreeMap::new(),
        requires_fts_rebuild: false,
        renamed: Vec::new(),
        journal: Vec::new(),
    };
    emit_scan_progress(
        on_progress,
        ScanProgress {
            mode,
            phase: ScanPhase::PreparingFiles,
            discovered: discovered.len(),
            processed: 0,
            added: 0,
            updated: 0,
            unchanged: 0,
            deleted: 0,
        },
    );

    // Phase 1: Classify files into "unchanged" (skip) vs "needs work".
    // Precompute version hashes to avoid recomputing per file.
    let attachment_version = document_index_version(DocumentKind::Attachment, "", config);
    let base_version = document_index_version(DocumentKind::Base, "", config);
    let canvas_version = document_index_version(DocumentKind::Canvas, "", config);
    let drawing_version = document_index_version(DocumentKind::Excalidraw, "", config);

    let mut work_items: Vec<IncrementalWorkItem<'_>> = Vec::new();
    for file in discovered {
        let expected_version = match file.kind {
            // Notes in SilverBullet space folders carry their own version.
            DocumentKind::Note => {
                document_index_version(DocumentKind::Note, &file.relative_path, config)
            }
            DocumentKind::Attachment => attachment_version,
            DocumentKind::Base => base_version,
            DocumentKind::Canvas => canvas_version,
            DocumentKind::Excalidraw => drawing_version,
        };
        match existing.get(&file.relative_path) {
            Some(cached)
                if cached.file_size == file.file_size
                    && cached.file_mtime == file.file_mtime
                    && cached.file_ctime == Some(file.file_ctime)
                    && fingerprint_matches(cached, file)
                    && cached.parser_version == expected_version =>
            {
                result.summary.unchanged += 1;
            }
            Some(cached) => {
                work_items.push(IncrementalWorkItem {
                    file,
                    cached: Some(cached),
                });
            }
            None => {
                work_items.push(IncrementalWorkItem { file, cached: None });
            }
        }
    }

    // Rename matching needs global uniqueness, but only hashes of new files,
    // never their parsed contents. Ordinary edits need no extra reads here.
    let rename_hashes = work_items
        .iter()
        .map(|item| {
            if deleted_paths.is_empty() || item.cached.is_some() {
                Ok(None)
            } else {
                fs::read(&item.file.absolute_path)
                    .map(|bytes| Some(blake3::hash(&bytes).as_bytes().to_vec()))
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    let renamed_from = match_renamed_documents(
        &work_items,
        &rename_hashes,
        existing,
        deleted_paths,
        rename_hints,
    );
    let renamed_paths = renamed_from
        .iter()
        .flatten()
        .cloned()
        .collect::<HashSet<_>>();

    // Phase 3: Apply all changes sequentially within the transaction.
    // For bulk changes, drop FTS triggers and rebuild the index in one pass at the end.
    // For small changes, keep triggers active so FTS updates happen incrementally per row.
    let total_changes = work_items.len() + deleted_paths.len();
    if total_changes >= FTS_BULK_THRESHOLD {
        drop_fts_triggers(transaction)?;
        result.requires_fts_rebuild = true;
    }
    emit_scan_progress(
        on_progress,
        ScanProgress {
            mode,
            phase: ScanPhase::ScanningFiles,
            discovered: discovered.len(),
            processed: result.summary.unchanged,
            added: 0,
            updated: 0,
            unchanged: result.summary.unchanged,
            deleted: 0,
        },
    );

    let batch_size = full_scan_prepare_batch_size();
    for (batch_index, batch) in work_items.chunks(batch_size).enumerate() {
        // Stopping rolls the surrounding transaction back.
        if stop() {
            return Err(ScanError::Cancelled);
        }
        // Apply and drop this batch before parsing the next. The surrounding
        // transaction still rolls every batch back on a later read/parse error.
        let prepared = batch
            .par_iter()
            .map(|item| prepare_incremental_file(item.file, config, item.cached))
            .collect::<Result<Vec<_>, _>>()?;
        for (index, (item, mut prep)) in batch.iter().zip(prepared).enumerate() {
            let offset = batch_index * batch_size + index;
            let renamed_from = &renamed_from[offset];
            if let IncrementalPrepResult::Reindex {
                id,
                is_new,
                content_hash,
                ..
            } = &mut prep
            {
                if rename_hashes[offset]
                    .as_ref()
                    .is_some_and(|hash| hash != content_hash)
                {
                    return Err(ScanError::Io(std::io::Error::other(format!(
                        "file changed during rename detection: {}",
                        item.file.relative_path
                    ))));
                }
                if let Some(old_path) = renamed_from {
                    id.clone_from(&existing[old_path].id);
                    *is_new = false;
                }
            }
            if let (Some(old_path), IncrementalPrepResult::Reindex { id, .. }) =
                (renamed_from, &prep)
            {
                extend_target_keys(&mut result.target_keys, transaction, id)?;
                rename_document_path(transaction, id, old_path, item.file)?;
                result
                    .renamed
                    .push((old_path.clone(), item.file.relative_path.clone()));
                result.journal.push((
                    old_path.clone(),
                    crate::scan_journal::ScanChangeStatus::Deleted,
                ));
                // A rename with unchanged content is not reindexed below.
                result.journal.push((
                    item.file.relative_path.clone(),
                    crate::scan_journal::ScanChangeStatus::Updated,
                ));
                result.requires_link_resolution = true;
                result.target_pool_changed = true;
            }
            match prep {
                IncrementalPrepResult::MetadataOnly { cached_id } => {
                    update_document_metadata(transaction, &cached_id, item.file)?;
                    result.summary.unchanged += 1;
                }
                IncrementalPrepResult::Reindex {
                    id,
                    content_hash,
                    derived,
                    is_new,
                } => {
                    let current_version =
                        document_index_version(item.file.kind, &item.file.relative_path, config);
                    let mut aliases_changed_here = false;
                    insert_or_update_document(
                        transaction,
                        &id,
                        item.file,
                        &content_hash,
                        match &derived {
                            PreparedDerivedContent::Note(note) => {
                                note.parsed.raw_frontmatter.as_deref()
                            }
                            PreparedDerivedContent::Attachment(_)
                            | PreparedDerivedContent::Canvas(_)
                            | PreparedDerivedContent::Drawing(_)
                            | PreparedDerivedContent::None => None,
                        },
                        match &derived {
                            PreparedDerivedContent::Note(note) => note.periodic.as_ref(),
                            PreparedDerivedContent::Attachment(_)
                            | PreparedDerivedContent::Canvas(_)
                            | PreparedDerivedContent::Drawing(_)
                            | PreparedDerivedContent::None => None,
                        },
                        current_version,
                    )?;
                    match &derived {
                        PreparedDerivedContent::Note(note) => {
                            // Aliases are resolution targets for links in *other* notes, so an
                            // alias change on an existing note invalidates the whole target pool.
                            aliases_changed_here =
                                !is_new && aliases_changed(transaction, &id, &note.parsed.aliases)?;
                            if aliases_changed_here {
                                result.target_pool_changed = true;
                                extend_target_keys(&mut result.target_keys, transaction, &id)?;
                            }
                            let previous_properties = catalog_membership(transaction, &id)?;
                            replace_derived_rows(
                                transaction,
                                &id,
                                &item.file.relative_path,
                                &item.file.filename,
                                is_new,
                                config,
                                note,
                            )?;
                            result.requires_link_resolution = true;
                            let current_properties = catalog_membership(transaction, &id)?;
                            if previous_properties != current_properties {
                                result.requires_property_catalog_refresh = true;
                                add_catalog_deltas(
                                    &mut result.property_catalog_deltas,
                                    &previous_properties,
                                    -1,
                                );
                                add_catalog_deltas(
                                    &mut result.property_catalog_deltas,
                                    &current_properties,
                                    1,
                                );
                            }
                        }
                        PreparedDerivedContent::Attachment(attachment) => {
                            replace_attachment_rows(
                                transaction,
                                &id,
                                &item.file.filename,
                                is_new,
                                attachment,
                            )?;
                            result
                                .summary
                                .extraction_failures
                                .extend(attachment.failure_for(item.file));
                        }
                        PreparedDerivedContent::Canvas(canvas) => {
                            replace_canvas_rows(
                                transaction,
                                &id,
                                &item.file.relative_path,
                                &item.file.filename,
                                is_new,
                                canvas,
                            )?;
                            result.requires_link_resolution = true;
                        }
                        PreparedDerivedContent::Drawing(drawing) => {
                            replace_drawing_rows(
                                transaction,
                                &id,
                                &item.file.relative_path,
                                &item.file.filename,
                                is_new,
                                drawing,
                            )?;
                            result.requires_link_resolution = true;
                        }
                        PreparedDerivedContent::None => {}
                    }
                    // New identities: added, renamed, or with changed aliases
                    // (the old ones were recorded before the change).
                    if is_new || renamed_from.is_some() || aliases_changed_here {
                        extend_target_keys(&mut result.target_keys, transaction, &id)?;
                    }
                    result.changed_document_ids.push(id);
                    result.journal.push((
                        item.file.relative_path.clone(),
                        if is_new {
                            crate::scan_journal::ScanChangeStatus::Added
                        } else {
                            crate::scan_journal::ScanChangeStatus::Updated
                        },
                    ));
                    if is_new {
                        result.summary.added += 1;
                        result.requires_link_resolution = true;
                        result.target_pool_changed = true;
                        result.requires_property_catalog_refresh |=
                            matches!(item.file.kind, DocumentKind::Note);
                    } else {
                        result.summary.updated += 1;
                    }
                }
            }

            emit_scan_progress(
                on_progress,
                ScanProgress {
                    mode,
                    phase: ScanPhase::ScanningFiles,
                    discovered: discovered.len(),
                    processed: result.summary.unchanged
                        + result.summary.added
                        + result.summary.updated,
                    added: result.summary.added,
                    updated: result.summary.updated,
                    unchanged: result.summary.unchanged,
                    deleted: result.summary.deleted,
                },
            );
        }
    }

    for path in deleted_paths {
        if stop() {
            return Err(ScanError::Cancelled);
        }
        if renamed_paths.contains(path) {
            continue;
        }
        if let Some(cached) = existing.get(path) {
            result.changed_document_ids.push(cached.id.clone());
            extend_target_keys(&mut result.target_keys, transaction, &cached.id)?;
            add_catalog_deltas(
                &mut result.property_catalog_deltas,
                &catalog_membership(transaction, &cached.id)?,
                -1,
            );
            delete_document(transaction, &cached.id)?;
            result
                .journal
                .push((path.clone(), crate::scan_journal::ScanChangeStatus::Deleted));
            result.requires_link_resolution = true;
            result.target_pool_changed = true;
            result.requires_property_catalog_refresh = true;
            result.summary.deleted += 1;
            emit_scan_progress(
                on_progress,
                ScanProgress {
                    mode,
                    phase: ScanPhase::ScanningFiles,
                    discovered: discovered.len(),
                    processed: discovered.len(),
                    added: result.summary.added,
                    updated: result.summary.updated,
                    unchanged: result.summary.unchanged,
                    deleted: result.summary.deleted,
                },
            );
        }
    }

    Ok(result)
}

/// Pairs newly discovered files with deleted cached documents that they replace.
///
/// An explicit hint (new path -> old path) always wins when the old path really disappeared and
/// has the same extension. Otherwise a new file inherits a deleted document's identity only when
/// the content hash and extension match exactly one deleted document and exactly one new file,
/// so duplicated or empty files never merge identities by guesswork. The returned
/// vector gives each work item's old path without retaining parsed documents.
fn match_renamed_documents(
    work_items: &[IncrementalWorkItem<'_>],
    hashes: &[Option<Vec<u8>>],
    existing: &HashMap<String, CachedDocument>,
    deleted_paths: &[String],
    rename_hints: &HashMap<String, String>,
) -> Vec<Option<String>> {
    let mut renamed_from = vec![None; work_items.len()];
    if deleted_paths.is_empty() {
        return renamed_from;
    }
    let mut available = deleted_paths
        .iter()
        .filter(|path| existing.contains_key(*path))
        .cloned()
        .collect::<HashSet<_>>();
    let extension_of = |path: &str| {
        Path::new(path)
            .extension()
            .map_or_default(|extension| extension.to_string_lossy().to_ascii_lowercase())
    };
    let is_new_file = |index: usize| work_items[index].cached.is_none() && hashes[index].is_some();

    for index in 0..work_items.len() {
        if !is_new_file(index) {
            continue;
        }
        let file = work_items[index].file;
        if let Some(old_path) = rename_hints.get(&file.relative_path) {
            if available.contains(old_path)
                && extension_of(old_path) == file.extension.to_ascii_lowercase()
            {
                available.remove(old_path);
                renamed_from[index] = Some(old_path.clone());
            }
        }
    }

    let mut deleted_by_hash: HashMap<(&[u8], String), Vec<&String>> = HashMap::new();
    // Empty files carry no identifying content, so they never inherit an identity by hash.
    for path in &available {
        let cached = &existing[path];
        if cached.file_size == 0 {
            continue;
        }
        deleted_by_hash
            .entry((cached.content_hash.as_slice(), extension_of(path)))
            .or_default()
            .push(path);
    }
    let mut new_by_hash: HashMap<(Vec<u8>, String), Vec<usize>> = HashMap::new();
    for index in 0..work_items.len() {
        if renamed_from[index].is_some()
            || !is_new_file(index)
            || work_items[index].file.file_size == 0
        {
            continue;
        }
        if let Some(content_hash) = &hashes[index] {
            new_by_hash
                .entry((
                    content_hash.clone(),
                    work_items[index].file.extension.to_ascii_lowercase(),
                ))
                .or_default()
                .push(index);
        }
    }
    for ((hash, extension), indexes) in new_by_hash {
        let [index] = indexes.as_slice() else {
            continue;
        };
        if let Some([old_path]) = deleted_by_hash
            .get(&(hash.as_slice(), extension))
            .map(Vec::as_slice)
        {
            renamed_from[*index] = Some((*old_path).clone());
        }
    }

    renamed_from
}

fn rename_document_path(
    transaction: &Transaction<'_>,
    id: &str,
    old_path: &str,
    file: &DiscoveredFile,
) -> Result<(), ScanError> {
    transaction.execute(
        "UPDATE documents SET path = ?2, filename = ?3, extension = ?4 WHERE id = ?1 AND path = ?5",
        params![
            id,
            file.relative_path,
            file.filename,
            file.extension,
            old_path
        ],
    )?;
    Ok(())
}

fn emit_scan_progress(on_progress: &mut impl FnMut(ScanProgress), progress: ScanProgress) {
    on_progress(progress);
}

/// `.gitignore` rules from the directories between an enclosing Git work-tree
/// root and a vault nested below it, such as the repository root of an MkDocs
/// site whose vault is `docs/`. The vault's own ignore files are handled by
/// the directory walker; these cover the ancestors it does not read.
struct AncestorGitIgnores {
    /// Canonical vault root that the matchers' roots are ancestors of.
    canonical_root: PathBuf,
    /// Matchers ordered from the vault's parent up to the work-tree root, so
    /// the deepest ignore file decides first as in Git.
    matchers: Vec<ignore::gitignore::Gitignore>,
}

impl AncestorGitIgnores {
    fn for_vault(vault_root: &Path) -> Self {
        let canonical_root = fs::canonicalize(vault_root).unwrap_or_else(|_| vault_root.into());
        let mut matchers = Vec::new();
        if let Some(work_tree) = crate::vault_discovery::enclosing_git_work_tree(&canonical_root) {
            for directory in canonical_root
                .ancestors()
                .skip(1)
                .take_while(|directory| directory.starts_with(&work_tree))
            {
                let path = directory.join(".gitignore");
                if path.is_file() {
                    let (matcher, _) = ignore::gitignore::Gitignore::new(path);
                    if !matcher.is_empty() {
                        matchers.push(matcher);
                    }
                }
            }
        }
        Self {
            canonical_root,
            matchers,
        }
    }

    fn is_empty(&self) -> bool {
        self.matchers.is_empty()
    }

    /// Only paths inside the vault are matched: a vault directory that the
    /// enclosing repository ignores as a whole is still indexed.
    fn is_ignored(&self, walk_root: &Path, path: &Path, is_dir: bool) -> bool {
        let Ok(relative) = path.strip_prefix(walk_root) else {
            return false;
        };
        if relative.as_os_str().is_empty() {
            return false;
        }
        let candidate = self.canonical_root.join(relative);
        self.matchers
            .iter()
            .map(|matcher| matcher.matched(&candidate, is_dir))
            .find(|matched| !matched.is_none())
            .is_some_and(|matched| matched.is_ignore())
    }
}

/// The vault walk discovery uses: hidden files, `.gitignore` and `.ignore`
/// files, and ignore files above the vault. With `only`, the walk descends
/// solely into that path's ancestors, so it yields `only` exactly when a full
/// walk would, after reading just those directories.
fn vault_walker(vault_root: &Path, only: Option<PathBuf>) -> WalkBuilder {
    let mut builder = WalkBuilder::new(vault_root);
    builder.hidden(true);
    builder.git_ignore(true);
    builder.git_global(false);
    builder.git_exclude(false);
    builder.parents(false);
    builder.require_git(false);
    let ancestor_ignores = AncestorGitIgnores::for_vault(vault_root);
    let data_templates = load_vault_config(&VaultPaths::new(vault_root))
        .config
        .data_templates;
    let walk_root = vault_root.to_path_buf();
    builder.filter_entry(move |entry| {
        if only
            .as_ref()
            .is_some_and(|target| !target.starts_with(entry.path()))
        {
            return false;
        }
        let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
        if is_data_template_entry(&data_templates, &walk_root, entry.path(), is_dir) {
            return false;
        }
        ancestor_ignores.is_empty()
            || !ancestor_ignores.is_ignored(&walk_root, entry.path(), is_dir)
    });
    builder
}

/// Data templates (`*.knap.md`, `*.knap`, and the `[data_templates]` folder)
/// are not notes: their `{{ }}` and `{% %}` text would be noise in search,
/// links, and tasks (`docs/design/knap.md` §6, open question 1).
fn is_data_template_entry(
    config: &crate::config::DataTemplatesConfig,
    walk_root: &Path,
    path: &Path,
    is_dir: bool,
) -> bool {
    let Ok(relative) = path.strip_prefix(walk_root) else {
        return false;
    };
    if relative.as_os_str().is_empty() {
        return false;
    }
    let relative = normalize_relative_path(relative);
    if is_dir {
        config.folder_path() == Some(relative.as_str())
    } else {
        crate::data_templates::is_data_template_path(config, &relative)
    }
}

/// The vault-relative paths of the Markdown notes discovery would include
/// whose size is `len`, sorted: a cheap first cut for finding a note by its
/// content without reading every file. Unreadable entries are skipped.
#[must_use]
pub fn notes_with_len(vault_root: &Path, len: u64) -> Vec<String> {
    let mut found: Vec<String> = vault_walker(vault_root, None)
        .build()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .filter(|entry| detect_document_kind(entry.path()) == DocumentKind::Note)
        .filter(|entry| entry.metadata().is_ok_and(|metadata| metadata.len() == len))
        .filter_map(|entry| {
            entry
                .path()
                .strip_prefix(vault_root)
                .ok()
                .map(normalize_relative_path)
        })
        .collect();
    found.sort();
    found
}

/// Whether full discovery would include the file at `absolute`; `None` when
/// the walk fails, so the caller falls back to full discovery.
fn discovery_includes(vault_root: &Path, absolute: &Path) -> Option<bool> {
    for entry in vault_walker(vault_root, Some(absolute.to_path_buf())).build() {
        let entry = entry.ok()?;
        if entry.path() == absolute {
            return Some(entry.file_type().is_some_and(|kind| kind.is_file()));
        }
    }
    Some(false)
}

#[allow(clippy::too_many_lines)]
fn discover_files(vault_root: &Path) -> Result<Vec<DiscoveredFile>, ScanError> {
    let builder = vault_walker(vault_root, None);

    let files = std::sync::Mutex::new(Vec::new());
    let first_error = std::sync::Mutex::new(None::<ScanError>);

    builder.build_parallel().run(|| {
        let files = &files;
        let first_error = &first_error;
        Box::new(move |entry| {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    let mut guard = first_error
                        .lock()
                        .expect("error lock should not be poisoned");
                    if guard.is_none() {
                        *guard = Some(ScanError::Ignore(err));
                    }
                    return ignore::WalkState::Continue;
                }
            };
            let Some(file_type) = entry.file_type() else {
                return ignore::WalkState::Continue;
            };
            if !file_type.is_file() {
                return ignore::WalkState::Continue;
            }

            let path = entry.path();
            let metadata = match entry.metadata() {
                Ok(m) => m,
                Err(_) => match fs::metadata(path) {
                    Ok(m) => m,
                    Err(err) => {
                        let mut guard = first_error
                            .lock()
                            .expect("error lock should not be poisoned");
                        if guard.is_none() {
                            *guard = Some(ScanError::Io(err));
                        }
                        return ignore::WalkState::Continue;
                    }
                },
            };

            let relative_path = normalize_relative_path(
                path.strip_prefix(vault_root)
                    .expect("walked paths should always be inside the vault root"),
            );
            let filename = match path
                .file_stem()
                .or_else(|| path.file_name())
                .and_then(|value| value.to_str())
            {
                Some(name) => name.to_string(),
                None => return ignore::WalkState::Continue,
            };
            let extension = path
                .extension()
                .and_then(|value| value.to_str())
                .map_or_default(str::to_ascii_lowercase);

            let Ok(file_size) = i64::try_from(metadata.len()) else {
                return ignore::WalkState::Continue;
            };
            let file_mtime = match metadata
                .modified()
                .map_err(ScanError::Io)
                .and_then(|mtime| system_time_to_millis(mtime, path))
            {
                Ok(mtime) => mtime,
                Err(err) => {
                    let mut guard = first_error
                        .lock()
                        .expect("error lock should not be poisoned");
                    if guard.is_none() {
                        *guard = Some(err);
                    }
                    return ignore::WalkState::Continue;
                }
            };

            files
                .lock()
                .expect("files lock should not be poisoned")
                .push(DiscoveredFile {
                    absolute_path: path.to_path_buf(),
                    relative_path,
                    filename,
                    extension,
                    kind: detect_document_kind(path),
                    file_size,
                    file_mtime,
                    file_ctime: file_ctime_millis(&metadata, path).unwrap_or(file_mtime),
                    stat_fingerprint: crate::fingerprint::scan_fingerprint(&metadata),
                });

            ignore::WalkState::Continue
        })
    });

    if let Some(err) = first_error
        .into_inner()
        .expect("error lock should not be poisoned")
    {
        return Err(err);
    }

    let mut files = files
        .into_inner()
        .expect("files lock should not be poisoned");
    files.sort_unstable_by(|left, right| left.relative_path.cmp(&right.relative_path));
    Ok(files)
}

pub(crate) fn discover_relative_paths(vault_root: &Path) -> Result<Vec<String>, ScanError> {
    Ok(discover_files(vault_root)?
        .into_iter()
        .map(|file| file.relative_path)
        .collect())
}

fn normalize_relative_path(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            std::path::Component::CurDir => None,
            other => Some(other.as_os_str().to_string_lossy().into_owned()),
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
fn compute_content_hash(path: &Path) -> Result<Vec<u8>, ScanError> {
    Ok(blake3::hash(&fs::read(path)?).as_bytes().to_vec())
}

fn prepare_full_scan_documents(
    discovered: &[DiscoveredFile],
    config: &crate::VaultConfig,
) -> Result<Vec<PreparedFullScanDocument>, ScanError> {
    let batch_size = full_scan_prepare_batch_size();
    let mut prepared = Vec::with_capacity(discovered.len());

    for batch in discovered.chunks(batch_size) {
        let mut prepared_batch = batch
            .par_iter()
            .map(|file| prepare_full_scan_document(file, config))
            .collect::<Result<Vec<_>, _>>()?;
        prepared.append(&mut prepared_batch);
    }

    Ok(prepared)
}

fn full_scan_prepare_batch_size() -> usize {
    let workers = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    workers.saturating_mul(8).max(32)
}

fn prepare_full_scan_document(
    file: &DiscoveredFile,
    config: &crate::VaultConfig,
) -> Result<PreparedFullScanDocument, ScanError> {
    let bytes = fs::read(&file.absolute_path)?;
    let content_hash = blake3::hash(&bytes).as_bytes().to_vec();
    let derived = match file.kind {
        DocumentKind::Note => {
            let source = decode_note_source(bytes, &file.absolute_path)?;
            PreparedDerivedContent::Note(PreparedNoteContent::new(file, source, config))
        }
        DocumentKind::Attachment => {
            PreparedDerivedContent::Attachment(PreparedAttachment::extract(file, config))
        }
        DocumentKind::Canvas => {
            PreparedDerivedContent::Canvas(PreparedCanvasContent::new(bytes, config))
        }
        DocumentKind::Excalidraw => PreparedDerivedContent::Drawing(Box::new(
            PreparedDrawing::of_file(&file.relative_path, bytes, config),
        )),
        DocumentKind::Base => PreparedDerivedContent::None,
    };

    Ok(PreparedFullScanDocument {
        file: file.clone(),
        content_hash,
        derived,
    })
}

fn decode_note_source(bytes: Vec<u8>, path: &Path) -> Result<String, ScanError> {
    String::from_utf8(bytes).map_err(|error| {
        ScanError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} is not valid UTF-8: {error}", path.display()),
        ))
    })
}

fn system_time_to_millis(time: SystemTime, path: &Path) -> Result<i64, ScanError> {
    let millis = time.duration_since(UNIX_EPOCH)?.as_millis();
    i64::try_from(millis).map_err(|_| ScanError::MetadataOverflow {
        field: "file_mtime",
        path: path.to_path_buf(),
    })
}

/// Whether a cached document's stat fingerprint is the file's. A changed
/// fingerprint with the same size and mtime (a same-tick edit, or a file
/// replaced in place) re-hashes the file; without a fingerprint on this
/// platform, size and mtime decide alone.
fn fingerprint_matches(cached: &CachedDocument, file: &DiscoveredFile) -> bool {
    match &file.stat_fingerprint {
        Some(fingerprint) => cached.stat_fingerprint.as_deref() == Some(fingerprint.as_slice()),
        None => true,
    }
}

/// `file.ctime`: the birth time where the platform records one, else the
/// modification time.
fn file_ctime_millis(metadata: &fs::Metadata, path: &Path) -> Result<i64, ScanError> {
    match metadata
        .created()
        .ok()
        .and_then(|created| system_time_to_millis(created, path).ok())
    {
        Some(created) => Ok(created),
        None => system_time_to_millis(metadata.modified()?, path),
    }
}

fn load_cached_documents(
    connection: &Connection,
) -> Result<HashMap<String, CachedDocument>, rusqlite::Error> {
    let mut statement = connection.prepare(
        "
        SELECT id, path, file_size, file_mtime, content_hash, parser_version, file_ctime,
               stat_fingerprint
        FROM documents
        ",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(1)?,
            CachedDocument {
                id: row.get(0)?,
                file_size: row.get(2)?,
                file_mtime: row.get(3)?,
                file_ctime: row.get(6)?,
                stat_fingerprint: row.get(7)?,
                content_hash: row.get(4)?,
                parser_version: row.get(5)?,
            },
        ))
    })?;

    rows.collect::<Result<HashMap<_, _>, _>>()
}

fn insert_or_update_document(
    transaction: &Transaction<'_>,
    id: &str,
    file: &DiscoveredFile,
    content_hash: &[u8],
    raw_frontmatter: Option<&str>,
    periodic: Option<&crate::PeriodicNoteMatch>,
    parser_version: u32,
) -> Result<(), ScanError> {
    transaction.execute(
        "
        INSERT INTO documents (
            id,
            path,
            filename,
            extension,
            content_hash,
            raw_frontmatter,
            periodic_type,
            periodic_date,
            file_size,
            file_mtime,
            parser_version,
            indexed_at,
            file_ctime,
            stat_fingerprint
        )
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
        ON CONFLICT(path) DO UPDATE SET
            filename = excluded.filename,
            extension = excluded.extension,
            content_hash = excluded.content_hash,
            raw_frontmatter = excluded.raw_frontmatter,
            periodic_type = excluded.periodic_type,
            periodic_date = excluded.periodic_date,
            file_size = excluded.file_size,
            file_mtime = excluded.file_mtime,
            parser_version = excluded.parser_version,
            indexed_at = excluded.indexed_at,
            file_ctime = excluded.file_ctime,
            stat_fingerprint = excluded.stat_fingerprint
        ",
        params![
            id,
            file.relative_path,
            file.filename,
            file.extension,
            content_hash,
            raw_frontmatter,
            periodic
                .as_ref()
                .map(|periodic| periodic.period_type.as_str()),
            periodic
                .as_ref()
                .map(|periodic| periodic.start_date.as_str()),
            file.file_size,
            file.file_mtime,
            parser_version,
            current_timestamp()?,
            file.file_ctime,
            file.stat_fingerprint.map(Vec::from),
        ],
    )?;

    Ok(())
}

fn apply_prepared_full_scan_document(
    transaction: &Transaction<'_>,
    config: &crate::VaultConfig,
    id: &str,
    prepared: &PreparedFullScanDocument,
) -> Result<(), ScanError> {
    insert_or_update_document(
        transaction,
        id,
        &prepared.file,
        &prepared.content_hash,
        match &prepared.derived {
            PreparedDerivedContent::Note(note) => note.parsed.raw_frontmatter.as_deref(),
            PreparedDerivedContent::Attachment(_)
            | PreparedDerivedContent::Canvas(_)
            | PreparedDerivedContent::Drawing(_)
            | PreparedDerivedContent::None => None,
        },
        match &prepared.derived {
            PreparedDerivedContent::Note(note) => note.periodic.as_ref(),
            PreparedDerivedContent::Attachment(_)
            | PreparedDerivedContent::Canvas(_)
            | PreparedDerivedContent::Drawing(_)
            | PreparedDerivedContent::None => None,
        },
        document_index_version(prepared.file.kind, &prepared.file.relative_path, config),
    )?;
    match &prepared.derived {
        PreparedDerivedContent::Note(note) => {
            replace_derived_rows(
                transaction,
                id,
                &prepared.file.relative_path,
                &prepared.file.filename,
                true,
                config,
                note,
            )?;
        }
        PreparedDerivedContent::Attachment(attachment) => {
            replace_attachment_rows(transaction, id, &prepared.file.filename, true, attachment)?;
        }
        PreparedDerivedContent::Canvas(canvas) => {
            replace_canvas_rows(
                transaction,
                id,
                &prepared.file.relative_path,
                &prepared.file.filename,
                true,
                canvas,
            )?;
        }
        PreparedDerivedContent::Drawing(drawing) => {
            replace_drawing_rows(
                transaction,
                id,
                &prepared.file.relative_path,
                &prepared.file.filename,
                true,
                drawing,
            )?;
        }
        PreparedDerivedContent::None => {}
    }
    Ok(())
}

fn update_document_metadata(
    transaction: &Transaction<'_>,
    id: &str,
    file: &DiscoveredFile,
) -> Result<(), ScanError> {
    transaction.execute(
        "
        UPDATE documents
        SET filename = ?2,
            extension = ?3,
            file_size = ?4,
            file_mtime = ?5,
            file_ctime = ?6,
            stat_fingerprint = ?7
        WHERE id = ?1
        ",
        params![
            id,
            file.filename,
            file.extension,
            file.file_size,
            file.file_mtime,
            file.file_ctime,
            file.stat_fingerprint.map(Vec::from)
        ],
    )?;

    Ok(())
}

fn delete_document(transaction: &Transaction<'_>, id: &str) -> Result<(), rusqlite::Error> {
    transaction.execute(
        "DELETE FROM search_chunk_content WHERE document_id = ?1",
        [id],
    )?;
    transaction.execute("DELETE FROM documents WHERE id = ?1", [id])?;
    Ok(())
}

// One insert per derived table.
#[allow(clippy::too_many_lines)]
fn replace_derived_rows(
    transaction: &Transaction<'_>,
    document_id: &str,
    document_path: &str,
    document_title: &str,
    is_new: bool,
    config: &crate::VaultConfig,
    note: &PreparedNoteContent,
) -> Result<(), ScanError> {
    let reusable_chunk_ids = if is_new {
        HashMap::new()
    } else {
        load_reusable_chunk_ids(transaction, document_id)?
    };
    if !is_new {
        clear_derived_rows(transaction, document_id)?;
    }
    let parsed = note.parsed.as_ref();
    insert_headings(transaction, document_id, &parsed.headings)?;
    insert_block_refs(transaction, document_id, &parsed.block_refs)?;
    // A drawing note's drawing adds links and text its sections lack.
    let (links, chunks, diagnostics) = match &note.drawing {
        Some(drawing) => (
            Cow::Owned([parsed.links.as_slice(), &drawing.links].concat()),
            Cow::Owned([parsed.chunk_texts.as_slice(), &drawing.chunks].concat()),
            Cow::Owned(
                parsed
                    .diagnostics
                    .iter()
                    .cloned()
                    .chain(drawing.diagnostic())
                    .collect::<Vec<_>>(),
            ),
        ),
        None => (
            Cow::Borrowed(parsed.links.as_slice()),
            Cow::Borrowed(parsed.chunk_texts.as_slice()),
            Cow::Borrowed(parsed.diagnostics.as_slice()),
        ),
    };
    insert_links(transaction, document_id, document_path, &links)?;
    insert_aliases(transaction, document_id, &parsed.aliases)?;
    insert_tags(transaction, document_id, &parsed.tags)?;
    let aliases_text = parsed.aliases.join(" ");
    insert_chunks_with_search(
        transaction,
        document_id,
        document_title,
        &aliases_text,
        &chunks,
        reusable_chunk_ids,
    )?;
    insert_diagnostics(transaction, document_id, &diagnostics)?;
    if let Some(drawing) = &note.drawing {
        insert_drawing(transaction, document_id, drawing)?;
    }
    let indexed_properties = extract_indexed_properties(parsed, config)
        .map_err(|error| ScanError::Io(std::io::Error::other(error)))?;
    if let Some(properties) = indexed_properties.as_ref() {
        insert_properties(transaction, document_id, properties)?;
        insert_property_values(transaction, document_id, properties)?;
        insert_property_list_items(transaction, document_id, properties)?;
        insert_property_diagnostics(transaction, document_id, properties)?;
    }
    if let Some(properties) = indexed_properties.as_ref() {
        let canonical_json = serde_json::from_str::<Value>(&properties.canonical_json)
            .map_err(|error| ScanError::Io(std::io::Error::other(error)))?;
        if let Some(tasknote) = extract_tasknote(
            document_path,
            document_title,
            &canonical_json,
            &config.tasknotes,
        ) {
            insert_tasknote_task(transaction, document_id, &tasknote)?;
        }
    }
    let list_item_ids = insert_list_items(
        transaction,
        document_id,
        &parsed.list_items,
        &note.source,
        config,
    )?;
    insert_tasks(
        transaction,
        document_id,
        &parsed.tasks,
        &list_item_ids,
        config,
    )?;
    insert_events(
        transaction,
        document_id,
        parsed,
        config,
        note.periodic.as_ref(),
    )?;
    insert_kanban_board(
        transaction,
        document_id,
        parsed,
        note.source.as_str(),
        config,
    )?;
    insert_dataview_blocks(transaction, document_id, &parsed.dataview_blocks)?;
    insert_tasks_blocks(transaction, document_id, &parsed.tasks_blocks)?;
    insert_inline_expressions(transaction, document_id, &parsed.inline_expressions)?;
    insert_percent_comment_lines(transaction, document_id, &note.source)?;
    insert_silverbullet_targets(
        transaction,
        document_id,
        document_path,
        &note.source,
        config,
    )?;
    Ok(())
}

/// The `$anchor` declarations and ATX headers of a note in a SilverBullet
/// space folder; nothing for other notes.
fn insert_silverbullet_targets(
    transaction: &Transaction<'_>,
    document_id: &str,
    document_path: &str,
    source: &str,
    config: &crate::VaultConfig,
) -> Result<(), ScanError> {
    if silverbullet_note_version(document_path, config).is_none() {
        return Ok(());
    }
    let targets = crate::silverbullet::page_targets(source);
    let mut statement = transaction.prepare_cached(
        "INSERT OR IGNORE INTO silverbullet_targets
             (document_id, kind, name, host, byte_offset, line)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    let number = |value: usize| i64::try_from(value).unwrap_or(i64::MAX);
    for anchor in &targets.anchors {
        statement.execute(params![
            document_id,
            "anchor",
            anchor.name,
            anchor.host.as_str(),
            number(anchor.byte_offset),
            number(anchor.line),
        ])?;
    }
    for header in &targets.headers {
        statement.execute(params![
            document_id,
            "header",
            header.text,
            Option::<&str>::None,
            number(header.byte_offset),
            number(header.line),
        ])?;
    }
    // Derived metadata of the page's other constructs: baked sections
    // (stale-able generated regions, named by their expression), page
    // variables, and mentions (the signature ones marked by `host`).
    let constructs = crate::silverbullet::page_constructs(source);
    let line = |offset: usize| {
        number(crate::silverbullet::constructs::construct_line(
            source, offset,
        ))
    };
    for section in &constructs.baked_sections {
        statement.execute(params![
            document_id,
            "baked",
            section.expression,
            Option::<&str>::None,
            number(section.range.start),
            line(section.range.start),
        ])?;
    }
    for directive in &constructs.directives {
        if let crate::silverbullet::constructs::DirectiveKind::Assignment { name, local } =
            &directive.kind
        {
            statement.execute(params![
                document_id,
                "variable",
                name,
                local.then_some("local"),
                number(directive.range.start),
                line(directive.range.start),
            ])?;
        }
    }
    for mention in &constructs.mentions {
        statement.execute(params![
            document_id,
            "mention",
            mention.name,
            mention.signature.then_some("signature"),
            number(mention.byte_offset),
            line(mention.byte_offset),
        ])?;
    }
    Ok(())
}

/// The lines containing `%%`, where generated-navigation markers can be.
fn insert_percent_comment_lines(
    transaction: &Transaction<'_>,
    document_id: &str,
    source: &str,
) -> Result<(), ScanError> {
    if !source.contains("%%") {
        return Ok(());
    }
    let mut statement = transaction.prepare_cached(
        "INSERT INTO percent_comment_lines (document_id, line, text) VALUES (?1, ?2, ?3)",
    )?;
    for (index, line) in source.lines().enumerate() {
        if line.contains("%%") {
            statement.execute(params![
                document_id,
                i64::try_from(index + 1).unwrap_or(i64::MAX),
                line
            ])?;
        }
    }
    Ok(())
}

fn replace_attachment_rows(
    transaction: &Transaction<'_>,
    document_id: &str,
    document_title: &str,
    is_new: bool,
    attachment: &PreparedAttachment,
) -> Result<(), ScanError> {
    let reusable_chunk_ids = if is_new {
        HashMap::new()
    } else {
        load_reusable_chunk_ids(transaction, document_id)?
    };
    // Clearing first also drops the text of an earlier successful extraction
    // when this one failed: stale text never outlives a changed file.
    if !is_new {
        clear_derived_rows(transaction, document_id)?;
    }
    insert_chunks_with_search(
        transaction,
        document_id,
        document_title,
        "",
        &attachment.chunks,
        reusable_chunk_ids,
    )?;
    if let Some((outcome, message)) = &attachment.outcome {
        transaction
            .prepare_cached(
                "INSERT INTO attachment_extractions (document_id, outcome, message)
                 VALUES (?1, ?2, ?3)",
            )?
            .execute(params![document_id, outcome.as_str(), message])?;
        if let (true, Some(message)) = (outcome.is_failure(), message) {
            transaction.execute(
                "INSERT INTO diagnostics (id, document_id, kind, message, detail, created_at)
                 VALUES (?1, ?2, 'extraction_failed', ?3, ?4, ?5)",
                params![
                    Ulid::new().to_string(),
                    document_id,
                    message,
                    json!({ "outcome": outcome.as_str() }).to_string(),
                    current_timestamp()?
                ],
            )?;
        }
    }
    Ok(())
}

/// A `.excalidraw` file's rows: the drawing and its elements, a search
/// chunk per text element, its links, and a `parse_error` diagnostic when
/// it cannot be read.
fn replace_drawing_rows(
    transaction: &Transaction<'_>,
    document_id: &str,
    document_path: &str,
    document_title: &str,
    is_new: bool,
    drawing: &PreparedDrawing,
) -> Result<(), ScanError> {
    let reusable_chunk_ids = if is_new {
        HashMap::new()
    } else {
        load_reusable_chunk_ids(transaction, document_id)?
    };
    if !is_new {
        clear_derived_rows(transaction, document_id)?;
    }
    insert_drawing(transaction, document_id, drawing)?;
    insert_links(transaction, document_id, document_path, &drawing.links)?;
    insert_diagnostics(
        transaction,
        document_id,
        &drawing.diagnostic().into_iter().collect::<Vec<_>>(),
    )?;
    insert_chunks_with_search(
        transaction,
        document_id,
        document_title,
        "",
        &drawing.chunks,
        reusable_chunk_ids,
    )?;
    Ok(())
}

/// A drawing's `excalidraw_drawings` row and its elements.
fn insert_drawing(
    transaction: &Transaction<'_>,
    document_id: &str,
    prepared: &PreparedDrawing,
) -> Result<(), ScanError> {
    let (format, error) = match &prepared.drawing {
        Ok(drawing) => (Some(drawing.format.as_str()), None),
        Err(error) => (None, Some(error.as_str())),
    };
    transaction
        .prepare_cached(
            "INSERT INTO excalidraw_drawings (document_id, format, error) VALUES (?1, ?2, ?3)",
        )?
        .execute(params![document_id, format, error])?;
    let Ok(drawing) = &prepared.drawing else {
        return Ok(());
    };
    let mut statement = transaction.prepare_cached(
        "INSERT INTO excalidraw_elements (drawing_document_id, position, id, element_type, x, y,
             width, height, text, container_id, link, file_id, file_link, frame_id, start_id,
             end_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
    )?;
    for (position, element) in drawing.elements.iter().enumerate() {
        let file_link = element.file_id.as_ref().and_then(|id| {
            prepared
                .embedded
                .iter()
                .find(|file| &file.file_id == id)
                .map(|file| file.link.as_str())
        });
        statement.execute(params![
            document_id,
            i64::try_from(position).unwrap_or(i64::MAX),
            &element.id,
            &element.element_type,
            element.x,
            element.y,
            element.width,
            element.height,
            element.text.as_deref(),
            element.container_id.as_deref(),
            element.link.as_deref(),
            element.file_id.as_deref(),
            file_link,
            element.frame_id.as_deref(),
            element.start_id.as_deref(),
            element.end_id.as_deref(),
        ])?;
    }
    Ok(())
}

/// A canvas's rows: its nodes and edges, a search chunk per text node
/// (under the canvas's name and the node's group label), a
/// `canvas_file_ref` link per file node and group background, and a
/// `parse_error` diagnostic when the canvas cannot be read.
fn replace_canvas_rows(
    transaction: &Transaction<'_>,
    document_id: &str,
    document_path: &str,
    document_title: &str,
    is_new: bool,
    content: &PreparedCanvasContent,
) -> Result<(), ScanError> {
    let reusable_chunk_ids = if is_new {
        HashMap::new()
    } else {
        load_reusable_chunk_ids(transaction, document_id)?
    };
    if !is_new {
        clear_derived_rows(transaction, document_id)?;
    }
    let canvas = match &content.canvas {
        Ok(canvas) => canvas,
        Err(message) => {
            insert_links(transaction, document_id, document_path, &[])?;
            insert_diagnostics(
                transaction,
                document_id,
                &[crate::ParseDiagnostic {
                    kind: ParseDiagnosticKind::MalformedFrontmatter,
                    message: format!("Invalid canvas: {message}"),
                    byte_range: None,
                }],
            )?;
            return Ok(());
        }
    };
    let chunks = insert_canvas_nodes(transaction, document_id, document_path, content, canvas)?;
    insert_canvas_edges(transaction, document_id, canvas)?;
    let mut links = canvas_links(&content.source, canvas);
    links.extend(content.text_links.iter().cloned());
    links.sort_by_key(|link| link.byte_offset);
    insert_links(transaction, document_id, document_path, &links)?;
    insert_chunks_with_search(
        transaction,
        document_id,
        document_title,
        "",
        &chunks,
        reusable_chunk_ids,
    )?;
    Ok(())
}

/// Stores a canvas's nodes and returns a search chunk per text node.
fn insert_canvas_nodes(
    transaction: &Transaction<'_>,
    document_id: &str,
    document_path: &str,
    content: &PreparedCanvasContent,
    canvas: &crate::canvas::Canvas,
) -> Result<Vec<crate::ChunkText>, ScanError> {
    let groups = canvas.group_membership();
    let canvas_name = document_path
        .rsplit_once('/')
        .map_or(document_path, |(_, name)| name);
    let mut node_statement = transaction.prepare_cached(
        "INSERT INTO canvas_nodes (id, canvas_document_id, position, node_type, x, y, width,
             height, content, subpath, background, color, group_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
    )?;
    let mut chunks = Vec::new();
    for (position, (node, group)) in canvas.nodes.iter().zip(&groups).enumerate() {
        let group = group.map(|index| &canvas.nodes[index]);
        let (text, subpath, background, color) = match node {
            CanvasNode::Text { text, color, .. } => (Some(text), None, None, color),
            CanvasNode::File {
                file,
                subpath,
                color,
                ..
            } => (Some(file), subpath.as_ref(), None, color),
            CanvasNode::Link { url, color, .. } => (Some(url), None, None, color),
            CanvasNode::Group {
                label,
                background,
                color,
                ..
            } => (label.as_ref(), None, background.as_ref(), color),
        };
        let rect = node.rect();
        node_statement.execute(params![
            node.id(),
            document_id,
            i64::try_from(position).unwrap_or(i64::MAX),
            node.kind(),
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            text,
            subpath,
            background,
            color.as_ref().map(canvas_color_text),
            group.map(CanvasNode::id),
        ])?;
        if let CanvasNode::Text { id, text, .. } = node {
            let mut heading_path = vec![canvas_name.to_string()];
            if let Some(CanvasNode::Group {
                label: Some(label), ..
            }) = group
            {
                heading_path.push(label.clone());
            }
            let start = crate::canvas::id_offset(&content.source, id);
            chunks.push(crate::ChunkText::new(
                text.clone(),
                chunks.len(),
                heading_path,
                start,
                start,
                "canvas_text".to_string(),
                crate::canvas::CANVAS_INDEX_VERSION,
            ));
        }
    }
    Ok(chunks)
}

fn insert_canvas_edges(
    transaction: &Transaction<'_>,
    document_id: &str,
    canvas: &crate::canvas::Canvas,
) -> Result<(), ScanError> {
    let mut edge_statement = transaction.prepare_cached(
        "INSERT INTO canvas_edges (id, canvas_document_id, position, from_node, to_node,
             from_side, to_side, from_end, to_end, label, color)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
    )?;
    for (position, edge) in canvas.edges.iter().enumerate() {
        edge_statement.execute(params![
            &edge.id,
            document_id,
            i64::try_from(position).unwrap_or(i64::MAX),
            &edge.from_node,
            &edge.to_node,
            edge.from_side.map(canvas_enum_text),
            edge.to_side.map(canvas_enum_text),
            canvas_enum_text(edge.from_end),
            canvas_enum_text(edge.to_end),
            edge.label.as_deref(),
            edge.color.as_ref().map(canvas_color_text),
        ])?;
    }
    Ok(())
}

/// A `canvas_file_ref` link per file node and group background; the
/// labels of the edges at the node are its display text.
fn canvas_links(source: &str, canvas: &crate::canvas::Canvas) -> Vec<crate::RawLink> {
    canvas
        .file_refs()
        .into_iter()
        .map(|reference| {
            let subpath = reference
                .subpath
                .and_then(|subpath| subpath.strip_prefix('#'));
            let (heading, block) = match subpath {
                Some(subpath) => match subpath.strip_prefix('^') {
                    Some(block) => (None, Some(block.to_string())),
                    None => (Some(subpath.to_string()), None),
                },
                None => (None, None),
            };
            let labels = canvas.edge_labels_of(reference.node_id);
            crate::RawLink {
                raw_text: format!("{}{}", reference.path, reference.subpath.unwrap_or("")),
                link_kind: LinkKind::CanvasFileRef,
                display_text: (!labels.is_empty()).then(|| labels.join("; ")),
                target_path_candidate: Some(reference.path.to_string()),
                target_heading: heading,
                target_block: block,
                origin_context: OriginContext::Body,
                byte_offset: crate::canvas::id_offset(source, reference.node_id),
                is_note_embed: false,
            }
        })
        .collect()
}

fn canvas_color_text(color: &crate::canvas::CanvasColor) -> String {
    match color {
        crate::canvas::CanvasColor::Preset(preset) => preset.to_string(),
        crate::canvas::CanvasColor::Hex(hex) => hex.clone(),
    }
}

/// A side's or end's name as JSON Canvas writes it.
fn canvas_enum_text<T: Serialize>(value: T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn insert_chunks_with_search(
    transaction: &Transaction<'_>,
    document_id: &str,
    document_title: &str,
    aliases: &str,
    chunks: &[crate::ChunkText],
    mut reusable_chunk_ids: HashMap<ChunkReuseKey, VecDeque<String>>,
) -> Result<(), ScanError> {
    // First pass: insert chunks, collecting IDs and heading paths for search rows.
    let mut chunk_ids_and_headings = Vec::with_capacity(chunks.len());
    {
        let mut statement = transaction.prepare_cached(
            "
            INSERT INTO chunks (
                id,
                document_id,
                sequence_index,
                heading_path,
                byte_offset_start,
                byte_offset_end,
                content_hash,
                content,
                chunk_strategy,
                chunk_version
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            ",
        )?;
        for chunk in chunks {
            let chunk_id = reusable_chunk_ids
                .get_mut(&chunk_reuse_key(chunk))
                .and_then(VecDeque::pop_front)
                .unwrap_or_else(|| Ulid::new().to_string());
            let heading_path_json = serde_json::to_string(&chunk.heading_path)
                .map_err(|error| ScanError::Io(std::io::Error::other(error)))?;
            statement.execute(params![
                chunk_id,
                document_id,
                i64::try_from(chunk.sequence_index).map_err(|_| ScanError::MetadataOverflow {
                    field: "chunk.sequence_index",
                    path: PathBuf::from(document_id),
                })?,
                &heading_path_json,
                i64::try_from(chunk.byte_offset_start).map_err(|_| {
                    ScanError::MetadataOverflow {
                        field: "chunk.byte_offset_start",
                        path: PathBuf::from(document_id),
                    }
                })?,
                i64::try_from(chunk.byte_offset_end).map_err(|_| ScanError::MetadataOverflow {
                    field: "chunk.byte_offset_end",
                    path: PathBuf::from(document_id),
                })?,
                chunk.content_hash.clone(),
                &chunk.content,
                &chunk.chunk_strategy,
                i64::from(chunk.chunk_version),
            ])?;
            chunk_ids_and_headings.push((chunk_id, heading_path_json));
        }
    }
    // Second pass: insert search rows using in-memory data (no SELECT needed).
    {
        let mut statement = transaction.prepare_cached(
            "
            INSERT INTO search_chunk_content (
                chunk_id,
                document_id,
                content,
                document_title,
                aliases,
                headings
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            ",
        )?;
        for (chunk, (chunk_id, heading_path_json)) in chunks.iter().zip(&chunk_ids_and_headings) {
            statement.execute(params![
                chunk_id,
                document_id,
                &chunk.content,
                document_title,
                aliases,
                flatten_heading_path(heading_path_json)?,
            ])?;
        }
    }

    Ok(())
}

fn insert_headings(
    transaction: &Transaction<'_>,
    document_id: &str,
    headings: &[crate::RawHeading],
) -> Result<(), ScanError> {
    let mut statement = transaction.prepare_cached(
        "
        INSERT INTO headings (id, document_id, level, text, byte_offset)
        VALUES (?1, ?2, ?3, ?4, ?5)
        ",
    )?;
    for heading in headings {
        statement.execute(params![
            Ulid::new().to_string(),
            document_id,
            i64::from(heading.level),
            &heading.text,
            i64::try_from(heading.byte_offset).map_err(|_| ScanError::MetadataOverflow {
                field: "heading.byte_offset",
                path: PathBuf::from(document_id),
            })?,
        ])?;
    }
    Ok(())
}

fn insert_block_refs(
    transaction: &Transaction<'_>,
    document_id: &str,
    block_refs: &[crate::RawBlockRef],
) -> Result<(), ScanError> {
    let mut statement = transaction.prepare_cached(
        "
        INSERT INTO block_refs (
            id,
            document_id,
            block_id_text,
            block_id_byte_offset,
            target_block_byte_start,
            target_block_byte_end
        )
        VALUES (?1, ?2, ?3, ?4, ?5, ?6)
        ",
    )?;
    for block_ref in block_refs {
        statement.execute(params![
            Ulid::new().to_string(),
            document_id,
            &block_ref.block_id_text,
            i64::try_from(block_ref.block_id_byte_offset).map_err(|_| {
                ScanError::MetadataOverflow {
                    field: "block_ref.byte_offset",
                    path: PathBuf::from(document_id),
                }
            })?,
            i64::try_from(block_ref.target_block_byte_start).map_err(|_| {
                ScanError::MetadataOverflow {
                    field: "block_ref.target_start",
                    path: PathBuf::from(document_id),
                }
            })?,
            i64::try_from(block_ref.target_block_byte_end).map_err(|_| {
                ScanError::MetadataOverflow {
                    field: "block_ref.target_end",
                    path: PathBuf::from(document_id),
                }
            })?,
        ])?;
    }
    Ok(())
}

fn insert_links(
    transaction: &Transaction<'_>,
    document_id: &str,
    document_path: &str,
    links: &[crate::RawLink],
) -> Result<(), ScanError> {
    // The resolution keys of this document's links: which documents a
    // target-pool change can affect (schema v34).
    transaction
        .prepare_cached("DELETE FROM link_resolution_keys WHERE document_id = ?1")?
        .execute([document_id])?;
    let mut insert_key = transaction.prepare_cached(
        "INSERT OR IGNORE INTO link_resolution_keys (document_id, kind, key) VALUES (?1, ?2, ?3)",
    )?;
    for link in links {
        let keys = crate::resolver::link_resolution_keys(
            document_path,
            link.target_path_candidate.as_deref(),
            link.link_kind,
        );
        for key in &keys.segments {
            insert_key.execute(params![document_id, "segment", key])?;
        }
        for key in &keys.aliases {
            insert_key.execute(params![document_id, "alias", key])?;
        }
    }
    let mut statement = transaction.prepare_cached(
        "
        INSERT INTO links (
            id,
            source_document_id,
            raw_text,
            link_kind,
            display_text,
            target_path_candidate,
            target_heading,
            target_block,
            resolved_target_id,
            origin_context,
            byte_offset
        )
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9, ?10)
        ",
    )?;
    for link in links {
        statement.execute(params![
            Ulid::new().to_string(),
            document_id,
            &link.raw_text,
            link_kind_name(link.link_kind),
            link.display_text.as_deref(),
            link.target_path_candidate.as_deref(),
            link.target_heading.as_deref(),
            link.target_block.as_deref(),
            origin_context_name(link.origin_context),
            i64::try_from(link.byte_offset).map_err(|_| ScanError::MetadataOverflow {
                field: "link.byte_offset",
                path: PathBuf::from(document_id),
            })?,
        ])?;
    }
    Ok(())
}

/// Add a stored document's target identity (path, file name, aliases) to
/// `keys`.
fn extend_target_keys(
    keys: &mut crate::resolver::ResolutionKeys,
    transaction: &Transaction<'_>,
    document_id: &str,
) -> Result<(), ScanError> {
    let Some((path, filename)) = transaction
        .prepare_cached("SELECT path, filename FROM documents WHERE id = ?1")?
        .query_row([document_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .optional()?
    else {
        return Ok(());
    };
    let aliases = transaction
        .prepare_cached("SELECT alias_text FROM aliases WHERE document_id = ?1")?
        .query_map([document_id], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let document = crate::resolver::document_resolution_keys(&path, &filename, &aliases);
    keys.segments.extend(document.segments);
    keys.aliases.extend(document.aliases);
    Ok(())
}

/// Documents with a link whose resolution consults one of `keys`.
fn documents_with_link_keys(
    transaction: &Transaction<'_>,
    keys: &crate::resolver::ResolutionKeys,
) -> Result<Vec<String>, ScanError> {
    let mut statement = transaction.prepare_cached(
        "SELECT DISTINCT document_id FROM link_resolution_keys
         WHERE kind = ?1 AND key IN (SELECT value FROM json_each(?2))",
    )?;
    let mut documents = Vec::new();
    for (kind, values) in [("segment", &keys.segments), ("alias", &keys.aliases)] {
        if values.is_empty() {
            continue;
        }
        let values = serde_json::to_string(values)
            .map_err(|error| ScanError::Io(std::io::Error::other(error)))?;
        documents.extend(
            statement
                .query_map(params![kind, values], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?,
        );
    }
    Ok(documents)
}

fn aliases_changed(
    transaction: &Transaction<'_>,
    document_id: &str,
    aliases: &[String],
) -> Result<bool, ScanError> {
    let mut statement =
        transaction.prepare_cached("SELECT alias_text FROM aliases WHERE document_id = ?1")?;
    let mut cached = statement
        .query_map([document_id], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut current = aliases.to_vec();
    cached.sort();
    current.sort();
    Ok(cached != current)
}

fn insert_aliases(
    transaction: &Transaction<'_>,
    document_id: &str,
    aliases: &[String],
) -> Result<(), ScanError> {
    let mut statement = transaction.prepare_cached(
        "
        INSERT INTO aliases (id, document_id, alias_text)
        VALUES (?1, ?2, ?3)
        ",
    )?;
    for alias in aliases {
        statement.execute(params![Ulid::new().to_string(), document_id, alias])?;
    }
    Ok(())
}

fn insert_tags(
    transaction: &Transaction<'_>,
    document_id: &str,
    tags: &[crate::RawTag],
) -> Result<(), ScanError> {
    let mut statement = transaction.prepare_cached(
        "
        INSERT INTO tags (id, document_id, tag_text)
        VALUES (?1, ?2, ?3)
        ",
    )?;
    for tag in tags {
        statement.execute(params![Ulid::new().to_string(), document_id, &tag.tag_text])?;
    }
    Ok(())
}

fn load_reusable_chunk_ids(
    transaction: &Transaction<'_>,
    document_id: &str,
) -> Result<HashMap<ChunkReuseKey, VecDeque<String>>, ScanError> {
    let mut statement = transaction.prepare(
        "
        SELECT id, heading_path, content_hash, chunk_strategy, chunk_version
        FROM chunks
        WHERE document_id = ?1
        ORDER BY sequence_index
        ",
    )?;
    let rows = statement.query_map([document_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Vec<u8>>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, u32>(4)?,
        ))
    })?;

    let mut reusable_chunk_ids = HashMap::<ChunkReuseKey, VecDeque<String>>::new();
    for row in rows {
        let (chunk_id, heading_path, content_hash, chunk_strategy, chunk_version) = row?;
        let key = ChunkReuseKey {
            heading_path: serde_json::from_str(&heading_path)
                .map_err(|error| ScanError::Io(std::io::Error::other(error)))?,
            content_hash,
            chunk_strategy,
            chunk_version,
        };
        reusable_chunk_ids
            .entry(key)
            .or_default()
            .push_back(chunk_id);
    }

    Ok(reusable_chunk_ids)
}

fn chunk_reuse_key(chunk: &crate::ChunkText) -> ChunkReuseKey {
    ChunkReuseKey {
        heading_path: chunk.heading_path.clone(),
        content_hash: chunk.content_hash.clone(),
        chunk_strategy: chunk.chunk_strategy.clone(),
        chunk_version: chunk.chunk_version,
    }
}

fn insert_diagnostics(
    transaction: &Transaction<'_>,
    document_id: &str,
    diagnostics: &[crate::ParseDiagnostic],
) -> Result<(), ScanError> {
    let mut statement = transaction.prepare_cached(
        "
        INSERT INTO diagnostics (id, document_id, kind, message, detail, created_at)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6)
        ",
    )?;
    for diagnostic in diagnostics {
        statement.execute(params![
            Ulid::new().to_string(),
            document_id,
            diagnostic_kind_name(diagnostic.kind),
            &diagnostic.message,
            serde_json::to_string(&json!({
                "byte_range": diagnostic.byte_range.as_ref().map(|range| {
                    json!({"start": range.start, "end": range.end})
                }),
            }))
            .map_err(|error| ScanError::Io(std::io::Error::other(error)))?,
            current_timestamp()?,
        ])?;
    }
    Ok(())
}

fn insert_properties(
    transaction: &Transaction<'_>,
    document_id: &str,
    properties: &IndexedProperties,
) -> Result<(), ScanError> {
    transaction.execute(
        "
        INSERT INTO properties (
            document_id, raw_yaml, canonical_json, key_order_json, frontmatter_json
        )
        VALUES (?1, ?2, ?3, ?4, ?5)
        ",
        params![
            document_id,
            &properties.raw_yaml,
            &properties.canonical_json,
            serde_json::to_string(&properties.key_order).unwrap_or_else(|_| "[]".to_string()),
            &properties.frontmatter_json,
        ],
    )?;
    Ok(())
}

fn insert_property_values(
    transaction: &Transaction<'_>,
    document_id: &str,
    properties: &IndexedProperties,
) -> Result<(), ScanError> {
    let mut statement = transaction.prepare_cached(
        "
        INSERT INTO property_values (
            id,
            document_id,
            key,
            value_text,
            value_number,
            value_bool,
            value_date,
            value_type,
            origin
        )
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
        ",
    )?;
    for property in &properties.values {
        statement.execute(params![
            Ulid::new().to_string(),
            document_id,
            &property.key,
            property.value_text.as_deref(),
            property.value_number,
            property.value_bool.map(i64::from),
            property.value_date.as_deref(),
            &property.value_type,
            property.origin.as_str(),
        ])?;
    }
    Ok(())
}

fn insert_property_list_items(
    transaction: &Transaction<'_>,
    document_id: &str,
    properties: &IndexedProperties,
) -> Result<(), ScanError> {
    let mut statement = transaction.prepare_cached(
        "
        INSERT INTO property_list_items (document_id, key, item_index, value_text)
        VALUES (?1, ?2, ?3, ?4)
        ",
    )?;
    for item in &properties.list_items {
        statement.execute(params![
            document_id,
            &item.key,
            i64::try_from(item.item_index).map_err(|_| ScanError::MetadataOverflow {
                field: "property_list_items.item_index",
                path: PathBuf::from(document_id),
            })?,
            &item.value_text,
        ])?;
    }
    Ok(())
}

fn insert_property_diagnostics(
    transaction: &Transaction<'_>,
    document_id: &str,
    properties: &IndexedProperties,
) -> Result<(), ScanError> {
    let mut statement = transaction.prepare_cached(
        "
        INSERT INTO diagnostics (id, document_id, kind, message, detail, created_at)
        VALUES (?1, ?2, 'type_mismatch', ?3, ?4, ?5)
        ",
    )?;
    for diagnostic in &properties.diagnostics {
        statement.execute(params![
            Ulid::new().to_string(),
            document_id,
            &diagnostic.message,
            serde_json::to_string(&json!({
                "key": diagnostic.key,
                "expected_type": diagnostic.expected_type,
                "actual_type": diagnostic.actual_type,
            }))
            .map_err(|error| ScanError::Io(std::io::Error::other(error)))?,
            current_timestamp()?,
        ])?;
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn insert_tasks(
    transaction: &Transaction<'_>,
    document_id: &str,
    tasks: &[crate::RawTask],
    list_item_ids: &[String],
    config: &crate::VaultConfig,
) -> Result<(), ScanError> {
    if tasks.is_empty() {
        return Ok(());
    }

    let task_ids = tasks
        .iter()
        .map(|_| Ulid::new().to_string())
        .collect::<Vec<_>>();
    let mut task_statement = transaction.prepare_cached(
        "
        INSERT INTO tasks (
            id,
            document_id,
            list_item_id,
            status_char,
            text,
            byte_offset,
            parent_task_id,
            section_heading,
            line_number
        )
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
        ",
    )?;

    for (index, task) in tasks.iter().enumerate() {
        task_statement.execute(params![
            &task_ids[index],
            document_id,
            list_item_ids.get(task.list_item_index).ok_or_else(|| {
                ScanError::Io(std::io::Error::other(format!(
                    "missing list item id for task at index {}",
                    task.list_item_index
                )))
            })?,
            task.status_char.to_string(),
            &task.text,
            i64::try_from(task.byte_offset).map_err(|_| ScanError::MetadataOverflow {
                field: "tasks.byte_offset",
                path: PathBuf::from(document_id),
            })?,
            task.parent_task_index
                .and_then(|parent_index| task_ids.get(parent_index))
                .map(String::as_str),
            task.section_heading.as_deref(),
            i64::try_from(task.line_number).map_err(|_| ScanError::MetadataOverflow {
                field: "tasks.line_number",
                path: PathBuf::from(document_id),
            })?,
        ])?;
    }

    let mut property_statement = transaction.prepare_cached(
        "
        INSERT INTO task_properties (
            id,
            task_id,
            key,
            value_text,
            value_number,
            value_bool,
            value_date,
            value_type
        )
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
        ",
    )?;

    for (task_id, task) in task_ids.iter().zip(tasks) {
        let mut source_properties = Map::new();

        for inline_field in &task.inline_fields {
            insert_task_property_text(
                &mut property_statement,
                task_id,
                &inline_field.key,
                &inline_field.value_text,
                inline_field.kind,
                config,
            )?;
            source_properties
                .entry(inline_field.key.clone())
                .or_insert_with(|| Value::String(inline_field.value_text.clone()));
        }

        for (key, value_text) in extract_task_text_properties(&task.text) {
            insert_task_property_text(
                &mut property_statement,
                task_id,
                &key,
                &value_text,
                crate::parser::types::InlineFieldKind::Bare,
                config,
            )?;
            source_properties
                .entry(key)
                .or_insert_with(|| Value::String(value_text));
        }

        for (key, value) in task_recurrence_properties(&source_properties) {
            if source_properties.contains_key(&key) {
                continue;
            }
            insert_task_property_json_value(
                &mut property_statement,
                task_id,
                &key,
                &value,
                config,
            )?;
        }
    }

    Ok(())
}

fn insert_task_property_text(
    statement: &mut rusqlite::Statement<'_>,
    task_id: &str,
    key: &str,
    value_text: &str,
    kind: crate::parser::types::InlineFieldKind,
    config: &crate::VaultConfig,
) -> Result<(), ScanError> {
    let expected_type = config
        .property_types
        .get(key)
        .map(String::as_str)
        .map(crate::properties::canonical_property_type);
    let value = indexed_inline_property_value(key, value_text, kind, config, expected_type);
    statement.execute(params![
        Ulid::new().to_string(),
        task_id,
        key,
        value.value_text.as_deref(),
        value.value_number,
        value.value_bool.map(i64::from),
        value.value_date.as_deref(),
        value.value_type,
    ])?;
    Ok(())
}

fn insert_task_property_json_value(
    statement: &mut rusqlite::Statement<'_>,
    task_id: &str,
    key: &str,
    value: &Value,
    config: &crate::VaultConfig,
) -> Result<(), ScanError> {
    match value {
        Value::Array(values) => {
            for entry in values {
                insert_task_property_json_value(statement, task_id, key, entry, config)?;
            }
        }
        Value::String(text) => insert_task_property_text(
            statement,
            task_id,
            key,
            text,
            crate::parser::types::InlineFieldKind::Bare,
            config,
        )?,
        Value::Number(number) => insert_task_property_text(
            statement,
            task_id,
            key,
            &number.to_string(),
            crate::parser::types::InlineFieldKind::Bare,
            config,
        )?,
        Value::Bool(value_bool) => insert_task_property_text(
            statement,
            task_id,
            key,
            if *value_bool { "true" } else { "false" },
            crate::parser::types::InlineFieldKind::Bare,
            config,
        )?,
        Value::Null | Value::Object(_) => {}
    }

    Ok(())
}

pub(crate) fn extract_task_text_properties(text: &str) -> Vec<(String, String)> {
    let mut properties = Vec::new();

    for (key, markers) in [
        ("due", &["📅", "📆", "🗓️", "🗓"][..]),
        ("completion", &["✅"][..]),
        ("cancelled", &["❌"][..]),
        ("created", &["➕"][..]),
        ("start", &["🛫"][..]),
        ("scheduled", &["⏳", "⌛"][..]),
    ] {
        if let Some(value) = extract_task_marker_token(text, markers) {
            properties.push((key.to_string(), value));
        }
    }

    for (marker, value) in [
        ("🔺", "highest"),
        ("⏫", "high"),
        ("🔼", "medium"),
        ("🔽", "low"),
        ("⏬", "lowest"),
    ] {
        if text.contains(marker) {
            properties.push(("priority".to_string(), value.to_string()));
            break;
        }
    }

    if let Some(value) = extract_task_marker_segment(text, "🔁") {
        properties.push(("recurrence".to_string(), value));
    }
    if let Some(value) = extract_task_marker_token(text, &["⛔"]) {
        properties.push(("blocked-by".to_string(), value));
    }
    if let Some(value) = extract_task_marker_token(text, &["🆔"]) {
        properties.push(("id".to_string(), value));
    }
    if let Some(value) = extract_task_marker_token(text, &["🏁"]) {
        properties.push(("on-completion".to_string(), value));
    }
    if let Some(reminder) = crate::tasks::extract_inline_reminder(text) {
        properties.push((
            crate::tasks::INLINE_REMINDER_PROPERTY.to_string(),
            reminder.to_property_value(),
        ));
    }

    properties
}

fn extract_task_marker_token(text: &str, markers: &[&str]) -> Option<String> {
    markers.iter().find_map(|marker| {
        text.find(marker).and_then(|index| {
            text[index + marker.len()..]
                .split_whitespace()
                .next()
                .map(str::to_string)
        })
    })
}

fn extract_task_marker_segment(text: &str, marker: &str) -> Option<String> {
    let index = text.find(marker)?;
    let remainder = text[index + marker.len()..].trim_start();
    let end = task_annotation_markers()
        .iter()
        .filter_map(|candidate| remainder.find(candidate))
        .min()
        .unwrap_or(remainder.len());
    let value = remainder[..end].trim();
    (!value.is_empty()).then(|| value.to_string())
}

fn task_annotation_markers() -> &'static [&'static str] {
    &[
        "📅", "📆", "🗓️", "🗓", "✅", "❌", "➕", "🛫", "⏳", "⌛", "⏫", "🔺", "🔼", "🔽", "⏬",
        "🔁", "🏁", "⛔", "🆔", "⏰",
    ]
}

fn insert_tasknote_task(
    transaction: &Transaction<'_>,
    document_id: &str,
    tasknote: &crate::IndexedTaskNote,
) -> Result<(), ScanError> {
    transaction.execute(
        "
        INSERT INTO tasknotes_tasks (
            document_id,
            title,
            status,
            priority,
            due,
            scheduled,
            completed_date,
            date_created,
            date_modified,
            archived,
            tags_json,
            contexts_json,
            projects_json,
            time_estimate,
            recurrence,
            recurrence_anchor,
            complete_instances_json,
            skipped_instances_json,
            blocked_by_json,
            reminders_json,
            time_entries_json,
            custom_fields_json
        )
        VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
            ?19, ?20, ?21, ?22
        )
        ",
        params![
            document_id,
            &tasknote.title,
            &tasknote.status,
            &tasknote.priority,
            tasknote.due.as_deref(),
            tasknote.scheduled.as_deref(),
            tasknote.completed_date.as_deref(),
            tasknote.date_created.as_deref(),
            tasknote.date_modified.as_deref(),
            i64::from(tasknote.archived),
            serde_json::to_string(&tasknote.tags)
                .map_err(|error| ScanError::Io(std::io::Error::other(error)))?,
            serde_json::to_string(&tasknote.contexts)
                .map_err(|error| ScanError::Io(std::io::Error::other(error)))?,
            serde_json::to_string(&tasknote.projects)
                .map_err(|error| ScanError::Io(std::io::Error::other(error)))?,
            tasknote.time_estimate,
            tasknote.recurrence.as_deref(),
            tasknote.recurrence_anchor.as_deref(),
            serde_json::to_string(&tasknote.complete_instances)
                .map_err(|error| ScanError::Io(std::io::Error::other(error)))?,
            serde_json::to_string(&tasknote.skipped_instances)
                .map_err(|error| ScanError::Io(std::io::Error::other(error)))?,
            serde_json::to_string(&tasknote.blocked_by)
                .map_err(|error| ScanError::Io(std::io::Error::other(error)))?,
            serde_json::to_string(&tasknote.reminders)
                .map_err(|error| ScanError::Io(std::io::Error::other(error)))?,
            serde_json::to_string(&tasknote.time_entries)
                .map_err(|error| ScanError::Io(std::io::Error::other(error)))?,
            serde_json::to_string(&tasknote.custom_fields)
                .map_err(|error| ScanError::Io(std::io::Error::other(error)))?,
        ],
    )?;

    Ok(())
}

fn insert_list_items(
    transaction: &Transaction<'_>,
    document_id: &str,
    list_items: &[crate::RawListItem],
    source: &str,
    config: &crate::VaultConfig,
) -> Result<Vec<String>, ScanError> {
    if list_items.is_empty() {
        return Ok(Vec::new());
    }
    let to_i64 = |value: usize| i64::try_from(value).unwrap_or(i64::MAX);
    let geometry = crate::file_metadata::list_item_geometry(
        &list_items
            .iter()
            .map(|item| crate::file_metadata::ListItemSpan {
                line: to_i64(item.line_number) - 1,
                line_count: to_i64(item.line_count),
                parent: item.parent_item_index,
            })
            .collect::<Vec<_>>(),
        Some(source),
    );

    let list_item_ids = list_items
        .iter()
        .map(|_| Ulid::new().to_string())
        .collect::<Vec<_>>();
    let mut statement = transaction.prepare_cached(
        "
        INSERT INTO list_items (
            id,
            document_id,
            text,
            tags_json,
            outlinks_json,
            line_number,
            line_count,
            byte_offset,
            section_heading,
            parent_item_id,
            is_task,
            block_id,
            annotated,
            symbol,
            properties_json,
            list_line,
            position_start_col,
            position_start_offset,
            position_end_line,
            position_end_col,
            position_end_offset
        )
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                ?18, ?19, ?20, ?21)
        ",
    )?;

    for (index, list_item) in list_items.iter().enumerate() {
        let position = geometry[index].1;
        statement.execute(params![
            &list_item_ids[index],
            document_id,
            &list_item.text,
            serde_json::to_string(&list_item.tags)
                .map_err(|error| ScanError::Io(std::io::Error::other(error)))?,
            serde_json::to_string(&list_item.outlinks)
                .map_err(|error| ScanError::Io(std::io::Error::other(error)))?,
            i64::try_from(list_item.line_number).map_err(|_| ScanError::MetadataOverflow {
                field: "list_items.line_number",
                path: PathBuf::from(document_id),
            })?,
            i64::try_from(list_item.line_count).map_err(|_| ScanError::MetadataOverflow {
                field: "list_items.line_count",
                path: PathBuf::from(document_id),
            })?,
            i64::try_from(list_item.byte_offset).map_err(|_| ScanError::MetadataOverflow {
                field: "list_items.byte_offset",
                path: PathBuf::from(document_id),
            })?,
            list_item.section_heading.as_deref(),
            list_item
                .parent_item_index
                .and_then(|parent_index| list_item_ids.get(parent_index))
                .map(String::as_str),
            i64::from(list_item.is_task),
            list_item.block_id.as_deref(),
            i64::from(list_item.annotated),
            &list_item.symbol,
            serde_json::to_string(&crate::properties::list_item_inline_properties(
                &list_item.inline_fields,
                config,
            ))
            .map_err(|error| ScanError::Io(std::io::Error::other(error)))?,
            geometry[index].0,
            position.map(|position| position.start_col),
            position.map(|position| position.start_offset),
            position.map(|position| position.end_line),
            position.map(|position| position.end_col),
            position.map(|position| position.end_offset),
        ])?;
    }

    Ok(list_item_ids)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IndexedEvent {
    start_time: String,
    end_time: Option<String>,
    title: String,
    metadata_json: String,
    tags_json: String,
    byte_offset: i64,
}

fn insert_events(
    transaction: &Transaction<'_>,
    document_id: &str,
    parsed: &ParsedDocument,
    config: &crate::VaultConfig,
    periodic: Option<&crate::PeriodicNoteMatch>,
) -> Result<(), ScanError> {
    let events = extract_events(parsed, config, periodic)?;
    if events.is_empty() {
        return Ok(());
    }

    let mut statement = transaction.prepare_cached(
        "
        INSERT INTO events (
            id,
            document_id,
            start_time,
            end_time,
            title,
            metadata_json,
            tags_json,
            byte_offset
        )
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
        ",
    )?;
    for event in events {
        statement.execute(params![
            Ulid::new().to_string(),
            document_id,
            event.start_time,
            event.end_time,
            event.title,
            event.metadata_json,
            event.tags_json,
            event.byte_offset,
        ])?;
    }

    Ok(())
}

fn extract_events(
    parsed: &ParsedDocument,
    config: &crate::VaultConfig,
    periodic: Option<&crate::PeriodicNoteMatch>,
) -> Result<Vec<IndexedEvent>, ScanError> {
    let Some(periodic) = periodic else {
        return Ok(Vec::new());
    };
    if periodic.period_type != "daily" {
        return Ok(Vec::new());
    }
    let Some(schedule_heading) = config
        .periodic
        .note("daily")
        .and_then(|daily| daily.schedule_heading.as_deref())
    else {
        return Ok(Vec::new());
    };

    let mut events = Vec::new();
    for item in &parsed.list_items {
        if item.section_heading.as_deref() != Some(schedule_heading) {
            continue;
        }
        if let Some(event) = parse_event_from_list_item(item)? {
            events.push(event);
        }
    }
    Ok(events)
}

fn parse_event_from_list_item(
    item: &crate::RawListItem,
) -> Result<Option<IndexedEvent>, ScanError> {
    let text = item.text.trim();
    if text.is_empty() {
        return Ok(None);
    }

    let (start_time, end_time, remainder) = if let Some(remainder) = text.strip_prefix("all-day") {
        ("all-day".to_string(), None, remainder.trim_start())
    } else {
        let Some((time_token, remainder)) = text.split_once(char::is_whitespace) else {
            return Ok(None);
        };
        let (start, end) = parse_event_time_token(time_token);
        let Some(start) = start else {
            return Ok(None);
        };
        (start.to_string(), end.map(str::to_string), remainder.trim())
    };

    if remainder.is_empty() {
        return Ok(None);
    }

    let (title, metadata) = strip_event_annotations(remainder);
    if title.is_empty() {
        return Ok(None);
    }

    Ok(Some(IndexedEvent {
        start_time,
        end_time,
        title,
        metadata_json: serde_json::to_string(&Value::Object(metadata))
            .map_err(|error| ScanError::Io(std::io::Error::other(error)))?,
        tags_json: serde_json::to_string(&item.tags)
            .map_err(|error| ScanError::Io(std::io::Error::other(error)))?,
        byte_offset: i64::try_from(item.byte_offset).map_err(|_| ScanError::MetadataOverflow {
            field: "events.byte_offset",
            path: PathBuf::from("events"),
        })?,
    }))
}

fn parse_event_time_token(token: &str) -> (Option<&str>, Option<&str>) {
    let Some((start, end)) = token.split_once('-') else {
        return (parse_clock_time(token), None);
    };
    (parse_clock_time(start), parse_clock_time(end))
}

fn parse_clock_time(token: &str) -> Option<&str> {
    let bytes = token.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return None;
    }
    if !bytes
        .iter()
        .enumerate()
        .all(|(index, byte)| index == 2 || byte.is_ascii_digit())
    {
        return None;
    }

    let hour = token[..2].parse::<u8>().ok()?;
    let minute = token[3..].parse::<u8>().ok()?;
    (hour < 24 && minute < 60).then_some(token)
}

fn strip_event_annotations(text: &str) -> (String, serde_json::Map<String, Value>) {
    let chars = text.chars().collect::<Vec<_>>();
    let mut title = String::new();
    let mut metadata = serde_json::Map::new();
    let mut index = 0_usize;

    while index < chars.len() {
        let current = chars[index];
        let at_boundary = index == 0 || chars[index - 1].is_whitespace();

        if current == '@' && at_boundary {
            let mut key_end = index + 1;
            while key_end < chars.len()
                && (chars[key_end].is_ascii_alphanumeric() || matches!(chars[key_end], '_' | '-'))
            {
                key_end += 1;
            }
            if key_end < chars.len() && chars[key_end] == '(' {
                let mut value_end = key_end + 1;
                while value_end < chars.len() && chars[value_end] != ')' {
                    value_end += 1;
                }
                if value_end < chars.len() && chars[value_end] == ')' {
                    let key = chars[index + 1..key_end].iter().collect::<String>();
                    let value = chars[key_end + 1..value_end]
                        .iter()
                        .collect::<String>()
                        .trim()
                        .to_string();
                    if !key.is_empty() && !value.is_empty() {
                        metadata.insert(key, Value::String(value));
                        index = value_end + 1;
                        continue;
                    }
                }
            }
        }

        if current == '#' && at_boundary {
            let mut tag_end = index + 1;
            while tag_end < chars.len() && !chars[tag_end].is_whitespace() {
                tag_end += 1;
            }
            index = tag_end;
            continue;
        }

        title.push(current);
        index += 1;
    }

    (
        title.split_whitespace().collect::<Vec<_>>().join(" "),
        metadata,
    )
}

fn insert_dataview_blocks(
    transaction: &Transaction<'_>,
    document_id: &str,
    blocks: &[crate::RawDataviewBlock],
) -> Result<(), ScanError> {
    if blocks.is_empty() {
        return Ok(());
    }

    let mut statement = transaction.prepare_cached(
        "
        INSERT INTO dataview_blocks (
            id,
            document_id,
            language,
            block_index,
            byte_offset_start,
            byte_offset_end,
            line_number,
            raw_text
        )
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
        ",
    )?;
    for block in blocks {
        statement.execute(params![
            Ulid::new().to_string(),
            document_id,
            &block.language,
            i64::try_from(block.block_index).map_err(|_| ScanError::MetadataOverflow {
                field: "dataview_blocks.block_index",
                path: PathBuf::from(document_id),
            })?,
            i64::try_from(block.byte_range.start).map_err(|_| ScanError::MetadataOverflow {
                field: "dataview_blocks.byte_offset_start",
                path: PathBuf::from(document_id),
            })?,
            i64::try_from(block.byte_range.end).map_err(|_| ScanError::MetadataOverflow {
                field: "dataview_blocks.byte_offset_end",
                path: PathBuf::from(document_id),
            })?,
            i64::try_from(block.line_number).map_err(|_| ScanError::MetadataOverflow {
                field: "dataview_blocks.line_number",
                path: PathBuf::from(document_id),
            })?,
            &block.text,
        ])?;
    }
    Ok(())
}

fn insert_kanban_board(
    transaction: &Transaction<'_>,
    document_id: &str,
    parsed: &ParsedDocument,
    source: &str,
    config: &crate::VaultConfig,
) -> Result<(), ScanError> {
    let Some(board) = crate::kanban::extract_indexed_board(parsed, source, config) else {
        return Ok(());
    };

    transaction.execute(
        "
        INSERT INTO kanban_boards (
            document_id,
            format,
            settings_json,
            date_trigger,
            time_trigger
        )
        VALUES (?1, ?2, ?3, ?4, ?5)
        ",
        params![
            document_id,
            board.format,
            serde_json::to_string(&Value::Object(board.settings))
                .map_err(|error| ScanError::Io(std::io::Error::other(error)))?,
            board.date_trigger,
            board.time_trigger,
        ],
    )?;

    Ok(())
}

fn insert_tasks_blocks(
    transaction: &Transaction<'_>,
    document_id: &str,
    blocks: &[crate::RawTasksBlock],
) -> Result<(), ScanError> {
    if blocks.is_empty() {
        return Ok(());
    }

    let mut statement = transaction.prepare_cached(
        "
        INSERT INTO tasks_blocks (
            id,
            document_id,
            block_index,
            byte_offset_start,
            byte_offset_end,
            line_number,
            raw_text
        )
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
        ",
    )?;
    for block in blocks {
        statement.execute(params![
            Ulid::new().to_string(),
            document_id,
            i64::try_from(block.block_index).map_err(|_| ScanError::MetadataOverflow {
                field: "tasks_blocks.block_index",
                path: PathBuf::from(document_id),
            })?,
            i64::try_from(block.byte_range.start).map_err(|_| ScanError::MetadataOverflow {
                field: "tasks_blocks.byte_offset_start",
                path: PathBuf::from(document_id),
            })?,
            i64::try_from(block.byte_range.end).map_err(|_| ScanError::MetadataOverflow {
                field: "tasks_blocks.byte_offset_end",
                path: PathBuf::from(document_id),
            })?,
            i64::try_from(block.line_number).map_err(|_| ScanError::MetadataOverflow {
                field: "tasks_blocks.line_number",
                path: PathBuf::from(document_id),
            })?,
            &block.text,
        ])?;
    }
    Ok(())
}

fn insert_inline_expressions(
    transaction: &Transaction<'_>,
    document_id: &str,
    expressions: &[crate::RawInlineExpression],
) -> Result<(), ScanError> {
    if expressions.is_empty() {
        return Ok(());
    }

    let mut statement = transaction.prepare_cached(
        "
        INSERT INTO inline_expressions (
            id,
            document_id,
            expression,
            byte_offset_start,
            byte_offset_end,
            line_number
        )
        VALUES (?1, ?2, ?3, ?4, ?5, ?6)
        ",
    )?;
    for expression in expressions {
        statement.execute(params![
            Ulid::new().to_string(),
            document_id,
            &expression.expression,
            i64::try_from(expression.byte_range.start).map_err(|_| {
                ScanError::MetadataOverflow {
                    field: "inline_expressions.byte_offset_start",
                    path: PathBuf::from(document_id),
                }
            })?,
            i64::try_from(expression.byte_range.end).map_err(|_| ScanError::MetadataOverflow {
                field: "inline_expressions.byte_offset_end",
                path: PathBuf::from(document_id),
            })?,
            i64::try_from(expression.line_number).map_err(|_| ScanError::MetadataOverflow {
                field: "inline_expressions.line_number",
                path: PathBuf::from(document_id),
            })?,
        ])?;
    }
    Ok(())
}

fn clear_derived_rows(
    transaction: &Transaction<'_>,
    document_id: &str,
) -> Result<(), rusqlite::Error> {
    // Static SQL strings so prepare_cached can reuse them across calls.
    static CLEAR_STATEMENTS: &[&str] = &[
        "DELETE FROM kanban_boards WHERE document_id = ?1",
        "DELETE FROM events WHERE document_id = ?1",
        "DELETE FROM tasknotes_tasks WHERE document_id = ?1",
        "DELETE FROM task_properties WHERE task_id IN (SELECT id FROM tasks WHERE document_id = ?1)",
        "DELETE FROM tasks WHERE document_id = ?1",
        "DELETE FROM list_items WHERE document_id = ?1",
        "DELETE FROM dataview_blocks WHERE document_id = ?1",
        "DELETE FROM tasks_blocks WHERE document_id = ?1",
        "DELETE FROM inline_expressions WHERE document_id = ?1",
        "DELETE FROM headings WHERE document_id = ?1",
        "DELETE FROM block_refs WHERE document_id = ?1",
        "DELETE FROM silverbullet_refs WHERE source_document_id = ?1",
        "DELETE FROM silverbullet_targets WHERE document_id = ?1",
        "DELETE FROM links WHERE source_document_id = ?1",
        "DELETE FROM aliases WHERE document_id = ?1",
        "DELETE FROM tags WHERE document_id = ?1",
        "DELETE FROM properties WHERE document_id = ?1",
        "DELETE FROM property_values WHERE document_id = ?1",
        "DELETE FROM property_list_items WHERE document_id = ?1",
        "DELETE FROM search_chunk_content WHERE document_id = ?1",
        "DELETE FROM chunks WHERE document_id = ?1",
        "DELETE FROM diagnostics WHERE document_id = ?1",
        "DELETE FROM canvas_nodes WHERE canvas_document_id = ?1",
        "DELETE FROM canvas_edges WHERE canvas_document_id = ?1",
        "DELETE FROM excalidraw_drawings WHERE document_id = ?1",
        "DELETE FROM excalidraw_elements WHERE drawing_document_id = ?1",
        "DELETE FROM percent_comment_lines WHERE document_id = ?1",
        "DELETE FROM attachment_extractions WHERE document_id = ?1",
    ];
    for sql in CLEAR_STATEMENTS {
        transaction.prepare_cached(sql)?.execute([document_id])?;
    }
    Ok(())
}

fn flatten_heading_path(heading_path: &str) -> Result<String, ScanError> {
    let values = serde_json::from_str::<Vec<String>>(heading_path)
        .map_err(|error| ScanError::Io(std::io::Error::other(error)))?;
    Ok(values.join(" "))
}

fn resolve_all_links(
    transaction: &Transaction<'_>,
    mode: crate::LinkResolutionMode,
) -> Result<(), ScanError> {
    transaction.execute("DELETE FROM diagnostics WHERE kind = 'unresolved_link'", [])?;
    // Links from unchanged documents keep their previous resolution until reset here;
    // without this a removed alias or target would leave stale resolved targets behind.
    transaction.execute(
        "UPDATE links SET resolved_target_id = NULL WHERE resolved_target_id IS NOT NULL",
        [],
    )?;

    let documents = load_resolver_documents(transaction)?;
    let links = load_resolver_links(transaction)?;
    let index = ResolverIndex::build(&documents);

    let mut update_statement =
        transaction.prepare_cached("UPDATE links SET resolved_target_id = ?2 WHERE id = ?1")?;
    let mut diag_statement = transaction.prepare_cached(
        "
        INSERT INTO diagnostics (id, document_id, kind, message, detail, created_at)
        VALUES (?1, ?2, 'unresolved_link', ?3, ?4, ?5)
        ",
    )?;
    let timestamp = current_timestamp()?;
    for link in &links {
        let resolution = index.resolve(&link.resolver_link, mode);
        // Only UPDATE links that actually resolved — every link was reset to NULL above.
        if resolution.resolved_target_id.is_some() {
            update_statement.execute(params![link.id, resolution.resolved_target_id])?;
        }

        if let Some(problem) = resolution.problem {
            diag_statement.execute(params![
                Ulid::new().to_string(),
                link.resolver_link.source_document_id,
                resolution_problem_message(&problem, &link.resolver_link),
                serde_json::to_string(&resolution_problem_detail(
                    &problem,
                    &link.resolver_link,
                    link.byte_offset,
                ))
                .map_err(|error| ScanError::Io(std::io::Error::other(error)))?,
                &timestamp,
            ])?;
        }
    }

    Ok(())
}

const META_SILVERBULLET_SCOPES: &str = "silverbullet_scopes";

struct SilverBulletLinkRow {
    id: String,
    source_document_id: String,
    source_path: String,
    raw_text: String,
    target: Option<String>,
    heading: Option<String>,
    block: Option<String>,
    link_kind: LinkKind,
    byte_offset: i64,
}

/// Resolves the links of notes in SilverBullet space folders the way
/// SilverBullet does, replacing what the ordinary pass stored for them,
/// and records each link's parsed reference and how SilverBullet and
/// Obsidian resolution disagree. Runs after the ordinary pass when links
/// were re-resolved (`changed`) or the scopes changed; a vault without
/// space folders only reads one `meta` row.
fn resolve_silverbullet_links(
    transaction: &Transaction<'_>,
    config: &crate::VaultConfig,
    changed: bool,
) -> Result<(), ScanError> {
    use crate::silverbullet::{SpaceLinkInput, SpaceScopes};

    let scopes = SpaceScopes::from_config(config);
    let fingerprint = scopes.fingerprint();
    let stored: Option<String> = transaction
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [META_SILVERBULLET_SCOPES],
            |row| row.get(0),
        )
        .optional()?;
    let unchanged_scopes = stored.as_deref().unwrap_or_default() == fingerprint;
    if unchanged_scopes && (scopes.is_empty() || !changed) {
        return Ok(());
    }
    transaction.execute("DELETE FROM silverbullet_refs", [])?;
    transaction.execute(
        "DELETE FROM diagnostics WHERE kind = 'silverbullet_link'",
        [],
    )?;
    transaction.execute(
        "INSERT INTO meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![META_SILVERBULLET_SCOPES, fingerprint],
    )?;
    if scopes.is_empty() {
        return Ok(());
    }

    let documents = load_resolver_documents(transaction)?;
    let space = build_space_links(transaction, scopes, &documents)?;
    let obsidian = ResolverIndex::build(&documents);
    let links = load_silverbullet_links(transaction, space.scopes())?;
    let mut writer = SilverBulletLinkWriter::new(transaction, &documents)?;
    for link in &links {
        let input = SpaceLinkInput {
            source_path: &link.source_path,
            link_kind: link.link_kind,
            raw_text: &link.raw_text,
            target: link.target.as_deref(),
            heading: link.heading.as_deref(),
            block: link.block.as_deref(),
        };
        let Some(resolution) = space.resolve(&input) else {
            continue;
        };
        let obsidian_id = obsidian
            .resolve(
                &ResolverLink {
                    source_document_id: link.source_document_id.clone(),
                    source_path: link.source_path.clone(),
                    target_path_candidate: link.target.clone(),
                    link_kind: link.link_kind,
                },
                config.link_resolution,
            )
            .resolved_target_id;
        writer.write(link, &resolution, obsidian_id.as_deref())?;
    }
    Ok(())
}

/// Every document, and the anchors notes in space folders declare.
fn build_space_links(
    transaction: &Transaction<'_>,
    scopes: crate::silverbullet::SpaceScopes,
    documents: &[ResolverDocument],
) -> Result<crate::silverbullet::SpaceLinks, ScanError> {
    let anchors = crate::silverbullet::load_space_anchors(transaction)?;
    Ok(
        crate::silverbullet::space_links(scopes, documents, &anchors)
            .expect("scopes should not be empty"),
    )
}

/// The links of notes inside `scopes`.
fn load_silverbullet_links(
    transaction: &Transaction<'_>,
    scopes: &crate::silverbullet::SpaceScopes,
) -> Result<Vec<SilverBulletLinkRow>, ScanError> {
    let mut statement = transaction.prepare(
        "SELECT l.id, l.source_document_id, s.path, l.raw_text, l.target_path_candidate,
             l.target_heading, l.target_block, l.link_kind, l.byte_offset
         FROM links l
         JOIN documents s ON s.id = l.source_document_id
         ORDER BY s.path, l.byte_offset",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(SilverBulletLinkRow {
            id: row.get(0)?,
            source_document_id: row.get(1)?,
            source_path: row.get(2)?,
            raw_text: row.get(3)?,
            target: row.get(4)?,
            heading: row.get(5)?,
            block: row.get(6)?,
            link_kind: parse_link_kind(&row.get::<_, String>(7)?),
            byte_offset: row.get(8)?,
        })
    })?;
    let mut links = Vec::new();
    for row in rows {
        let row = row?;
        if scopes.scope_of(&row.source_path).is_some() {
            links.push(row);
        }
    }
    Ok(links)
}

/// Stores SilverBullet resolutions: the resolved target, the parsed
/// reference, unresolved and ambiguous links, and disagreements.
struct SilverBulletLinkWriter<'t, 'd> {
    clear_diagnostics: rusqlite::CachedStatement<'t>,
    update_link: rusqlite::CachedStatement<'t>,
    insert_ref: rusqlite::CachedStatement<'t>,
    insert_diagnostic: rusqlite::CachedStatement<'t>,
    timestamp: String,
    cleared: HashSet<String>,
    path_by_id: HashMap<&'d str, &'d str>,
    id_by_path: HashMap<&'d str, &'d str>,
}

impl<'t, 'd> SilverBulletLinkWriter<'t, 'd> {
    fn new(
        transaction: &'t Transaction<'_>,
        documents: &'d [ResolverDocument],
    ) -> Result<Self, ScanError> {
        Ok(Self {
            clear_diagnostics: transaction.prepare_cached(
                "DELETE FROM diagnostics WHERE document_id = ?1 AND kind = 'unresolved_link'",
            )?,
            update_link: transaction
                .prepare_cached("UPDATE links SET resolved_target_id = ?2 WHERE id = ?1")?,
            insert_ref: transaction.prepare_cached(
                "INSERT INTO silverbullet_refs (link_id, source_document_id, space_folder,
                     reference, path, meta, detail_kind, detail, resolved_path, ambiguous)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )?,
            insert_diagnostic: transaction.prepare_cached(
                "INSERT INTO diagnostics (id, document_id, kind, message, detail, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?,
            timestamp: current_timestamp()?,
            cleared: HashSet::new(),
            path_by_id: documents
                .iter()
                .map(|document| (document.id.as_str(), document.path.as_str()))
                .collect(),
            id_by_path: documents
                .iter()
                .map(|document| (document.path.as_str(), document.id.as_str()))
                .collect(),
        })
    }

    fn write(
        &mut self,
        link: &SilverBulletLinkRow,
        resolution: &crate::silverbullet::SpaceLinkResolution,
        obsidian_id: Option<&str>,
    ) -> Result<(), ScanError> {
        use crate::silverbullet::{compare_with_obsidian, RefDetail, SpaceTarget};

        // The ordinary pass's problems for this note give way to these.
        if self.cleared.insert(link.source_document_id.clone()) {
            self.clear_diagnostics.execute([&link.source_document_id])?;
        }
        self.update_link
            .execute(params![link.id, resolution.resolved_id()])?;
        let reference = resolution.reference.as_ref();
        let (detail_kind, detail) = match reference.and_then(|reference| reference.detail.as_ref())
        {
            Some(RefDetail::Header(header)) => (Some("header"), Some(header.clone())),
            Some(RefDetail::Anchor(name)) => (Some("anchor"), Some(name.clone())),
            Some(RefDetail::Position(offset)) => (Some("position"), Some(offset.to_string())),
            Some(RefDetail::LineColumn { line, column }) => {
                (Some("line-column"), Some(format!("{line}:{column}")))
            }
            None => (None, None),
        };
        let (resolved_path, candidates) = match &resolution.target {
            SpaceTarget::Resolved {
                space_path,
                candidates,
                ..
            } => (Some(space_path.as_str()), candidates.as_slice()),
            _ => (None, &[][..]),
        };
        self.insert_ref.execute(params![
            link.id,
            link.source_document_id,
            resolution.scope_folder,
            resolution.reference_text,
            reference.map(|reference| reference.path.as_str()),
            resolution.is_meta(),
            detail_kind,
            detail,
            resolved_path,
            candidates.len() > 1,
        ])?;

        let target = link.target.as_deref().unwrap_or("(self)");
        match &resolution.target {
            // Meta links name SilverBullet's own `Library/` pages, which
            // Vulcan does not hold.
            SpaceTarget::Missing { .. } if !resolution.is_meta() => {
                let anchor = match reference {
                    Some(reference) if reference.path.is_empty() => match &reference.detail {
                        Some(RefDetail::Anchor(name)) => Some(name.as_str()),
                        _ => None,
                    },
                    _ => None,
                };
                let message = match anchor {
                    Some(name) => format!("No `${name}` anchor in the SilverBullet space"),
                    None => format!("Unresolved link target: {target}"),
                };
                let detail = json!({
                    "reason": "unresolved",
                    "target": link.target,
                    "byte_offset": link.byte_offset,
                    "semantics": "silverbullet",
                    "anchor": anchor,
                });
                self.diagnostic(link, "unresolved_link", &message, &detail)?;
            }
            SpaceTarget::Resolved {
                vault_path,
                candidates,
                ..
            } if candidates.len() > 1 => {
                let matches = candidates
                    .iter()
                    .filter_map(|path| self.id_by_path.get(path.as_str()).copied())
                    .collect::<Vec<_>>();
                let detail = json!({
                    "reason": "ambiguous",
                    "target": link.target,
                    "matches": matches,
                    "byte_offset": link.byte_offset,
                    "semantics": "silverbullet",
                });
                let message =
                    format!("Ambiguous link target: {target} (SilverBullet follows {vault_path})");
                self.diagnostic(link, "unresolved_link", &message, &detail)?;
            }
            _ => {}
        }

        let obsidian_path = obsidian_id.and_then(|id| self.path_by_id.get(id).copied());
        if let Some(disagreement) = compare_with_obsidian(resolution, obsidian_path) {
            let mut detail = serde_json::to_value(&disagreement)
                .map_err(|error| ScanError::Io(std::io::Error::other(error)))?;
            detail["reason"] = json!(disagreement.kind.as_str());
            detail["target"] = json!(link.target);
            detail["raw_text"] = json!(link.raw_text);
            detail["byte_offset"] = json!(link.byte_offset);
            let message = disagreement.message(&link.raw_text);
            self.diagnostic(link, "silverbullet_link", &message, &detail)?;
        }
        Ok(())
    }

    fn diagnostic(
        &mut self,
        link: &SilverBulletLinkRow,
        kind: &str,
        message: &str,
        detail: &Value,
    ) -> Result<(), ScanError> {
        self.insert_diagnostic.execute(params![
            Ulid::new().to_string(),
            link.source_document_id,
            kind,
            message,
            detail.to_string(),
            &self.timestamp,
        ])?;
        Ok(())
    }
}

/// Resolve only links originating from the given document IDs.
/// Used when documents were updated but no documents were added/deleted
/// (so the target pool is unchanged and only source links need re-resolution).
fn resolve_changed_links(
    transaction: &Transaction<'_>,
    mode: crate::LinkResolutionMode,
    changed_document_ids: &[String],
) -> Result<(), ScanError> {
    if changed_document_ids.is_empty() {
        return Ok(());
    }

    // Delete diagnostics only for the changed documents.
    let mut delete_diag_statement = transaction.prepare_cached(
        "DELETE FROM diagnostics WHERE document_id = ?1 AND kind = 'unresolved_link'",
    )?;
    for doc_id in changed_document_ids {
        delete_diag_statement.execute([doc_id])?;
    }

    // Load only links from changed documents.
    // One JSON array parameter, whatever the number of changed documents.
    let id_list = serde_json::to_string(changed_document_ids).unwrap_or_default();
    let sql = "
        SELECT l.id, l.source_document_id, s.path, l.target_path_candidate, l.link_kind,
            l.byte_offset
        FROM links l
        JOIN documents s ON s.id = l.source_document_id
        WHERE l.source_document_id IN (SELECT value FROM json_each(?1))
        ORDER BY l.byte_offset
        ";
    let mut statement = transaction.prepare(sql)?;
    let rows = statement.query_map([&id_list], |row| {
        Ok(ResolverLinkRow {
            id: row.get(0)?,
            resolver_link: ResolverLink {
                source_document_id: row.get(1)?,
                source_path: row.get(2)?,
                target_path_candidate: row.get(3)?,
                link_kind: parse_link_kind(&row.get::<_, String>(4)?),
            },
            byte_offset: row.get(5)?,
        })
    })?;
    let links = rows.collect::<Result<Vec<_>, _>>()?;

    // A prose-only note (including one whose last link was removed) has no
    // targets to resolve. Clear its old diagnostics above, but avoid loading
    // every document and alias in the vault.
    if links.is_empty() {
        return Ok(());
    }
    // Index only the documents these links could match: resolution is the
    // same, without building lookups for the whole vault.
    let candidates = crate::resolver::ResolverCandidates::for_links(
        &links
            .iter()
            .map(|link| &link.resolver_link)
            .collect::<Vec<_>>(),
    );
    let documents = load_resolver_documents(transaction)?
        .into_iter()
        .filter(|document| candidates.admits(document))
        .collect::<Vec<_>>();
    let index = ResolverIndex::build(&documents);

    let mut update_statement = transaction.prepare_cached(
        "UPDATE links SET resolved_target_id = ?2 WHERE id = ?1 AND resolved_target_id IS NOT ?2",
    )?;
    let mut diag_statement = transaction.prepare_cached(
        "
        INSERT INTO diagnostics (id, document_id, kind, message, detail, created_at)
        VALUES (?1, ?2, 'unresolved_link', ?3, ?4, ?5)
        ",
    )?;
    let timestamp = current_timestamp()?;
    for link in &links {
        let resolution = index.resolve(&link.resolver_link, mode);
        // Links of unchanged documents may lose their target to a rename or
        // removed alias, so an unresolved link is written as NULL too.
        update_statement.execute(params![link.id, resolution.resolved_target_id])?;
        if let Some(problem) = resolution.problem {
            diag_statement.execute(params![
                Ulid::new().to_string(),
                link.resolver_link.source_document_id,
                resolution_problem_message(&problem, &link.resolver_link),
                serde_json::to_string(&resolution_problem_detail(
                    &problem,
                    &link.resolver_link,
                    link.byte_offset,
                ))
                .map_err(|error| ScanError::Io(std::io::Error::other(error)))?,
                &timestamp,
            ])?;
        }
    }

    Ok(())
}

/// Every indexed document as the link resolver sees it, whatever a reader
/// may read; `None` without a cache. Renderers resolve links over this
/// universe, as the index does, and then decide whether to show the target.
#[must_use]
pub fn load_indexed_resolver_documents(paths: &VaultPaths) -> Option<Vec<ResolverDocument>> {
    if !paths.cache_db().exists() {
        return None;
    }
    let database = CacheDatabase::open(paths).ok()?;
    load_resolver_documents(database.connection()).ok()
}

fn load_resolver_documents(connection: &Connection) -> Result<Vec<ResolverDocument>, ScanError> {
    // The narrow table mirrors every document's path, file name, and
    // aliases in this transaction (triggers), and its covering identity
    // index serves them without reading wide `documents` rows.
    let mut statement = connection.prepare_cached(
        "SELECT document_id, path, filename, aliases FROM note_query ORDER BY path",
    )?;
    let rows = statement.query_map([], |row| {
        let aliases = row.get::<_, String>(3)?;
        let mut aliases = if aliases == "[]" {
            Vec::new()
        } else {
            serde_json::from_str::<Vec<String>>(&aliases).unwrap_or_default()
        };
        aliases.sort();
        Ok(ResolverDocument {
            id: row.get(0)?,
            path: row.get(1)?,
            filename: row.get(2)?,
            aliases,
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>().map_err(ScanError::from)
}

fn load_resolver_links(transaction: &Transaction<'_>) -> Result<Vec<ResolverLinkRow>, ScanError> {
    let mut statement = transaction.prepare(
        "
        SELECT
            l.id,
            l.source_document_id,
            s.path,
            l.target_path_candidate,
            l.link_kind,
            l.byte_offset
        FROM links l
        JOIN documents s ON s.id = l.source_document_id
        ORDER BY l.byte_offset
        ",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(ResolverLinkRow {
            id: row.get(0)?,
            resolver_link: ResolverLink {
                source_document_id: row.get(1)?,
                source_path: row.get(2)?,
                target_path_candidate: row.get(3)?,
                link_kind: parse_link_kind(&row.get::<_, String>(4)?),
            },
            byte_offset: row.get(5)?,
        })
    })?;

    rows.collect::<Result<Vec<_>, _>>().map_err(ScanError::from)
}

fn resolution_problem_message(problem: &LinkResolutionProblem, link: &ResolverLink) -> String {
    let target = link.target_path_candidate.as_deref().unwrap_or("(self)");
    match problem {
        LinkResolutionProblem::Unresolved => format!("Unresolved link target: {target}"),
        LinkResolutionProblem::Ambiguous(_) => format!("Ambiguous link target: {target}"),
        LinkResolutionProblem::OutsideVault => {
            format!("Link target leaves the vault root: {target}")
        }
    }
}

fn resolution_problem_detail(
    problem: &LinkResolutionProblem,
    link: &ResolverLink,
    byte_offset: i64,
) -> serde_json::Value {
    let mut detail = resolution_problem_reason(problem, link, byte_offset);
    // Doctor reports canvas references in their own section.
    if link.link_kind == LinkKind::CanvasFileRef {
        detail["link_kind"] = json!("canvas_file_ref");
    }
    detail
}

fn resolution_problem_reason(
    problem: &LinkResolutionProblem,
    link: &ResolverLink,
    byte_offset: i64,
) -> serde_json::Value {
    match problem {
        LinkResolutionProblem::Unresolved => json!({
            "reason": "unresolved",
            "target": link.target_path_candidate,
            "byte_offset": byte_offset,
        }),
        LinkResolutionProblem::Ambiguous(matches) => json!({
            "reason": "ambiguous",
            "target": link.target_path_candidate,
            "matches": matches,
            "byte_offset": byte_offset,
        }),
        LinkResolutionProblem::OutsideVault => json!({
            "reason": "outside_vault",
            "target": link.target_path_candidate,
            "byte_offset": byte_offset,
        }),
    }
}

pub(crate) fn parse_link_kind(link_kind: &str) -> LinkKind {
    match link_kind {
        "wikilink" => LinkKind::Wikilink,
        "embed" => LinkKind::Embed,
        "external" => LinkKind::External,
        "canvas_file_ref" => LinkKind::CanvasFileRef,
        _ => LinkKind::Markdown,
    }
}

struct ResolverLinkRow {
    id: String,
    resolver_link: ResolverLink,
    /// Where the link starts in its source note, for diagnostics.
    byte_offset: i64,
}

fn link_kind_name(link_kind: LinkKind) -> &'static str {
    match link_kind {
        LinkKind::Wikilink => "wikilink",
        LinkKind::Markdown => "markdown",
        LinkKind::Embed => "embed",
        LinkKind::External => "external",
        LinkKind::CanvasFileRef => "canvas_file_ref",
    }
}

fn origin_context_name(origin_context: OriginContext) -> &'static str {
    match origin_context {
        OriginContext::Body => "body",
        OriginContext::Frontmatter => "frontmatter",
        OriginContext::Property => "property",
    }
}

fn diagnostic_kind_name(kind: ParseDiagnosticKind) -> &'static str {
    match kind {
        ParseDiagnosticKind::MalformedFrontmatter | ParseDiagnosticKind::ResourceLimit => {
            "parse_error"
        }
        ParseDiagnosticKind::HtmlLink
        | ParseDiagnosticKind::LinkInComment
        | ParseDiagnosticKind::UnsupportedSyntax => "unsupported_syntax",
    }
}

fn current_timestamp() -> Result<String, ScanError> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_secs()
        .to_string())
}

fn document_index_version(kind: DocumentKind, path: &str, config: &crate::VaultConfig) -> u32 {
    match kind {
        DocumentKind::Attachment => attachment_index_version(config),
        DocumentKind::Note => silverbullet_note_version(path, config).unwrap_or(PARSER_VERSION),
        DocumentKind::Base => PARSER_VERSION,
        // Distinct from every parser version, so canvases indexed as
        // attachments before are re-read; the parser's version is mixed in,
        // as it reads the links in text nodes.
        DocumentKind::Canvas => {
            0x4356_0000 | ((PARSER_VERSION & 0xff) << 8) | crate::canvas::CANVAS_INDEX_VERSION
        }
        // Likewise for drawings, which were attachments before. Drawings in
        // notes follow PARSER_VERSION.
        DocumentKind::Excalidraw => 0x4558_0000 | crate::excalidraw::EXCALIDRAW_INDEX_VERSION,
    }
}

/// Bumped when what the scan reads from notes in space folders changes
/// (2: constructs, directive-free links, `%%` as text).
const SILVERBULLET_INDEX_VERSION: u32 = 2;

/// Whether `[silverbullet]` declares any space folder.
fn silverbullet_configured(config: &crate::VaultConfig) -> bool {
    !config.silverbullet.spaces.is_empty() || config.silverbullet.routes
}

/// The index version of a note inside a SilverBullet space folder, which
/// also stores its anchors and headers: distinct from every parser version
/// and from other scopes, so a note is reindexed when it enters, leaves, or
/// moves between scopes. `None` outside every scope.
fn silverbullet_note_version(path: &str, config: &crate::VaultConfig) -> Option<u32> {
    if !silverbullet_configured(config) {
        return None;
    }
    let scopes = crate::silverbullet::SpaceScopes::from_config(config);
    let scope = scopes.scope_of(path)?;
    let mut hasher = blake3::Hasher::new();
    hasher.update(&PARSER_VERSION.to_le_bytes());
    hasher.update(&SILVERBULLET_INDEX_VERSION.to_le_bytes());
    hasher.update(scope.folder.as_bytes());
    hasher.update(&[0]);
    hasher.update(scope.space_folder.as_bytes());
    let digest = hasher.finalize();
    let bytes: [u8; 4] = digest.as_bytes()[..4]
        .try_into()
        .expect("digest should contain four bytes");
    Some(0x5342_0000 | (u32::from_le_bytes(bytes) & 0xffff))
}

fn attachment_index_version(config: &crate::VaultConfig) -> u32 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&crate::EXTRACTION_VERSION.to_le_bytes());
    if let Some(extraction) = config.extraction.as_ref() {
        let serialized =
            serde_json::to_vec(extraction).expect("attachment extraction config should serialize");
        hasher.update(&serialized);
    } else {
        hasher.update(b"disabled");
    }
    let digest = hasher.finalize();
    u32::from_le_bytes(
        digest.as_bytes()[..4]
            .try_into()
            .expect("digest should contain four bytes"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        load_vault_config, AttachmentExtractionConfig, LinkResolutionMode, LinkStylePreference,
    };
    use crate::expression::eval::{evaluate, EvalContext};
    use crate::expression::parse::Parser;
    use crate::file_metadata::FileMetadataResolver;
    use crate::properties::load_note_index;
    use crate::{search_vault, SearchQuery};
    use serde_json::{json, Value};
    use std::collections::BTreeMap;
    use tempfile::TempDir;

    /// A vault big enough that its first scan spills pages into the cache
    /// file before it commits: notes of about 40 KB linking to each other.
    fn spilling_vault(root: &Path, notes: usize) {
        let body = "lantern words to fill the full-text index and the page cache. ".repeat(640);
        for index in 0..notes {
            fs::write(
                root.join(format!("note-{index:04}.md")),
                format!(
                    "---\nindex: {index}\n---\n# Note {index}\n\nSee [[note-{:04}]].\n\n{body}\n",
                    (index + 1) % notes
                ),
            )
            .unwrap();
        }
    }

    /// What a scan left in the cache, for comparing two caches of one vault.
    fn cache_fingerprint(paths: &VaultPaths) -> (Vec<(String, Vec<u8>)>, i64, i64, i64) {
        let database = CacheDatabase::open(paths).unwrap();
        let connection = database.connection();
        let integrity: String = connection
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .unwrap();
        assert_eq!(integrity, "ok");
        let journal: String = connection
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(journal, "wal");
        let mut statement = connection
            .prepare("SELECT path, content_hash FROM documents ORDER BY path")
            .unwrap();
        let documents = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let resolved = connection
            .query_row(
                "SELECT COUNT(*) FROM links WHERE resolved_target_id IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let matches = connection
            .query_row(
                "SELECT COUNT(*) FROM search_chunks_fts WHERE search_chunks_fts MATCH 'lantern'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        (
            documents,
            count_rows(connection, "links"),
            resolved,
            matches,
        )
    }

    /// A first scan stopped while it writes rolls back through its journal:
    /// the cache is empty and in WAL mode again, and the next scan fills it
    /// as an uninterrupted one does (QRY.10).
    #[test]
    fn a_stopped_first_scan_leaves_an_empty_cache_and_the_next_one_fills_it() {
        let temp = TempDir::new().unwrap();
        let paths = VaultPaths::new(temp.path());
        crate::initialize_vulcan_dir(&paths).unwrap();
        // Stopping is checked between batches of files.
        let notes = full_scan_prepare_batch_size() + 20;
        spilling_vault(temp.path(), notes);
        let processed = std::cell::Cell::new(0);
        let result = scan_vault_with_progress_until(
            &paths,
            ScanMode::Incremental,
            &mut |progress: ScanProgress| {
                if progress.phase == ScanPhase::ScanningFiles {
                    processed.set(progress.processed);
                }
            },
            &|| processed.get() > 0,
        );
        assert!(matches!(result, Err(ScanError::Cancelled)), "{result:?}");
        assert!(!paths.cache_db().with_extension("db-journal").exists());
        let (documents, links, _, _) = cache_fingerprint(&paths);
        assert!(documents.is_empty());
        assert_eq!(links, 0);

        assert_eq!(
            scan_vault(&paths, ScanMode::Incremental).unwrap().added,
            notes
        );
        let clean = TempDir::new().unwrap();
        let clean_paths = VaultPaths::new(clean.path());
        crate::initialize_vulcan_dir(&clean_paths).unwrap();
        spilling_vault(clean.path(), notes);
        scan_vault(&clean_paths, ScanMode::Incremental).unwrap();
        let fingerprint = cache_fingerprint(&paths);
        assert_eq!(fingerprint, cache_fingerprint(&clean_paths));
        assert_eq!(fingerprint.2, i64::try_from(notes).unwrap());
    }

    /// A first scan killed while it writes leaves a hot journal that the
    /// next open rolls back; the next scan then fills the cache as an
    /// uninterrupted one does (QRY.10). The scan runs in a child process
    /// (this test again), which aborts from its progress callback.
    #[test]
    fn a_crashed_first_scan_rolls_back_and_the_next_one_fills_it() {
        const CHILD_VAULT: &str = "VULCAN_CRASHED_FIRST_SCAN_VAULT";
        const NOTES: usize = 400;
        if let Some(root) = std::env::var_os(CHILD_VAULT) {
            let paths = VaultPaths::new(Path::new(&root));
            let _ = scan_vault_with_progress(&paths, ScanMode::Incremental, |progress| {
                if progress.phase == ScanPhase::ScanningFiles && progress.processed >= NOTES - 10 {
                    std::process::abort();
                }
            });
            return;
        }
        let temp = TempDir::new().unwrap();
        let paths = VaultPaths::new(temp.path());
        crate::initialize_vulcan_dir(&paths).unwrap();
        spilling_vault(temp.path(), NOTES);
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "scan::tests::a_crashed_first_scan_rolls_back_and_the_next_one_fills_it",
                "--nocapture",
            ])
            .env(CHILD_VAULT, temp.path())
            .output()
            .unwrap();
        assert!(
            !output.status.success(),
            "the child scan should have aborted"
        );
        // Pages were spilled into the cache file, so the journal is hot.
        assert!(paths.cache_db().with_extension("db-journal").exists());

        let (documents, links, _, _) = cache_fingerprint(&paths);
        assert!(documents.is_empty());
        assert_eq!(links, 0);
        assert_eq!(
            scan_vault(&paths, ScanMode::Incremental).unwrap().added,
            NOTES
        );
        let clean = TempDir::new().unwrap();
        let clean_paths = VaultPaths::new(clean.path());
        crate::initialize_vulcan_dir(&clean_paths).unwrap();
        spilling_vault(clean.path(), NOTES);
        scan_vault(&clean_paths, ScanMode::Incremental).unwrap();
        assert_eq!(cache_fingerprint(&paths), cache_fingerprint(&clean_paths));
    }

    #[test]
    fn data_templates_are_not_discovered() {
        let temp = TempDir::new().unwrap();
        let paths = VaultPaths::new(temp.path());
        crate::initialize_vulcan_dir(&paths).unwrap();
        fs::write(
            paths.config_file(),
            "[data_templates]\nfolder = \"Templates/Data\"\n",
        )
        .unwrap();
        fs::create_dir_all(temp.path().join("Templates/Data")).unwrap();
        fs::write(temp.path().join("Note.md"), "# Note\n").unwrap();
        fs::write(temp.path().join("Clip.knap.md"), "# {{ title }}\n").unwrap();
        fs::write(temp.path().join("Raw.knap"), "{{ x }}").unwrap();
        fs::write(
            temp.path().join("Templates/Data/book.md"),
            "- [ ] {{ task }}\n",
        )
        .unwrap();
        fs::write(temp.path().join("Templates/Other.md"), "# Other\n").unwrap();
        let discovered = discover_relative_paths(temp.path()).unwrap();
        assert!(
            discovered
                .iter()
                .all(|path| !path.contains("knap") && !path.starts_with("Templates/Data/")),
            "{discovered:?}"
        );
        assert!(discovered.contains(&"Note.md".to_owned()));
        assert!(discovered.contains(&"Templates/Other.md".to_owned()));
        assert_eq!(
            discovery_includes(temp.path(), &temp.path().join("Clip.knap.md")),
            Some(false)
        );
        assert_eq!(
            discovery_includes(temp.path(), &temp.path().join("Note.md")),
            Some(true)
        );
    }

    #[test]
    fn incremental_preparation_is_batched_and_late_errors_roll_back() {
        let temp = TempDir::new().unwrap();
        let paths = VaultPaths::new(temp.path());
        crate::initialize_vulcan_dir(&paths).unwrap();
        scan_vault(&paths, ScanMode::Full).unwrap();
        let count = full_scan_prepare_batch_size() + 1;
        for index in 0..count {
            fs::write(
                temp.path().join(format!("note-{index:05}.md")),
                "# Searchable\ncontent\n",
            )
            .unwrap();
        }
        let discovered = discover_files(temp.path()).unwrap();
        let last = discovered.last().unwrap().absolute_path.clone();
        let mut injected = false;
        let result = scan_vault_with_progress(&paths, ScanMode::Incremental, |progress| {
            if progress.phase == ScanPhase::ScanningFiles && progress.added == 1 && !injected {
                // If all files had already been prepared this would go unnoticed.
                fs::write(&last, [0xff, 0xfe]).unwrap();
                injected = true;
            }
        });
        assert!(injected);
        assert!(result.is_err());
        let database = CacheDatabase::open(&paths).unwrap();
        assert_eq!(count_rows(database.connection(), "documents"), 0);
        drop(database);
        fs::write(&last, "# Searchable\nrepaired\n").unwrap();
        assert_eq!(
            scan_vault(&paths, ScanMode::Incremental).unwrap().added,
            count
        );
        assert_eq!(
            scan_vault(&paths, ScanMode::Incremental).unwrap().unchanged,
            count
        );
        let database = CacheDatabase::open(&paths).unwrap();
        assert!(database.connection().query_row(
            "SELECT COUNT(*) FROM search_chunks_fts WHERE search_chunks_fts MATCH 'Searchable'", [],
            |row| row.get::<_, i64>(0),
        ).unwrap() > 0);
    }

    #[test]
    fn a_stopped_scan_commits_nothing_in_either_mode() {
        let temp = TempDir::new().unwrap();
        let paths = VaultPaths::new(temp.path());
        crate::initialize_vulcan_dir(&paths).unwrap();
        fs::write(temp.path().join("kept.md"), "# Kept\n").unwrap();
        scan_vault(&paths, ScanMode::Full).unwrap();
        for index in 0..5 {
            fs::write(temp.path().join(format!("new-{index}.md")), "# New\n").unwrap();
        }
        fs::remove_file(temp.path().join("kept.md")).unwrap();
        for mode in [ScanMode::Incremental, ScanMode::Full] {
            let error =
                scan_vault_with_progress_until(&paths, mode, &mut |_| {}, &|| true).unwrap_err();
            assert!(matches!(error, ScanError::Cancelled), "{error}");
            let database = CacheDatabase::open(&paths).unwrap();
            assert_eq!(
                count_rows(database.connection(), "documents"),
                1,
                "{mode:?}"
            );
        }
        // Not stopped, the same scan goes through.
        let summary =
            scan_vault_with_progress_until(&paths, ScanMode::Incremental, &mut |_| {}, &|| false)
                .unwrap();
        assert_eq!((summary.added, summary.deleted), (5, 1));
    }

    #[test]
    fn property_catalog_skips_body_and_value_edits_and_removes_last_use() {
        let temp = TempDir::new().unwrap();
        let paths = VaultPaths::new(temp.path());
        crate::initialize_vulcan_dir(&paths).unwrap();
        let note = temp.path().join("note.md");
        fs::write(&note, "---\nstatus: initial\n---\nBody\n").unwrap();
        scan_vault(&paths, ScanMode::Full).unwrap();
        for source in [
            "---\nstatus: initial\n---\nLonger body\n",
            "---\nstatus: changed-value\n---\nBody\n",
        ] {
            fs::write(&note, source).unwrap();
            let mut refreshed = false;
            let result = scan_vault_with_progress(&paths, ScanMode::Incremental, |progress| {
                refreshed |= progress.phase == ScanPhase::RefreshingPropertyCatalog;
            })
            .unwrap();
            assert_eq!(result.updated, 1);
            assert!(
                !refreshed,
                "unchanged membership must not recount catalog usage"
            );
        }
        fs::write(&note, "No properties remain\n").unwrap();
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        let database = CacheDatabase::open(&paths).unwrap();
        assert_eq!(
            database
                .connection()
                .query_row(
                    "SELECT COUNT(*) FROM property_catalog WHERE key = 'status'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap(),
            0
        );
    }

    #[test]
    fn property_catalog_reconciles_unused_configured_types_without_body_changes() {
        let temp = TempDir::new().unwrap();
        let paths = VaultPaths::new(temp.path());
        crate::initialize_vulcan_dir(&paths).unwrap();
        fs::write(
            temp.path().join("note.md"),
            "---\nstatus: ready\n---\nBody\n",
        )
        .unwrap();
        scan_vault(&paths, ScanMode::Full).unwrap();
        fs::create_dir(temp.path().join(".obsidian")).unwrap();
        let config = temp.path().join(".obsidian/types.json");
        for source in [r#"{"unused":"text"}"#, r#"{"unused":"number"}"#, "{}"] {
            fs::write(&config, source).unwrap();
            scan_vault(&paths, ScanMode::Incremental).unwrap();
            let before =
                property_catalog_signature_rows(CacheDatabase::open(&paths).unwrap().connection());
            assert_eq!(
                before.iter().any(|row| row["key"] == "unused"),
                source != "{}"
            );
            scan_vault(&paths, ScanMode::Full).unwrap();
            assert_eq!(
                before,
                property_catalog_signature_rows(CacheDatabase::open(&paths).unwrap().connection())
            );
        }
        // An empty vault still exposes configured types after clearing its cache.
        fs::write(&config, r#"{"unused":"text"}"#).unwrap();
        fs::remove_file(temp.path().join("note.md")).unwrap();
        scan_vault(&paths, ScanMode::Full).unwrap();
        let mut database = CacheDatabase::open(&paths).unwrap();
        database.rebuild_with(|_| Ok::<_, CacheError>(())).unwrap();
        drop(database);
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        assert!(
            property_catalog_signature_rows(CacheDatabase::open(&paths).unwrap().connection())
                .iter()
                .any(|row| row["key"] == "unused")
        );
    }

    #[test]
    fn link_free_changes_clear_diagnostics_without_loading_resolver_targets() {
        let mut connection = Connection::open_in_memory().unwrap();
        // Deliberately omit the aliases table and target-only document columns:
        // attempting to construct the full resolver would fail this test.
        connection
            .execute_batch(
                "CREATE TABLE documents (id TEXT, path TEXT);
             CREATE TABLE links (id TEXT, source_document_id TEXT,
                target_path_candidate TEXT, link_kind TEXT, byte_offset INTEGER);
             CREATE TABLE diagnostics (document_id TEXT, kind TEXT);
             INSERT INTO documents VALUES ('changed', 'changed.md');
             INSERT INTO diagnostics VALUES ('changed', 'unresolved_link'),
                 ('other', 'unresolved_link'), ('changed', 'parse_error');",
            )
            .unwrap();
        let transaction = connection.transaction().unwrap();
        resolve_changed_links(
            &transaction,
            LinkResolutionMode::default(),
            &["changed".to_owned()],
        )
        .unwrap();
        assert_eq!(
            transaction
                .query_row("SELECT COUNT(*) FROM diagnostics", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            2
        );
    }

    type DashboardListItemRow = (
        String,
        i64,
        Option<String>,
        i64,
        i64,
        String,
        String,
        String,
    );

    #[cfg(unix)]
    #[test]
    fn scan_ignores_untrusted_shared_extraction_commands() {
        let temp_dir = TempDir::new().expect("temp dir");
        let vault_root = temp_dir.path().join("vault");
        let marker = temp_dir.path().join("extraction-ran");
        fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
        fs::write(vault_root.join("attachment.pdf"), b"not a real pdf").expect("attachment");
        fs::write(
            vault_root.join(".vulcan/config.toml"),
            format!(
                "[extraction]\ncommand = \"touch\"\nargs = [\"{}\"]\nextensions = [\"pdf\"]\n",
                marker.display()
            ),
        )
        .expect("config");

        scan_vault(&VaultPaths::new(&vault_root), ScanMode::Full).expect("scan should succeed");

        assert!(!marker.exists());
    }
    type DashboardPropertyRow = (
        String,
        String,
        Option<String>,
        Option<f64>,
        Option<i64>,
        Option<String>,
        String,
    );
    type TasknoteProjectionRow = (
        String,
        String,
        String,
        String,
        i64,
        String,
        String,
        String,
        String,
    );

    fn assert_dataview_fixture_row_counts(connection: &rusqlite::Connection) {
        assert_eq!(count_rows(connection, "list_items"), 6);
        assert_eq!(count_rows(connection, "tasks"), 4);
        assert_eq!(count_rows(connection, "task_properties"), 17);
        assert_eq!(count_rows(connection, "dataview_blocks"), 2);
        assert_eq!(count_rows(connection, "tasks_blocks"), 0);
        assert_eq!(count_rows(connection, "inline_expressions"), 1);
    }

    fn assert_beta_task_properties(connection: &rusqlite::Connection) {
        let beta_task_properties: Vec<(String, String)> = connection
            .prepare(
                "
                SELECT task_properties.key, COALESCE(task_properties.value_text, task_properties.value_date, CAST(task_properties.value_number AS TEXT))
                FROM task_properties
                JOIN tasks ON tasks.id = task_properties.task_id
                JOIN documents ON documents.id = tasks.document_id
                WHERE documents.path = 'Projects/Beta.md' AND tasks.line_number = 9
                ORDER BY task_properties.key, task_properties.value_text, task_properties.value_date, task_properties.value_number
                ",
            )
            .expect("statement should prepare")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query should succeed")
            .collect::<Result<Vec<_>, _>>()
            .expect("rows should collect");
        assert!(
            beta_task_properties
                .iter()
                .any(|(key, value)| key == "recurrenceRule" && value == "FREQ=WEEKLY;INTERVAL=1"),
            "expected recurrenceRule in task_properties: {beta_task_properties:?}"
        );
        assert!(
            beta_task_properties
                .iter()
                .any(|(key, value)| key == "recurrenceAnchor" && value == "2026-04-05"),
            "expected recurrenceAnchor in task_properties: {beta_task_properties:?}"
        );
    }

    fn assert_dashboard_dataview_blocks(connection: &rusqlite::Connection) {
        let dataview_blocks: Vec<(String, i64, String)> = connection
            .prepare(
                "
                SELECT dataview_blocks.language, dataview_blocks.block_index, dataview_blocks.raw_text
                FROM dataview_blocks
                JOIN documents ON documents.id = dataview_blocks.document_id
                WHERE documents.path = 'Dashboard.md'
                ORDER BY dataview_blocks.block_index
                ",
            )
            .expect("statement should prepare")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .expect("query should succeed")
            .collect::<Result<Vec<_>, _>>()
            .expect("rows should collect");
        assert_eq!(
            dataview_blocks,
            vec![
                (
                    "dataview".to_string(),
                    0,
                    "TABLE status, priority\nFROM #project\nWHERE reviewed = true\nSORT file.name ASC"
                        .to_string(),
                ),
                (
                    "dataviewjs".to_string(),
                    1,
                    "dv.table([\"Status\"], [[dv.current().status]])".to_string(),
                ),
            ]
        );

        let inline_expressions: Vec<String> = connection
            .prepare(
                "
                SELECT inline_expressions.expression
                FROM inline_expressions
                JOIN documents ON documents.id = inline_expressions.document_id
                WHERE documents.path = 'Dashboard.md'
                ",
            )
            .expect("statement should prepare")
            .query_map([], |row| row.get(0))
            .expect("query should succeed")
            .collect::<Result<Vec<_>, _>>()
            .expect("rows should collect");
        assert_eq!(inline_expressions, vec!["this.status".to_string()]);
    }

    fn load_dashboard_list_items(connection: &rusqlite::Connection) -> Vec<DashboardListItemRow> {
        connection
            .prepare(
                "
                SELECT list_items.text, list_items.is_task, list_items.block_id, list_items.annotated, list_items.line_number, list_items.symbol, list_items.tags_json, list_items.outlinks_json
                FROM list_items
                JOIN documents ON documents.id = list_items.document_id
                WHERE documents.path = 'Dashboard.md'
                ORDER BY list_items.line_number
                ",
            )
            .expect("statement should prepare")
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            })
            .expect("query should succeed")
            .map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn assert_dashboard_list_items(connection: &rusqlite::Connection) {
        let dashboard_list_items = load_dashboard_list_items(connection);
        assert_eq!(dashboard_list_items.len(), 4);
        assert_eq!(
            dashboard_list_items[0],
            (
                "Plain list item [[Projects/Alpha]] #project/list [kind:: note]".to_string(),
                0,
                None,
                1,
                19,
                "-".to_string(),
                "[\"#project/list\"]".to_string(),
                "[\"[[Projects/Alpha]]\"]".to_string(),
            )
        );
        assert_eq!(
            dashboard_list_items[1],
            (
                "Nested numbered item ^list-child".to_string(),
                0,
                Some("list-child".to_string()),
                0,
                20,
                "1.".to_string(),
                "[]".to_string(),
                "[]".to_string(),
            )
        );
    }

    fn load_dashboard_properties(connection: &rusqlite::Connection) -> Vec<DashboardPropertyRow> {
        connection
            .prepare(
                "
                SELECT key, origin, value_text, value_number, value_bool, value_date, value_type
                FROM property_values
                JOIN documents ON documents.id = property_values.document_id
                WHERE documents.path = 'Dashboard.md'
                ORDER BY key, origin
                ",
            )
            .expect("statement should prepare")
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            })
            .expect("query should succeed")
            .map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn assert_dashboard_text_properties(dashboard_properties: &[DashboardPropertyRow]) {
        assert!(dashboard_properties.contains(&(
            "🎅".to_string(),
            "inline_bracket".to_string(),
            Some("gifts".to_string()),
            None,
            None,
            None,
            "text".to_string(),
        )));
        assert!(dashboard_properties.contains(&(
            "choices".to_string(),
            "inline".to_string(),
            None,
            None,
            None,
            None,
            "list".to_string(),
        )));
        assert!(dashboard_properties.contains(&(
            "Due Date".to_string(),
            "inline".to_string(),
            None,
            None,
            None,
            Some("2026-04".to_string()),
            "date".to_string(),
        )));
        assert!(dashboard_properties.contains(&(
            "duration".to_string(),
            "inline".to_string(),
            Some("1d 3h".to_string()),
            None,
            None,
            None,
            "duration".to_string(),
        )));
        assert!(dashboard_properties.contains(&(
            "month".to_string(),
            "inline".to_string(),
            None,
            None,
            None,
            Some("2026-04".to_string()),
            "date".to_string(),
        )));
        assert!(dashboard_properties.contains(&(
            "Noël".to_string(),
            "inline".to_string(),
            Some("un jeu de console".to_string()),
            None,
            None,
            None,
            "text".to_string(),
        )));
        assert!(dashboard_properties.contains(&(
            "owner".to_string(),
            "inline_bracket".to_string(),
            Some("[[People/Bob]]".to_string()),
            None,
            None,
            None,
            "link".to_string(),
        )));
    }

    fn assert_dashboard_numeric_and_status_properties(
        dashboard_properties: &[DashboardPropertyRow],
    ) {
        assert!(dashboard_properties.contains(&(
            "priority".to_string(),
            "inline".to_string(),
            None,
            Some(2.0),
            None,
            None,
            "number".to_string(),
        )));
        assert!(dashboard_properties.contains(&(
            "priority".to_string(),
            "inline_paren".to_string(),
            None,
            Some(3.0),
            None,
            None,
            "number".to_string(),
        )));
        assert!(dashboard_properties.contains(&(
            "reviewed".to_string(),
            "frontmatter".to_string(),
            None,
            None,
            Some(1),
            None,
            "boolean".to_string(),
        )));
        assert!(dashboard_properties.contains(&(
            "reviewed".to_string(),
            "inline".to_string(),
            None,
            None,
            Some(0),
            None,
            "boolean".to_string(),
        )));
        assert!(dashboard_properties.contains(&(
            "status".to_string(),
            "frontmatter".to_string(),
            Some("draft".to_string()),
            None,
            None,
            None,
            "text".to_string(),
        )));
    }

    fn assert_dashboard_properties(connection: &rusqlite::Connection) {
        let dashboard_properties = load_dashboard_properties(connection);
        assert_dashboard_text_properties(&dashboard_properties);
        assert_dashboard_numeric_and_status_properties(&dashboard_properties);
        assert_eq!(
            property_list_items(connection, "Dashboard.md", "choices"),
            vec!["alpha".to_string(), "beta".to_string()]
        );
    }

    fn assert_unsupported_js_messages(connection: &rusqlite::Connection) {
        let unsupported_messages: Vec<String> = connection
            .prepare(
                "
                SELECT message
                FROM diagnostics
                JOIN documents ON documents.id = diagnostics.document_id
                WHERE documents.path = 'Dashboard.md' AND kind = 'unsupported_syntax'
                ORDER BY message
                ",
            )
            .expect("statement should prepare")
            .query_map([], |row| row.get(0))
            .expect("query should succeed")
            .map(|row| row.expect("row should deserialize"))
            .collect();
        assert!(unsupported_messages.is_empty());
    }

    fn assert_task_to_list_links(connection: &rusqlite::Connection) {
        let task_to_list_links: Vec<(String, String)> = connection
            .prepare(
                "
                SELECT tasks.text, list_items.text
                FROM tasks
                JOIN documents ON documents.id = tasks.document_id
                JOIN list_items ON list_items.id = tasks.list_item_id
                ORDER BY documents.path, tasks.line_number
                ",
            )
            .expect("statement should prepare")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query should succeed")
            .map(|row| row.expect("row should deserialize"))
            .collect();
        assert_eq!(
            task_to_list_links,
            vec![
                (
                    "Write docs [due:: 2026-04-01]".to_string(),
                    "Write docs [due:: 2026-04-01]".to_string(),
                ),
                (
                    "Ship release [owner:: [[People/Bob]]]".to_string(),
                    "Ship release [owner:: [[People/Bob]]]".to_string(),
                ),
                (
                    "Follow up [due:: 2026-04-02]".to_string(),
                    "Follow up [due:: 2026-04-02]".to_string(),
                ),
                (
                    "Prepare backlog 🗓\u{fe0f} 2026-04-03 ✅ 2026-04-04 ➕ 2026-04-01 🛫 2026-04-02 ⏳ 2026-04-05 🔺 🔁 every week ⛔ ALPHA-1 🆔 BETA-1".to_string(),
                    "Prepare backlog 🗓\u{fe0f} 2026-04-03 ✅ 2026-04-04 ➕ 2026-04-01 🛫 2026-04-02 ⏳ 2026-04-05 🔺 🔁 every week ⛔ ALPHA-1 🆔 BETA-1".to_string(),
                ),
            ]
        );
    }

    fn assert_dashboard_list_metadata(paths: &VaultPaths) {
        let note_index = load_note_index(paths).expect("note index should load");
        let dashboard = note_index
            .get("Dashboard")
            .expect("dashboard note should be indexed");
        let dashboard_lists = FileMetadataResolver::field(dashboard, "lists");
        let dashboard_lists = dashboard_lists
            .as_array()
            .expect("file.lists should return an array");
        assert_eq!(dashboard_lists.len(), 4);
        assert_eq!(dashboard_lists[0]["line"], Value::Number(19.into()));
        assert_eq!(dashboard_lists[0]["annotated"], Value::Bool(true));
        assert_eq!(dashboard_lists[0]["kind"], serde_json::json!("note"));
        assert_eq!(dashboard_lists[0]["task"], Value::Bool(false));
        assert_eq!(
            dashboard_lists[0]["tags"],
            serde_json::json!(["#project/list"])
        );
        assert_eq!(
            dashboard_lists[0]["outlinks"],
            serde_json::json!(["[[Projects/Alpha]]"])
        );
        assert_eq!(
            dashboard_lists[0]["children"][0]["line"],
            Value::Number(20.into())
        );
        assert_eq!(
            dashboard_lists[1]["link"],
            Value::String("[[Dashboard#^list-child]]".to_string())
        );

        // The scan stores each item's list and position, so Dataview's
        // shape needs no read of the note.
        assert!(!crate::file_metadata::dataview_lists_need_source(dashboard));
        let source = fs::read_to_string(paths.vault_root().join(&dashboard.document_path))
            .expect("dashboard should be readable");
        let mut from_source = dashboard.clone();
        for item in &mut from_source.list_items {
            item.list_line = None;
            item.position = None;
        }
        let stored = crate::file_metadata::dataview_list_objects(dashboard, None);
        assert!(stored.iter().all(|item| item["position"].is_object()));
        assert_eq!(
            stored,
            crate::file_metadata::dataview_list_objects(&from_source, Some(&source))
        );
    }

    fn assert_dashboard_task_metadata(paths: &VaultPaths) {
        let note_index = load_note_index(paths).expect("note index should load");
        let dashboard = note_index
            .get("Dashboard")
            .expect("dashboard note should be indexed");
        let dashboard_tasks = FileMetadataResolver::field(dashboard, "tasks");
        let dashboard_tasks = dashboard_tasks
            .as_array()
            .expect("file.tasks should return an array");
        assert_eq!(dashboard_tasks.len(), 2);
        assert_eq!(dashboard_tasks[0]["status"], Value::String(" ".to_string()));
        assert_eq!(
            dashboard_tasks[0]["statusType"],
            Value::String("TODO".to_string())
        );
        assert_eq!(dashboard_tasks[0]["checked"], Value::Bool(false));
        assert_eq!(dashboard_tasks[0]["completed"], Value::Bool(false));
        assert_eq!(dashboard_tasks[0]["fullyCompleted"], Value::Bool(false));
        assert_eq!(
            dashboard_tasks[0]["due"],
            Value::String("2026-04-01".to_string())
        );
        assert_eq!(
            dashboard_tasks[0]["children"][0]["status"],
            Value::String("x".to_string())
        );
        assert_eq!(
            dashboard_tasks[1]["owner"],
            Value::String("[[People/Bob]]".to_string())
        );
    }

    fn assert_project_task_metadata(paths: &VaultPaths) {
        let note_index = load_note_index(paths).expect("note index should load");
        let alpha = note_index
            .get("Alpha")
            .expect("alpha note should be indexed");
        let alpha_tasks = FileMetadataResolver::field(alpha, "tasks");
        let alpha_tasks = alpha_tasks
            .as_array()
            .expect("alpha file.tasks should return an array");
        assert_eq!(alpha_tasks.len(), 1);
        assert_eq!(alpha_tasks[0]["status"], Value::String(" ".to_string()));
        assert_eq!(alpha_tasks[0]["priority"], serde_json::json!(1.0));
        assert_eq!(alpha_tasks[0]["reviewed"], Value::Bool(true));

        let beta = note_index.get("Beta").expect("beta note should be indexed");
        let beta_tasks = FileMetadataResolver::field(beta, "tasks");
        let beta_tasks = beta_tasks
            .as_array()
            .expect("beta file.tasks should return an array");
        assert_eq!(beta_tasks.len(), 1);
        assert_eq!(beta_tasks[0]["status"], Value::String("/".to_string()));
        assert_eq!(
            beta_tasks[0]["statusType"],
            Value::String("IN_PROGRESS".to_string())
        );
        assert_eq!(
            beta_tasks[0]["due"],
            Value::String("2026-04-03".to_string())
        );
        assert_eq!(
            beta_tasks[0]["completion"],
            Value::String("2026-04-04".to_string())
        );
        assert_eq!(
            beta_tasks[0]["created"],
            Value::String("2026-04-01".to_string())
        );
        assert_eq!(
            beta_tasks[0]["start"],
            Value::String("2026-04-02".to_string())
        );
        assert_eq!(
            beta_tasks[0]["scheduled"],
            Value::String("2026-04-05".to_string())
        );
        assert_eq!(
            beta_tasks[0]["priority"],
            Value::String("highest".to_string())
        );
        assert_eq!(
            beta_tasks[0]["recurrence"],
            Value::String("every week".to_string())
        );
        assert_eq!(
            beta_tasks[0]["blocked-by"],
            Value::String("ALPHA-1".to_string())
        );
        assert_eq!(beta_tasks[0]["id"], Value::String("BETA-1".to_string()));
    }

    fn periodic_document_rows(connection: &rusqlite::Connection) -> Vec<(String, String, String)> {
        connection
            .prepare(
                "
                SELECT path, periodic_type, periodic_date
                FROM documents
                WHERE periodic_type IS NOT NULL
                ORDER BY path
                ",
            )
            .expect("statement should prepare")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .expect("query should succeed")
            .map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn daily_event_rows(
        connection: &rusqlite::Connection,
        path: &str,
    ) -> Vec<(String, Option<String>, String, String, String)> {
        connection
            .prepare(
                "
                SELECT events.start_time, events.end_time, events.title, events.metadata_json, events.tags_json
                FROM events
                JOIN documents ON documents.id = events.document_id
                WHERE documents.path = ?1
                ORDER BY events.byte_offset
                ",
            )
            .expect("statement should prepare")
            .query_map([path], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
            })
            .expect("query should succeed")
            .map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn assert_dataview_search_excludes_js_block_contents(paths: &VaultPaths) {
        let search = search_vault(
            paths,
            &SearchQuery {
                text: "dv.table".to_string(),
                ..SearchQuery::default()
            },
        )
        .expect("search should succeed");
        assert!(search.hits.is_empty());
    }

    #[test]
    fn normalize_relative_path_uses_forward_slashes() {
        let path = PathBuf::from_iter(["people", "bob.md"]);

        assert_eq!(normalize_relative_path(&path), "people/bob.md");
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn canvases_are_indexed_as_nodes_edges_chunks_and_file_references() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("canvas", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let connection = database.connection();

        let nodes = connection
            .prepare(
                "SELECT canvas_nodes.id, node_type, x, width, content, subpath, color, group_id
                 FROM canvas_nodes JOIN documents ON documents.id = canvas_document_id
                 WHERE documents.path = 'Boards/Plan.canvas' ORDER BY position",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, f64>(2)?,
                    row.get::<_, f64>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let summary = nodes
            .iter()
            .map(|(id, kind, _, _, _, _, _, group)| (id.as_str(), kind.as_str(), group.as_deref()))
            .collect::<Vec<_>>();
        assert_eq!(
            summary,
            vec![
                ("research", "group", None),
                ("idea", "text", Some("research")),
                ("alpha", "file", Some("research")),
                ("beta", "file", None),
                ("gone", "file", None),
                ("site", "link", None),
            ]
        );
        assert_eq!(nodes[0].2, -40.0);
        assert_eq!(nodes[0].4.as_deref(), Some("Research"));
        assert_eq!(nodes[1].6.as_deref(), Some("4"));
        assert_eq!(nodes[2].4.as_deref(), Some("Projects/Alpha.md"));
        assert_eq!(nodes[2].5.as_deref(), Some("#Goals"));
        assert_eq!(nodes[3].6.as_deref(), Some("#ff8800"));
        assert_eq!(nodes[5].4.as_deref(), Some("https://jsoncanvas.org"));

        let edges = connection
            .prepare(
                "SELECT id, from_node, to_node, from_side, to_side, from_end, to_end, label, color
                 FROM canvas_edges ORDER BY position",
            )
            .unwrap()
            .query_map([], |row| {
                Ok([0, 1, 2, 3, 4, 5, 6, 7, 8]
                    .map(|index| row.get::<_, Option<String>>(index).unwrap()))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let text = |value: &str| Some(value.to_string());
        assert_eq!(
            edges,
            vec![
                [
                    text("e1"),
                    text("idea"),
                    text("alpha"),
                    text("right"),
                    text("left"),
                    text("none"),
                    text("arrow"),
                    text("informs"),
                    None
                ],
                [
                    text("e2"),
                    text("alpha"),
                    text("beta"),
                    None,
                    None,
                    text("none"),
                    text("none"),
                    None,
                    text("2")
                ],
            ]
        );

        let chunk: (String, String, String) = connection
            .query_row(
                "SELECT content, heading_path, chunk_strategy FROM chunks
                 JOIN documents ON documents.id = chunks.document_id
                 WHERE documents.path = 'Boards/Plan.canvas'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            chunk,
            (
                "Brainstorm about quokkas and their habitats".to_string(),
                "[\"Plan.canvas\",\"Research\"]".to_string(),
                "canvas_text".to_string()
            )
        );
        assert_eq!(
            search_chunk_paths(connection, "quokkas"),
            vec!["Boards/Plan.canvas".to_string()]
        );

        let links = connection
            .prepare(
                "SELECT links.raw_text, links.display_text, links.target_heading, target.path
                 FROM links
                 JOIN documents AS source ON source.id = links.source_document_id
                 LEFT JOIN documents AS target ON target.id = links.resolved_target_id
                 WHERE source.path = 'Boards/Plan.canvas' AND links.link_kind = 'canvas_file_ref'
                 ORDER BY links.byte_offset",
            )
            .unwrap()
            .query_map([], |row| {
                Ok([0, 1, 2, 3].map(|index| row.get::<_, Option<String>>(index).unwrap()))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            links,
            vec![
                [
                    text("Assets/backdrop.png"),
                    None,
                    None,
                    text("Assets/backdrop.png")
                ],
                [
                    text("Projects/Alpha.md#Goals"),
                    text("informs"),
                    text("Goals"),
                    text("Projects/Alpha.md")
                ],
                [
                    text("Projects/Beta.md"),
                    None,
                    None,
                    text("Projects/Beta.md")
                ],
                [text("Projects/Gone.md"), None, None, None],
            ]
        );
        let unresolved: String = connection
            .query_row(
                "SELECT diagnostics.message FROM diagnostics
                 JOIN documents ON documents.id = diagnostics.document_id
                 WHERE documents.path = 'Boards/Plan.canvas' AND kind = 'unresolved_link'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(unresolved.contains("Projects/Gone.md"), "{unresolved}");

        let invalid: (String, String) = connection
            .query_row(
                "SELECT kind, message FROM diagnostics
                 JOIN documents ON documents.id = diagnostics.document_id
                 WHERE documents.path = 'Boards/Broken.canvas'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(invalid.0, "parse_error");
        assert!(
            invalid.1.starts_with("Invalid canvas: nodes[0]"),
            "{}",
            invalid.1
        );
    }

    #[test]
    fn links_in_canvas_text_nodes_are_indexed_where_the_json_writes_them() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("canvas", &vault_root);
        let source = concat!(
            "{\"nodes\":[\n",
            "{\"id\":\"t\",\"type\":\"text\",\"text\":\"\\\"Quoted\\\" \\u00e9\\nSee [[Alpha]] and ",
            "[beta](../Projects/Beta.md)\\n[[Nowhere]]\",\"x\":0,\"y\":0,\"width\":1,\"height\":1}\n",
            "],\"edges\":[]}\n"
        );
        fs::write(vault_root.join("Boards/Links.canvas"), source).unwrap();
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let links = database
            .connection()
            .prepare(
                "SELECT links.raw_text, links.link_kind, links.byte_offset, target.path
                 FROM links
                 JOIN documents AS source ON source.id = links.source_document_id
                 LEFT JOIN documents AS target ON target.id = links.resolved_target_id
                 WHERE source.path = 'Boards/Links.canvas' ORDER BY links.byte_offset",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    usize::try_from(row.get::<_, i64>(2)?).unwrap(),
                    row.get::<_, Option<String>>(3)?,
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let summary = links
            .iter()
            .map(|(raw, kind, _, target)| (raw.as_str(), kind.as_str(), target.as_deref()))
            .collect::<Vec<_>>();
        assert_eq!(
            summary,
            [
                ("[[Alpha]]", "wikilink", Some("Projects/Alpha.md")),
                (
                    "[beta](../Projects/Beta.md)",
                    "markdown",
                    Some("Projects/Beta.md")
                ),
                ("[[Nowhere]]", "wikilink", None),
            ]
        );
        for (raw, _, offset, _) in &links {
            assert!(
                source[*offset..].starts_with(raw.as_str()),
                "{raw} at {offset}"
            );
        }
    }

    #[test]
    fn canvas_rows_follow_edits_deletions_and_new_targets_incrementally() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("canvas", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let unchanged = scan_vault(&paths, ScanMode::Incremental).expect("rescan should succeed");
        assert_eq!(unchanged.updated + unchanged.added, 0);

        // A missing target appearing resolves the canvas's reference.
        fs::write(vault_root.join("Projects/Gone.md"), "# Back\n").unwrap();
        scan_vault(&paths, ScanMode::Incremental).expect("rescan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let unresolved: i64 = database
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM links WHERE link_kind = 'canvas_file_ref'
                 AND resolved_target_id IS NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(unresolved, 0);
        drop(database);

        fs::write(
            vault_root.join("Boards/Plan.canvas"),
            r#"{"nodes":[{"id":"n","type":"text","text":"wombats only","x":0,"y":0,"width":1,"height":1}]}"#,
        )
        .unwrap();
        fs::write(
            vault_root.join("Boards/Broken.canvas"),
            r#"{"nodes":[{"id":"a","type":"text","text":"fixed","x":0,"y":0,"width":1,"height":1}]}"#,
        )
        .unwrap();
        scan_vault(&paths, ScanMode::Incremental).expect("rescan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let connection = database.connection();
        assert_eq!(count_rows(connection, "canvas_nodes"), 2);
        assert_eq!(count_rows(connection, "canvas_edges"), 0);
        assert!(search_chunk_paths(connection, "quokkas").is_empty());
        assert_eq!(
            search_chunk_paths(connection, "wombats"),
            vec!["Boards/Plan.canvas".to_string()]
        );
        let canvas_links: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM links WHERE link_kind = 'canvas_file_ref'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(canvas_links, 0);
        let canvas_diagnostics: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM diagnostics JOIN documents ON documents.id = document_id
                 WHERE documents.extension = 'canvas'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(canvas_diagnostics, 0);
        drop(database);

        fs::remove_file(vault_root.join("Boards/Plan.canvas")).unwrap();
        scan_vault(&paths, ScanMode::Incremental).expect("rescan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        assert_eq!(count_rows(database.connection(), "canvas_nodes"), 1);
    }

    fn drawing_rows(connection: &Connection) -> Vec<(String, Option<String>, Option<String>)> {
        connection
            .prepare(
                "SELECT documents.path, format, error FROM excalidraw_drawings
                 JOIN documents ON documents.id = document_id ORDER BY documents.path",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn links_from(connection: &Connection, path: &str) -> Vec<(String, String, Option<String>)> {
        connection
            .prepare(
                "SELECT links.raw_text, links.link_kind, target.path FROM links
                 JOIN documents AS source ON source.id = links.source_document_id
                 LEFT JOIN documents AS target ON target.id = links.resolved_target_id
                 WHERE source.path = ?1 ORDER BY links.byte_offset, links.raw_text",
            )
            .unwrap()
            .query_map([path], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn excalidraw_drawings_are_indexed_as_elements_chunks_and_links() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("excalidraw", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let connection = database.connection();
        let text = |value: &str| Some(value.to_string());

        assert_eq!(
            drawing_rows(connection),
            vec![
                (
                    "Drawings/Broken.excalidraw".to_string(),
                    None,
                    text("elements[0]: no string `id`")
                ),
                (
                    "Drawings/Hidden.excalidraw.md".to_string(),
                    text("json"),
                    None
                ),
                (
                    "Drawings/Map.excalidraw.md".to_string(),
                    text("compressed-json"),
                    None
                ),
                (
                    "Drawings/Sketch.excalidraw".to_string(),
                    text("excalidraw"),
                    None
                ),
            ]
        );

        let elements = connection
            .prepare(
                "SELECT excalidraw_elements.id, element_type, text, link, file_link, frame_id,
                     start_id, end_id
                 FROM excalidraw_elements JOIN documents ON documents.id = drawing_document_id
                 WHERE documents.path = 'Drawings/Map.excalidraw.md' ORDER BY position",
            )
            .unwrap()
            .query_map([], |row| {
                Ok([0, 1, 2, 3, 4, 5, 6, 7]
                    .map(|index| row.get::<_, Option<String>>(index).unwrap()))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let kinds = elements
            .iter()
            .map(|row| (row[0].clone().unwrap(), row[1].clone().unwrap()))
            .collect::<Vec<_>>();
        assert_eq!(
            kinds,
            [
                ("frame1", "frame"),
                ("box", "rectangle"),
                ("label", "text"),
                ("pic", "image"),
                ("arrow", "arrow"),
                ("lost", "ellipse"),
            ]
            .map(|(id, kind)| (id.to_string(), kind.to_string()))
        );
        assert_eq!(elements[0][2], text("Overview"));
        assert_eq!(elements[1][3], text("[[Alpha]]"));
        assert_eq!(elements[2][2], text("Quokka habitats"));
        assert_eq!(elements[2][5], text("frame1"));
        assert_eq!(elements[3][4], text("[[backdrop.png]]"));
        assert_eq!(
            (&elements[4][6], &elements[4][7]),
            (&text("box"), &text("pic"))
        );

        // The note's sections give [[Alpha]] and the image; the drawing adds
        // the element link the sections lack.
        assert_eq!(
            links_from(connection, "Drawings/Map.excalidraw.md"),
            vec![
                (
                    "[[Alpha]]".to_string(),
                    "wikilink".to_string(),
                    text("Projects/Alpha.md")
                ),
                (
                    "[[backdrop.png]]".to_string(),
                    "wikilink".to_string(),
                    text("Assets/backdrop.png")
                ),
                ("[[Gone]]".to_string(), "wikilink".to_string(), None),
            ]
        );
        // Its sections are commented out, so the drawing gives its links.
        assert_eq!(
            links_from(connection, "Drawings/Hidden.excalidraw.md"),
            vec![(
                "[[Projects/Beta]]".to_string(),
                "wikilink".to_string(),
                text("Projects/Beta.md")
            )]
        );
        assert_eq!(
            links_from(connection, "Drawings/Sketch.excalidraw"),
            vec![(
                "[[Beta]]".to_string(),
                "wikilink".to_string(),
                text("Projects/Beta.md")
            )]
        );

        assert_eq!(
            search_chunk_paths(connection, "quokka"),
            vec!["Drawings/Map.excalidraw.md".to_string()]
        );
        assert_eq!(
            search_chunk_paths(connection, "wombat"),
            vec!["Drawings/Hidden.excalidraw.md".to_string()]
        );
        assert_eq!(
            search_chunk_paths(connection, "kangaroo"),
            vec!["Drawings/Sketch.excalidraw".to_string()]
        );
        assert!(search_chunk_paths(connection, "erased").is_empty());
        let sketch_chunk: (String, String) = connection
            .query_row(
                "SELECT heading_path, chunk_strategy FROM chunks
                 JOIN documents ON documents.id = chunks.document_id
                 WHERE documents.path = 'Drawings/Sketch.excalidraw'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            sketch_chunk,
            (
                "[\"Sketch.excalidraw\"]".to_string(),
                "excalidraw_text".to_string()
            )
        );

        let invalid: (String, String) = connection
            .query_row(
                "SELECT kind, message FROM diagnostics
                 JOIN documents ON documents.id = diagnostics.document_id
                 WHERE documents.path = 'Drawings/Broken.excalidraw'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            invalid,
            (
                "parse_error".to_string(),
                "Invalid Excalidraw drawing: elements[0]: no string `id`".to_string()
            )
        );
        // Drawing notes keep their frontmatter as properties.
        let tags: String = connection
            .query_row(
                "SELECT raw_frontmatter FROM documents WHERE path = 'Drawings/Map.excalidraw.md'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(tags.contains("excalidraw-plugin: parsed"), "{tags}");
    }

    #[test]
    fn excalidraw_rows_follow_edits_and_deletions_incrementally() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("excalidraw", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let unchanged = scan_vault(&paths, ScanMode::Incremental).expect("rescan should succeed");
        assert_eq!(unchanged.updated + unchanged.added, 0);

        fs::write(
            vault_root.join("Drawings/Sketch.excalidraw"),
            r#"{"type":"excalidraw","elements":[{"id":"n","type":"text","text":"echidna"}]}"#,
        )
        .unwrap();
        fs::write(
            vault_root.join("Drawings/Broken.excalidraw"),
            r#"{"type":"excalidraw","elements":[]}"#,
        )
        .unwrap();
        // A note that stops being a drawing loses its drawing rows.
        fs::write(
            vault_root.join("Drawings/Hidden.excalidraw.md"),
            "# Plain now\n",
        )
        .unwrap();
        fs::rename(
            vault_root.join("Drawings/Hidden.excalidraw.md"),
            vault_root.join("Drawings/Hidden.md"),
        )
        .unwrap();
        scan_vault(&paths, ScanMode::Incremental).expect("rescan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let connection = database.connection();
        assert_eq!(
            drawing_rows(connection)
                .into_iter()
                .map(|(path, format, error)| (path, format, error.is_some()))
                .collect::<Vec<_>>(),
            vec![
                (
                    "Drawings/Broken.excalidraw".to_string(),
                    Some("excalidraw".to_string()),
                    false
                ),
                (
                    "Drawings/Map.excalidraw.md".to_string(),
                    Some("compressed-json".to_string()),
                    false
                ),
                (
                    "Drawings/Sketch.excalidraw".to_string(),
                    Some("excalidraw".to_string()),
                    false
                ),
            ]
        );
        assert!(search_chunk_paths(connection, "kangaroo").is_empty());
        assert_eq!(
            search_chunk_paths(connection, "echidna"),
            vec!["Drawings/Sketch.excalidraw".to_string()]
        );
        assert!(links_from(connection, "Drawings/Sketch.excalidraw").is_empty());
        drop(database);

        fs::remove_file(vault_root.join("Drawings/Map.excalidraw.md")).unwrap();
        scan_vault(&paths, ScanMode::Incremental).expect("rescan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        assert_eq!(count_rows(database.connection(), "excalidraw_elements"), 1);
        assert_eq!(count_rows(database.connection(), "excalidraw_drawings"), 2);
    }

    #[test]
    fn canvases_indexed_as_attachments_are_reindexed_as_canvases() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("canvas", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        // What a cache from before canvases had: attachment rows only.
        database
            .connection()
            .execute_batch(
                "DELETE FROM canvas_nodes; DELETE FROM canvas_edges;
                 UPDATE documents SET parser_version = 1 WHERE extension = 'canvas';",
            )
            .unwrap();
        drop(database);
        let summary = scan_vault(&paths, ScanMode::Incremental).expect("rescan should succeed");
        assert_eq!(summary.updated, 2);
        let database = CacheDatabase::open(&paths).expect("database should open");
        assert_eq!(count_rows(database.connection(), "canvas_nodes"), 6);
    }

    #[test]
    fn notes_with_len_lists_discoverable_notes_of_one_size() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        for (path, text) in [
            ("A.md", "same"),
            ("sub/B.md", "same"),
            ("C.md", "other text"),
            ("D.txt", "same"),
            (".trash/E.md", "same"),
            ("ignored/F.md", "same"),
        ] {
            fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            fs::write(root.join(path), text).unwrap();
        }
        fs::write(root.join(".gitignore"), "ignored/\n").unwrap();
        assert_eq!(notes_with_len(root, 4), ["A.md", "sub/B.md"]);
        assert!(notes_with_len(root, 99).is_empty());
    }

    #[test]
    fn document_kind_detection_matches_extensions() {
        assert_eq!(
            detect_document_kind(Path::new("note.md")),
            DocumentKind::Note
        );
        assert_eq!(
            detect_document_kind(Path::new("view.base")),
            DocumentKind::Base
        );
        assert_eq!(
            detect_document_kind(Path::new("image.png")),
            DocumentKind::Attachment
        );
        assert_eq!(
            detect_document_kind(Path::new("Board.Canvas")),
            DocumentKind::Canvas
        );
        assert_eq!(
            detect_document_kind(Path::new("Sketch.excalidraw")),
            DocumentKind::Excalidraw
        );
        assert_eq!(
            detect_document_kind(Path::new("Map.excalidraw.md")),
            DocumentKind::Note
        );
    }

    #[test]
    fn content_hash_matches_blake3_output() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let file = temp_dir.path().join("note.md");
        fs::write(&file, "hello world").expect("fixture file should be written");

        let hash = compute_content_hash(&file).expect("hash should be computed");

        assert_eq!(hash, blake3::hash(b"hello world").as_bytes().to_vec());
    }

    #[test]
    fn attachment_index_version_changes_with_extraction_config() {
        let disabled = attachment_index_version(&crate::VaultConfig::default());
        let enabled = attachment_index_version(&crate::VaultConfig {
            extraction: Some(AttachmentExtractionConfig {
                command: "sh".to_string(),
                args: vec!["-c".to_string(), "cat \"$1.txt\"".to_string()],
                extensions: vec!["pdf".to_string()],
                max_output_bytes: Some(4096),
                timeout_seconds: None,
                cache_key: None,
            }),
            ..crate::VaultConfig::default()
        });

        assert_ne!(disabled, enabled);

        // The cache key forces re-extraction; leaving the new keys unset keeps
        // the version an upgrade found, so it re-extracts nothing.
        let with_key = |cache_key: Option<&str>| {
            let mut config = crate::VaultConfig {
                extraction: Some(AttachmentExtractionConfig::default()),
                ..crate::VaultConfig::default()
            };
            config.extraction.as_mut().unwrap().cache_key = cache_key.map(str::to_string);
            attachment_index_version(&config)
        };
        assert_ne!(with_key(None), with_key(Some("pdftotext-24.02")));
        assert_ne!(
            with_key(Some("pdftotext-24.02")),
            with_key(Some("pdftotext-25.01"))
        );
        assert_eq!(
            serde_json::to_value(AttachmentExtractionConfig::default())
                .expect("config should serialize")
                .as_object()
                .expect("object")
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
            ["args", "command", "extensions", "max_output_bytes"]
        );
    }

    #[test]
    fn full_scan_indexes_fixture_vault() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        let summary = scan_vault(&paths, ScanMode::Full).expect("full scan should succeed");

        assert_eq!(
            summary,
            ScanSummary {
                mode: ScanMode::Full,
                discovered: 3,
                added: 3,
                updated: 0,
                unchanged: 0,
                deleted: 0,
                extraction_failures: Vec::new(),
            }
        );

        let database = CacheDatabase::open(&paths).expect("database should open");
        assert_eq!(
            document_paths(database.connection()),
            vec![
                "Home.md".to_string(),
                "People/Bob.md".to_string(),
                "Projects/Alpha.md".to_string(),
            ]
        );
        assert_eq!(count_rows(database.connection(), "headings"), 4);
        assert_eq!(count_rows(database.connection(), "block_refs"), 0);
        assert_eq!(count_rows(database.connection(), "links"), 5);
        assert_eq!(count_rows(database.connection(), "aliases"), 2);
        assert_eq!(count_rows(database.connection(), "tags"), 5);
        assert_eq!(count_rows(database.connection(), "chunks"), 4);
        assert_eq!(count_rows(database.connection(), "search_chunk_content"), 4);
        assert_eq!(count_rows(database.connection(), "diagnostics"), 0);
    }

    #[test]
    fn full_scan_indexes_tasknotes_projection_rows() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("tasknotes", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        let summary = scan_vault(&paths, ScanMode::Full).expect("full scan should succeed");
        assert_eq!(summary.discovered, 4);

        let database = CacheDatabase::open(&paths).expect("database should open");
        let connection = database.connection();
        assert_eq!(count_rows(connection, "tasknotes_tasks"), 2);

        let rows: Vec<TasknoteProjectionRow> = connection
            .prepare(
                "
                SELECT documents.path,
                       tasknotes_tasks.title,
                       tasknotes_tasks.status,
                       tasknotes_tasks.priority,
                       tasknotes_tasks.archived,
                       tasknotes_tasks.contexts_json,
                       tasknotes_tasks.projects_json,
                       tasknotes_tasks.blocked_by_json,
                       tasknotes_tasks.custom_fields_json
                FROM tasknotes_tasks
                JOIN documents ON documents.id = tasknotes_tasks.document_id
                ORDER BY documents.path
                ",
            )
            .expect("statement should prepare")
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                ))
            })
            .expect("query should succeed")
            .map(|row| row.expect("row should deserialize"))
            .collect();

        assert_eq!(
            rows[0],
            (
                "TaskNotes/Tasks/Prep Outline.md".to_string(),
                "Prep outline".to_string(),
                "done".to_string(),
                "low".to_string(),
                0,
                "[]".to_string(),
                "[]".to_string(),
                "[]".to_string(),
                "{}".to_string(),
            )
        );
        assert_eq!(rows[1].0, "TaskNotes/Tasks/Write Docs.md");
        assert_eq!(rows[1].1, "Write docs");
        assert_eq!(rows[1].2, "in-progress");
        assert_eq!(rows[1].3, "high");
        assert_eq!(rows[1].4, 0);
        assert_eq!(rows[1].5, r#"["@desk","@work"]"#);
        assert_eq!(rows[1].6, r#"["[[Projects/Website]]"]"#);
        assert!(
            rows[1]
                .7
                .contains(r#""uid":"[[TaskNotes/Tasks/Prep Outline]]""#),
            "expected blocked_by_json to retain dependency object: {}",
            rows[1].7
        );
        assert_eq!(rows[1].8, r#"{"effort":3.0}"#);
    }

    #[test]
    fn attachment_extraction_indexes_search_rows_for_supported_assets() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("attachments", &vault_root);
        write_attachment_sidecar(
            &vault_root,
            "assets/guide.pdf.txt",
            "dashboard manual reference",
        );
        write_attachment_sidecar(&vault_root, "assets/logo.png.txt", "dashboard logo");
        write_attachment_extraction_config(&vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("full scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let search_rows = search_content_rows(database.connection());

        assert!(search_rows.iter().any(|(path, content)| {
            path == "assets/guide.pdf" && content.contains("dashboard manual reference")
        }));
        assert!(search_rows
            .iter()
            .any(|(path, content)| path == "assets/logo.png" && content.contains("dashboard")));
    }

    #[cfg(unix)]
    #[test]
    #[allow(clippy::too_many_lines)]
    fn failed_attachment_extraction_is_a_diagnostic_not_a_scan_error() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("attachments", &vault_root);
        write_attachment_sidecar(&vault_root, "assets/guide.pdf.txt", "dashboard manual");
        write_attachment_sidecar(&vault_root, "assets/logo.png.txt", "dashboard logo");
        write_attachment_extraction_config(&vault_root);
        let paths = VaultPaths::new(&vault_root);
        let extraction_diagnostics = |paths: &VaultPaths| {
            let database = CacheDatabase::open(paths).expect("database should open");
            let mut statement = database
                .connection()
                .prepare(
                    "SELECT documents.path, diagnostics.message FROM diagnostics
                     JOIN documents ON documents.id = diagnostics.document_id
                     WHERE diagnostics.kind = 'extraction_failed' ORDER BY documents.path",
                )
                .expect("statement should prepare");
            statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .expect("query should succeed")
                .collect::<Result<Vec<_>, _>>()
                .expect("rows should load")
        };
        let indexed_paths = |paths: &VaultPaths| {
            let database = CacheDatabase::open(paths).expect("database should open");
            search_content_rows(database.connection())
                .into_iter()
                .map(|(path, _)| path)
                .collect::<Vec<_>>()
        };
        let outcomes = |paths: &VaultPaths| {
            let database = CacheDatabase::open(paths).expect("database should open");
            let mut statement = database
                .connection()
                .prepare(
                    "SELECT documents.path, outcome FROM attachment_extractions
                     JOIN documents ON documents.id = attachment_extractions.document_id
                     ORDER BY documents.path",
                )
                .expect("statement should prepare");
            statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .expect("query should succeed")
                .collect::<Result<Vec<_>, _>>()
                .expect("rows should load")
        };
        fs::write(vault_root.join("assets/logo.png.txt"), "").expect("sidecar should write");
        scan_vault(&paths, ScanMode::Full).expect("full scan should succeed");
        assert!(indexed_paths(&paths).contains(&"assets/guide.pdf".to_string()));
        // The MP3 is not covered by the extractor, so it has no outcome.
        assert_eq!(
            outcomes(&paths),
            [
                ("assets/guide.pdf".to_string(), "extracted".to_string()),
                ("assets/logo.png".to_string(), "no_text".to_string()),
            ]
        );

        // A failing extractor: the scan goes on, the stale text goes, and the
        // failure is recorded for the file, in both scan paths.
        fs::write(
            vault_root.join(".vulcan/config.local.toml"),
            "[extraction]\ncommand = \"false\"\nextensions = [\"pdf\"]\n",
        )
        .expect("config should write");
        for mode in [ScanMode::Incremental, ScanMode::Full] {
            let summary = scan_vault(&paths, mode).expect("scan should succeed");
            assert_eq!(
                summary
                    .extraction_failures
                    .iter()
                    .map(|failure| failure.path.as_str())
                    .collect::<Vec<_>>(),
                ["assets/guide.pdf"],
                "{mode:?}"
            );
            assert_eq!(
                summary.extraction_failures[0].outcome,
                ExtractionOutcome::Failed
            );
            assert!(summary.extraction_failures[0]
                .message
                .contains("attachment extractor `false` failed with exit code 1"));
            assert_eq!(
                outcomes(&paths),
                [("assets/guide.pdf".to_string(), "failed".to_string())]
            );
            assert!(!indexed_paths(&paths).contains(&"assets/guide.pdf".to_string()));
            let diagnostics = extraction_diagnostics(&paths);
            assert_eq!(diagnostics.len(), 1, "{mode:?}");
            assert_eq!(diagnostics[0].0, "assets/guide.pdf");
        }
        let report = crate::doctor_vault(&paths).expect("doctor should run");
        assert_eq!(report.summary.extraction_failures, 1);
        assert_eq!(
            report.extraction_failures[0].document_path.as_deref(),
            Some("assets/guide.pdf")
        );
        assert_eq!(
            report.extraction_failures[0].code.as_deref(),
            Some("extraction-failed")
        );

        // An unchanged file is not retried; a working extractor clears it.
        let summary = scan_vault(&paths, ScanMode::Incremental).expect("scan should succeed");
        assert!(summary.extraction_failures.is_empty());
        assert_eq!(extraction_diagnostics(&paths).len(), 1);
        write_attachment_extraction_config(&vault_root);
        let summary = scan_vault(&paths, ScanMode::Incremental).expect("scan should succeed");
        assert!(summary.extraction_failures.is_empty());
        assert!(extraction_diagnostics(&paths).is_empty());
        assert!(indexed_paths(&paths).contains(&"assets/guide.pdf".to_string()));
    }

    #[test]
    fn scan_progress_reports_scan_and_resolve_phases() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        let mut events = Vec::new();

        let summary = scan_vault_with_progress(&paths, ScanMode::Full, |progress| {
            events.push(progress);
        })
        .expect("scan should succeed");

        assert_eq!(summary.discovered, 3);
        assert!(!events.is_empty());
        assert_eq!(
            events.first().expect("first event should exist").phase,
            ScanPhase::PreparingFiles
        );
        assert_eq!(
            events
                .iter()
                .rfind(|event| event.phase == ScanPhase::ScanningFiles)
                .expect("scan event should exist")
                .processed,
            3
        );
        assert!(events
            .iter()
            .any(|event| event.phase == ScanPhase::RefreshingPropertyCatalog));
        assert!(events
            .iter()
            .any(|event| event.phase == ScanPhase::ResolvingLinks));
        assert_eq!(
            events.last().expect("last event should exist").phase,
            ScanPhase::Completed
        );
    }

    #[test]
    fn mixed_properties_vault_indexes_property_projections_and_type_diagnostics() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("mixed-properties", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        let summary = scan_vault(&paths, ScanMode::Full).expect("full scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");

        assert_eq!(summary.discovered, 3);
        assert_eq!(count_rows(database.connection(), "properties"), 3);
        assert_eq!(count_rows(database.connection(), "property_values"), 18);
        assert_eq!(count_rows(database.connection(), "property_list_items"), 4);
        assert_eq!(
            property_value_type(database.connection(), "Done.md", "due"),
            Some("date".to_string())
        );
        assert_eq!(
            property_value_type(database.connection(), "Done.md", "empty_list"),
            Some("list".to_string())
        );
        assert_eq!(
            property_list_items(database.connection(), "Done.md", "related"),
            vec!["[[Backlog]]".to_string(), "sprint".to_string()]
        );
        assert_eq!(
            diagnostic_count_by_kind(database.connection(), "type_mismatch"),
            5
        );
    }

    #[test]
    fn dataview_fixture_indexes_inline_fields_tasks_and_metadata() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("dataview", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let connection = database.connection();

        assert_dataview_fixture_row_counts(connection);
        assert_beta_task_properties(connection);
        assert_dashboard_dataview_blocks(connection);
        assert_dashboard_list_items(connection);
        assert_dashboard_properties(connection);
        assert_unsupported_js_messages(connection);
        assert_task_to_list_links(connection);
        assert_dashboard_list_metadata(&paths);
        assert_dashboard_task_metadata(&paths);
        assert_project_task_metadata(&paths);
        assert_dataview_search_excludes_js_block_contents(&paths);
    }

    #[test]
    fn scan_indexes_periodic_notes_and_daily_events() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
        fs::write(
            vault_root.join(".vulcan/config.toml"),
            "[periodic.daily]\nschedule_heading = \"Schedule\"\n",
        )
        .expect("config should be written");
        fs::create_dir_all(vault_root.join("Journal/Daily")).expect("daily dir should exist");
        fs::create_dir_all(vault_root.join("Journal/Weekly")).expect("weekly dir should exist");
        fs::write(
            vault_root.join("Journal/Daily/2026-04-03.md"),
            concat!(
                "# Daily\n\n",
                "## Schedule\n",
                "- 09:00 Team standup\n",
                "- 09:00-10:00 Team standup @location(Zoom)\n",
                "- 14:00-15:30 Dentist #personal\n",
                "- all-day Company offsite\n",
                "- not an event\n",
            ),
        )
        .expect("daily note should be written");
        fs::write(vault_root.join("Journal/Weekly/2026-W14.md"), "# Weekly\n")
            .expect("weekly note should be written");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let connection = database.connection();

        assert_eq!(
            periodic_document_rows(connection),
            vec![
                (
                    "Journal/Daily/2026-04-03.md".to_string(),
                    "daily".to_string(),
                    "2026-04-03".to_string(),
                ),
                (
                    "Journal/Weekly/2026-W14.md".to_string(),
                    "weekly".to_string(),
                    "2026-03-30".to_string(),
                ),
            ]
        );
        assert_eq!(count_rows(connection, "events"), 4);
        assert_eq!(
            daily_event_rows(connection, "Journal/Daily/2026-04-03.md"),
            vec![
                (
                    "09:00".to_string(),
                    None,
                    "Team standup".to_string(),
                    "{}".to_string(),
                    "[]".to_string(),
                ),
                (
                    "09:00".to_string(),
                    Some("10:00".to_string()),
                    "Team standup".to_string(),
                    "{\"location\":\"Zoom\"}".to_string(),
                    "[]".to_string(),
                ),
                (
                    "14:00".to_string(),
                    Some("15:30".to_string()),
                    "Dentist".to_string(),
                    "{}".to_string(),
                    "[\"#personal\"]".to_string(),
                ),
                (
                    "all-day".to_string(),
                    None,
                    "Company offsite".to_string(),
                    "{}".to_string(),
                    "[]".to_string(),
                ),
            ]
        );

        let note_index = load_note_index(&paths).expect("note index should load");
        let note = note_index
            .get("2026-04-03")
            .expect("daily note should be indexed");
        assert_eq!(
            FileMetadataResolver::field(note, "day"),
            Value::String("2026-04-03".to_string())
        );
    }

    #[test]
    fn scan_persists_tasks_query_blocks() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
        fs::write(
            vault_root.join("Tasks.md"),
            concat!(
                "```tasks\n",
                "not done\n",
                "sort by due reverse\n",
                "```\n\n",
                "```tasks\n",
                "done\n",
                "limit 5\n",
                "```\n"
            ),
        )
        .expect("note should be written");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let connection = database.connection();

        assert_eq!(count_rows(connection, "tasks_blocks"), 2);
        let tasks_blocks: Vec<(i64, i64, String)> = connection
            .prepare(
                "
                SELECT tasks_blocks.block_index, tasks_blocks.line_number, tasks_blocks.raw_text
                FROM tasks_blocks
                JOIN documents ON documents.id = tasks_blocks.document_id
                WHERE documents.path = 'Tasks.md'
                ORDER BY tasks_blocks.block_index
                ",
            )
            .expect("statement should prepare")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .expect("query should succeed")
            .collect::<Result<Vec<_>, _>>()
            .expect("rows should collect");
        assert_eq!(
            tasks_blocks,
            vec![
                (0, 1, "not done\nsort by due reverse".to_string()),
                (1, 6, "done\nlimit 5".to_string()),
            ]
        );
    }

    #[test]
    fn dataview_fixture_expression_evaluation_covers_core_semantics() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("dataview", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let note_index = load_note_index(&paths).expect("note index should load");
        let dashboard = note_index
            .get("Dashboard")
            .expect("dashboard note should be indexed");
        let formulas = BTreeMap::new();
        let eval = |input: &str| {
            let expr = Parser::new(input)
                .expect("expression should parse")
                .parse()
                .expect("expression should build AST");
            let ctx = EvalContext::new(dashboard, &formulas).with_note_lookup(&note_index);
            evaluate(&expr, &ctx).expect("expression should evaluate")
        };

        assert_eq!(eval("typeof(month)"), Value::String("date".to_string()));
        assert_eq!(eval("DUE-DATE.month"), json!(4));
        assert_eq!(
            eval(r#"dateformat(month + dur(1d), "yyyy-MM-dd")"#),
            Value::String("2026-04-02".to_string())
        );
        assert_eq!(
            eval("typeof(duration)"),
            Value::String("duration".to_string())
        );
        assert_eq!(eval("duration + dur(1h)"), json!(100_800_000_i64));
        assert_eq!(
            eval(r#"choice(reviewed, "yes", "no")"#),
            json!(["yes", "no"])
        );
        assert_eq!(
            eval(r#"regexreplace(file.tasks.text, "(\w+) (.+)", "$2: $1")"#),
            json!([
                "docs [due:: 2026-04-01]: Write",
                "release [owner:: [[People/Bob]]]: Ship"
            ])
        );
        assert_eq!(
            eval(r#"any(regextest("release", file.tasks.text))"#),
            json!(true)
        );
        assert_eq!(
            eval("file.tasks.owner"),
            json!(["[[People/Bob]]", "[[People/Bob]]"])
        );
        assert_eq!(eval("file.tasks.statusType"), json!(["TODO", "DONE"]));
        assert_eq!(eval("file.tasks.status.type"), json!(["TODO", "DONE"]));
        assert_eq!(eval("file.tasks.status.name"), json!(["Todo", "Done"]));
        assert_eq!(
            eval(r#"default(file.day, "none")"#),
            Value::String("none".to_string())
        );
        assert_eq!(
            eval(r"[[Alpha]].file.tasks[0].due"),
            Value::String("2026-04-02".to_string())
        );
        assert_eq!(
            eval(r"[[Alpha]].FILE.NAME"),
            Value::String("Alpha".to_string())
        );
        assert_eq!(eval(r"[[Bob]].role"), Value::String("editor".to_string()));
        assert_eq!(eval(r"[[Dashboard]].inline_expressions"), Value::Null);
    }

    #[test]
    fn dataview_fixture_inline_expressions_evaluate_against_note_metadata() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("dataview", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let expressions: Vec<String> = database
            .connection()
            .prepare(
                "
                SELECT inline_expressions.expression
                FROM inline_expressions
                JOIN documents ON documents.id = inline_expressions.document_id
                WHERE documents.path = 'Dashboard.md'
                ORDER BY inline_expressions.byte_offset_start
                ",
            )
            .expect("statement should prepare")
            .query_map([], |row| row.get(0))
            .expect("query should succeed")
            .collect::<Result<Vec<_>, _>>()
            .expect("rows should collect");
        assert_eq!(expressions, vec!["this.status".to_string()]);

        let note_index = load_note_index(&paths).expect("note index should load");
        let dashboard = note_index
            .get("Dashboard")
            .expect("dashboard note should be indexed");
        let formulas = BTreeMap::new();
        let results = expressions
            .iter()
            .map(|expression| {
                let expr = Parser::new(expression)
                    .expect("expression should parse")
                    .parse()
                    .expect("expression should build AST");
                let ctx = EvalContext::new(dashboard, &formulas).with_note_lookup(&note_index);
                evaluate(&expr, &ctx).expect("expression should evaluate")
            })
            .collect::<Vec<_>>();

        assert_eq!(results, vec![Value::String("draft".to_string())]);
    }

    #[test]
    fn extracts_tasks_plugin_text_annotations() {
        let properties = extract_task_text_properties(
            "Prepare backlog 🗓️ 2026-04-03 ✅ 2026-04-04 ➕ 2026-04-01 🛫 2026-04-02 ⏳ 2026-04-05 🔺 🔁 every week ⛔ ALPHA-1 🆔 BETA-1",
        );

        assert_eq!(
            properties,
            vec![
                ("due".to_string(), "2026-04-03".to_string()),
                ("completion".to_string(), "2026-04-04".to_string()),
                ("created".to_string(), "2026-04-01".to_string()),
                ("start".to_string(), "2026-04-02".to_string()),
                ("scheduled".to_string(), "2026-04-05".to_string()),
                ("priority".to_string(), "highest".to_string()),
                ("recurrence".to_string(), "every week".to_string()),
                ("blocked-by".to_string(), "ALPHA-1".to_string()),
                ("id".to_string(), "BETA-1".to_string()),
            ]
        );
    }

    #[test]
    fn extracts_default_tasks_plugin_symbols() {
        let properties = extract_task_text_properties(
            "Ship release 📅 2026-04-03 ⌛ 2026-04-02 ❌ 2026-04-04 ⏫ 🔁 every day 🏁 delete",
        );

        assert_eq!(
            properties,
            vec![
                ("due".to_string(), "2026-04-03".to_string()),
                ("cancelled".to_string(), "2026-04-04".to_string()),
                ("scheduled".to_string(), "2026-04-02".to_string()),
                ("priority".to_string(), "high".to_string()),
                ("recurrence".to_string(), "every day".to_string()),
                ("on-completion".to_string(), "delete".to_string()),
            ]
        );
        for marker in ["📆", "🗓️", "🗓"] {
            assert_eq!(
                extract_task_text_properties(&format!("Task {marker} 2026-05-01")),
                vec![("due".to_string(), "2026-05-01".to_string())],
                "{marker}"
            );
        }
    }

    #[test]
    fn incremental_scan_skips_unchanged_files() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("initial full scan should succeed");
        let summary =
            scan_vault(&paths, ScanMode::Incremental).expect("incremental scan should succeed");

        assert_eq!(
            summary,
            ScanSummary {
                mode: ScanMode::Incremental,
                discovered: 3,
                added: 0,
                updated: 0,
                unchanged: 3,
                deleted: 0,
                extraction_failures: Vec::new(),
            }
        );
    }

    #[test]
    fn scans_record_file_ctimes_and_backfill_missing_ones() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("initial full scan should succeed");
        let ctimes = |paths: &VaultPaths| {
            let database = CacheDatabase::open(paths).unwrap();
            let mut statement = database
                .connection()
                .prepare("SELECT path, file_ctime FROM documents ORDER BY path")
                .unwrap();
            statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?))
                })
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        let recorded = ctimes(&paths);
        assert_eq!(recorded.len(), 3);
        for (path, ctime) in &recorded {
            let metadata = fs::metadata(vault_root.join(path)).unwrap();
            let expected = file_ctime_millis(&metadata, &vault_root.join(path)).unwrap();
            assert_eq!(*ctime, Some(expected), "{path}");
        }
        // Notes report the recorded value without touching the filesystem.
        let index = load_note_index(&paths).unwrap();
        for (path, ctime) in &recorded {
            let note = index
                .values()
                .find(|note| &note.document_path == path)
                .unwrap();
            assert_eq!(Some(note.file_ctime), *ctime, "{path}");
        }

        // Caches from before the column existed are backfilled by the next
        // incremental scan without reindexing any note.
        CacheDatabase::open(&paths)
            .unwrap()
            .connection()
            .execute("UPDATE documents SET file_ctime = NULL", [])
            .unwrap();
        let summary =
            scan_vault(&paths, ScanMode::Incremental).expect("incremental scan should succeed");
        assert_eq!((summary.updated, summary.unchanged), (0, 3));
        assert_eq!(ctimes(&paths), recorded);
    }

    /// `note_query` as recomputed from the normalized tables.
    fn note_query_drift(paths: &VaultPaths) -> Vec<String> {
        let database = CacheDatabase::open(paths).unwrap();
        let mut statement = database
            .connection()
            .prepare(
                "WITH expected AS (
                     SELECT documents.id AS document_id, documents.path, documents.filename,
                            documents.extension, documents.stat_fingerprint,
                            documents.content_hash AS revision, documents.parser_version,
                            documents.file_size, documents.file_mtime, documents.file_ctime,
                            (SELECT json(canonical_json) FROM properties
                             WHERE properties.document_id = documents.id) AS properties,
                            (SELECT json_group_array(tag_text) FROM
                                (SELECT tag_text FROM tags WHERE tags.document_id = documents.id
                                 ORDER BY tags.rowid)) AS tags,
                            (SELECT json_group_array(alias_text) FROM
                                (SELECT alias_text FROM aliases
                                 WHERE aliases.document_id = documents.id
                                 ORDER BY aliases.rowid)) AS aliases
                     FROM documents),
                 actual AS (
                     SELECT document_id, path, filename, extension, stat_fingerprint, revision,
                            parser_version, file_size, file_mtime, file_ctime,
                            json(properties) AS properties, tags, aliases
                     FROM note_query)
                 SELECT 'missing ' || path FROM (SELECT * FROM expected EXCEPT SELECT * FROM actual)
                 UNION ALL
                 SELECT 'extra ' || path FROM (SELECT * FROM actual EXCEPT SELECT * FROM expected)",
            )
            .unwrap();
        statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[test]
    fn note_query_rows_follow_the_normalized_tables() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).unwrap();
        copy_fixture_vault("dataview", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("full scan should succeed");
        assert_eq!(note_query_drift(&paths), Vec::<String>::new());
        let count = |paths: &VaultPaths| {
            CacheDatabase::open(paths)
                .unwrap()
                .connection()
                .query_row(
                    "SELECT COUNT(*) FROM note_query WHERE stat_fingerprint IS NULL",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap()
        };
        if cfg!(unix) {
            assert_eq!(count(&paths), 0, "every file has a fingerprint");
        }

        fs::write(
            vault_root.join("New.md"),
            "---\naliases: [Fresh]\ntags: [n]\n---\n#x\n",
        )
        .unwrap();
        fs::write(
            vault_root.join("Dashboard.md"),
            "---\nstatus: changed\n---\n#retagged\n",
        )
        .unwrap();
        let renamed = fs::read_dir(vault_root.join("Projects"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        fs::rename(&renamed, vault_root.join("Moved.md")).unwrap();
        scan_vault(&paths, ScanMode::Incremental).expect("incremental scan should succeed");
        assert_eq!(note_query_drift(&paths), Vec::<String>::new());

        fs::remove_file(vault_root.join("New.md")).unwrap();
        scan_vault(&paths, ScanMode::Incremental).expect("incremental scan should succeed");
        assert_eq!(note_query_drift(&paths), Vec::<String>::new());
        scan_vault(&paths, ScanMode::Full).expect("rebuild should succeed");
        assert_eq!(note_query_drift(&paths), Vec::<String>::new());
    }

    #[test]
    fn a_full_rebuild_versions_every_note_above_the_previous_clock() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).unwrap();
        copy_fixture_vault("dataview", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("full scan should succeed");
        let state = |paths: &VaultPaths| {
            let database = CacheDatabase::open(paths).unwrap();
            let connection = database.connection();
            let scalar = |sql: &str| connection.query_row(sql, [], |row| row.get::<_, i64>(0));
            (
                scalar("SELECT version FROM note_store_clock").unwrap(),
                scalar("SELECT min(row_version) FROM note_query").unwrap(),
                scalar("SELECT max(row_version) FROM note_query").unwrap(),
                scalar("SELECT count(DISTINCT row_version) = count(*) FROM note_query").unwrap(),
                scalar("SELECT count(*) FROM sqlite_master WHERE type = 'trigger'").unwrap(),
                scalar("SELECT count(*) FROM graph_confidence_dirty").unwrap(),
            )
        };
        let (clock, _, _, _, triggers, _) = state(&paths);

        scan_vault(&paths, ScanMode::Full).expect("rebuild should succeed");

        let (rebuilt_clock, min_version, max_version, distinct, rebuilt_triggers, dirty) =
            state(&paths);
        assert!(min_version > clock, "{min_version} > {clock}");
        assert!(
            rebuilt_clock >= max_version,
            "{rebuilt_clock} >= {max_version}"
        );
        assert_eq!(distinct, 1, "every row has its own version");
        assert_eq!(
            rebuilt_triggers, triggers,
            "every suspended trigger is back"
        );
        assert_eq!(dirty, 0, "graph confidence was recomputed, not marked");
        assert_eq!(note_query_drift(&paths), Vec::<String>::new());
    }

    #[cfg(unix)]
    #[test]
    fn same_size_edits_with_restored_mtimes_are_rescanned() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).unwrap();
        fs::write(vault_root.join("Note.md"), "---\nstatus: aaaa\n---\n").unwrap();
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("full scan should succeed");
        let mtime = fs::metadata(vault_root.join("Note.md"))
            .unwrap()
            .modified()
            .unwrap();
        fs::write(vault_root.join("Note.md"), "---\nstatus: bbbb\n---\n").unwrap();
        fs::File::options()
            .write(true)
            .open(vault_root.join("Note.md"))
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        let summary =
            scan_vault(&paths, ScanMode::Incremental).expect("incremental scan should succeed");
        assert_eq!(summary.updated, 1, "{summary:?}");
        let status: String = CacheDatabase::open(&paths)
            .unwrap()
            .connection()
            .query_row(
                "SELECT json_extract(properties, '$.status') FROM note_query",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(status, "bbbb");
        assert_eq!(note_query_drift(&paths), Vec::<String>::new());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn freshness_proofs_imply_no_op_scans() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).unwrap();
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        assert!(matches!(
            prove_note_store_fresh(&paths).unwrap(),
            NoteStoreFreshness::Stale(_)
        ));
        scan_vault(&paths, ScanMode::Full).expect("full scan should succeed");
        let settle = |label: &str| {
            assert!(
                matches!(
                    prove_note_store_fresh(&paths).unwrap(),
                    NoteStoreFreshness::Stale(_)
                ),
                "{label}: proven fresh before scanning"
            );
            scan_vault(&paths, ScanMode::Incremental).expect("incremental scan should succeed");
            assert_eq!(
                prove_note_store_fresh(&paths).unwrap(),
                NoteStoreFreshness::Fresh,
                "{label}: not fresh after scanning"
            );
            let again =
                scan_vault(&paths, ScanMode::Incremental).expect("incremental scan should succeed");
            assert_eq!(
                (again.added, again.updated, again.deleted),
                (0, 0, 0),
                "{label}: a fresh proof must mean a no-op scan"
            );
        };
        assert_eq!(
            prove_note_store_fresh(&paths).unwrap(),
            NoteStoreFreshness::Fresh
        );

        fs::write(vault_root.join("Home.md"), "# Home\nedited\n").unwrap();
        settle("edit");
        // Unix change times reveal a same-size edit that restores the
        // modification time; Windows records none, and its scan trusts
        // size and write time as the proof does.
        #[cfg(unix)]
        {
            let note = vault_root.join("Home.md");
            let mtime = fs::metadata(&note).unwrap().modified().unwrap();
            fs::write(&note, "# Home\nEDITED\n").unwrap();
            fs::File::options()
                .write(true)
                .open(&note)
                .unwrap()
                .set_modified(mtime)
                .unwrap();
            settle("same-size edit with a restored mtime");
        }
        fs::write(vault_root.join("Added.md"), "new\n").unwrap();
        settle("add");
        fs::remove_file(vault_root.join("Added.md")).unwrap();
        settle("delete");
        fs::rename(vault_root.join("Home.md"), vault_root.join("Renamed.md")).unwrap();
        settle("rename");
        fs::create_dir_all(vault_root.join(".obsidian")).unwrap();
        fs::write(
            vault_root.join(".obsidian/types.json"),
            "{\"types\": {\"status\": \"text\"}}",
        )
        .unwrap();
        settle("property type configuration");
        fs::write(
            paths
                .operational_state_dir()
                .unwrap()
                .join("move-journal.json"),
            "{}",
        )
        .unwrap();
        assert!(matches!(
            prove_note_store_fresh(&paths).unwrap(),
            NoteStoreFreshness::Stale(_)
        ));
    }

    #[test]
    fn no_op_incremental_scan_preserves_existing_link_resolution_rows() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("ambiguous-links", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("initial full scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let before_links = resolved_links(database.connection());
        let before_diagnostic_ids =
            diagnostic_ids_by_kind(database.connection(), "unresolved_link");
        drop(database);

        let summary =
            scan_vault(&paths, ScanMode::Incremental).expect("incremental scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");

        assert_eq!(summary.updated, 0);
        assert_eq!(summary.deleted, 0);
        assert_eq!(summary.added, 0);
        assert_eq!(summary.unchanged, 4);
        assert_eq!(resolved_links(database.connection()), before_links);
        assert_eq!(
            diagnostic_ids_by_kind(database.connection(), "unresolved_link"),
            before_diagnostic_ids
        );
    }

    #[test]
    fn no_op_incremental_scan_preserves_chunk_search_rows() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("initial full scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let before_rows = chunk_search_rows(database.connection());
        drop(database);

        let summary =
            scan_vault(&paths, ScanMode::Incremental).expect("incremental scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");

        assert_eq!(summary.updated, 0);
        assert_eq!(summary.deleted, 0);
        assert_eq!(summary.added, 0);
        assert_eq!(summary.unchanged, 3);
        assert_eq!(chunk_search_rows(database.connection()), before_rows);
    }

    #[test]
    fn full_scan_populates_chunk_search_index() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");

        assert_eq!(
            search_chunk_paths(database.connection(), "dashboard"),
            vec!["Home.md"]
        );
        assert_eq!(
            search_chunk_paths(database.connection(), "Start"),
            vec!["Home.md"]
        );
        assert_eq!(
            search_chunk_paths(database.connection(), "Robert"),
            vec!["People/Bob.md"]
        );
    }

    #[test]
    fn incremental_scan_refreshes_chunk_search_rows_for_changed_notes() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("initial full scan should succeed");
        fs::write(
            vault_root.join("Home.md"),
            "---\naliases:\n  - Launch\n---\n\n# Home\n\nPortal note.\n",
        )
        .expect("updated note should be written");

        let summary =
            scan_vault(&paths, ScanMode::Incremental).expect("incremental scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");

        assert_eq!(summary.updated, 1);
        assert_eq!(
            search_chunk_paths(database.connection(), "dashboard"),
            Vec::<String>::new()
        );
        assert_eq!(
            search_chunk_paths(database.connection(), "Start"),
            Vec::<String>::new()
        );
        assert_eq!(
            search_chunk_paths(database.connection(), "Launch"),
            vec!["Home.md"]
        );
        assert_eq!(
            search_chunk_paths(database.connection(), "Portal"),
            vec!["Home.md"]
        );
    }

    #[test]
    fn incremental_scan_reuses_chunk_ids_when_frontmatter_changes_only() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("initial full scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let before_chunk_ids = chunk_ids_for_document(database.connection(), "Home.md");
        drop(database);

        fs::write(
            vault_root.join("Home.md"),
            "---\naliases:\n  - Start\n  - Landing\n\
             tags:\n  - dashboard\n---\n\n# Home\n\n\
             Home links to [[Projects/Alpha]] and [[People/Bob|Bob]].\n\n\
             The dashboard note uses the tag #index.\n",
        )
        .expect("updated note should be written");

        let summary =
            scan_vault(&paths, ScanMode::Incremental).expect("incremental scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");

        assert_eq!(summary.updated, 1);
        assert_eq!(
            chunk_ids_for_document(database.connection(), "Home.md"),
            before_chunk_ids
        );
    }

    fn document_id_at(connection: &Connection, path: &str) -> Option<String> {
        connection
            .query_row("SELECT id FROM documents WHERE path = ?1", [path], |row| {
                row.get(0)
            })
            .optional()
            .expect("document lookup should succeed")
    }

    #[test]
    fn incremental_scan_keeps_identity_for_external_rename() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("initial full scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let before_id = document_id_at(database.connection(), "Home.md").expect("home id");
        let before_chunk_ids = chunk_ids_for_document(database.connection(), "Home.md");
        drop(database);

        fs::rename(vault_root.join("Home.md"), vault_root.join("Start.md"))
            .expect("rename should succeed");
        let summary =
            scan_vault(&paths, ScanMode::Incremental).expect("incremental scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");

        assert_eq!((summary.added, summary.deleted, summary.updated), (0, 0, 1));
        assert_eq!(document_id_at(database.connection(), "Home.md"), None);
        assert_eq!(
            document_id_at(database.connection(), "Start.md"),
            Some(before_id)
        );
        assert_eq!(
            chunk_ids_for_document(database.connection(), "Start.md"),
            before_chunk_ids
        );
    }

    #[test]
    fn incremental_scan_does_not_guess_identity_for_duplicate_content() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::write(vault_root.join("a.md"), "# Same\n").expect("note should be written");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("initial full scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let before_id = document_id_at(database.connection(), "a.md").expect("id");
        drop(database);

        fs::remove_file(vault_root.join("a.md")).expect("remove should succeed");
        fs::write(vault_root.join("b.md"), "# Same\n").expect("note should be written");
        fs::write(vault_root.join("c.md"), "# Same\n").expect("note should be written");
        let summary =
            scan_vault(&paths, ScanMode::Incremental).expect("incremental scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");

        assert_eq!((summary.added, summary.deleted), (2, 1));
        for path in ["b.md", "c.md"] {
            assert_ne!(
                document_id_at(database.connection(), path),
                Some(before_id.clone())
            );
        }
    }

    #[test]
    fn incremental_scan_does_not_transfer_identity_between_empty_files() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::write(vault_root.join("a.md"), "").expect("empty note should be written");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("initial full scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let before_id = document_id_at(database.connection(), "a.md").expect("id");
        drop(database);

        fs::remove_file(vault_root.join("a.md")).expect("remove should succeed");
        fs::write(vault_root.join("b.md"), "").expect("empty note should be written");
        let summary =
            scan_vault(&paths, ScanMode::Incremental).expect("incremental scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");

        assert_eq!((summary.added, summary.deleted), (1, 1));
        assert_ne!(
            document_id_at(database.connection(), "b.md"),
            Some(before_id)
        );
    }

    #[test]
    fn scan_respects_gitignore_and_hidden_directories() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(vault_root.join("notes")).expect("notes dir should be created");
        fs::create_dir_all(vault_root.join(".hidden")).expect("hidden dir should be created");
        fs::write(vault_root.join(".gitignore"), "ignored.md\n").expect("gitignore should exist");
        fs::write(vault_root.join("notes/keep.md"), "# keep").expect("keep note should exist");
        fs::write(vault_root.join("ignored.md"), "# ignored").expect("ignored note should exist");
        fs::write(vault_root.join(".hidden/secret.md"), "# secret")
            .expect("hidden note should exist");
        let paths = VaultPaths::new(&vault_root);

        let summary = scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");

        assert_eq!(summary.discovered, 1);
        assert_eq!(
            document_paths(database.connection()),
            vec!["notes/keep.md".to_string()]
        );
    }

    #[test]
    fn scan_ignores_parent_gitignore_outside_the_vault() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let parent_root = temp_dir.path().join("parent");
        // The vault is its own Git work tree, so ignore files above it are
        // outside every repository that contains the vault.
        let vault_root = parent_root.join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(vault_root.join(".git")).expect("git marker should be created");
        fs::write(vault_root.join(".git/HEAD"), "ref: refs/heads/main\n").expect("HEAD");
        fs::create_dir_all(vault_root.join("notes")).expect("notes dir should be created");
        fs::write(parent_root.join(".gitignore"), "**/*.md\n")
            .expect("parent gitignore should exist");
        fs::write(vault_root.join("a.md"), "# a").expect("root note should exist");
        fs::write(vault_root.join("notes/b.md"), "# b").expect("nested note should exist");
        let paths = VaultPaths::new(&vault_root);

        let summary = scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");

        assert_eq!(summary.discovered, 2);
        assert_eq!(
            document_paths(database.connection()),
            vec!["a.md".to_string(), "notes/b.md".to_string()]
        );
    }

    #[test]
    fn scan_applies_enclosing_repository_gitignore_to_nested_vaults() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let repository = temp_dir.path().join("site");
        let vault_root = repository.join("docs");
        fs::create_dir_all(repository.join(".git")).expect("git marker should be created");
        fs::write(repository.join(".git/HEAD"), "ref: refs/heads/main\n").expect("HEAD");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(vault_root.join("generated")).expect("generated dir should exist");
        fs::create_dir_all(vault_root.join("guide")).expect("guide dir should exist");
        // `docs/` itself is listed to prove a repository-ignored vault is still indexed.
        fs::write(
            repository.join(".gitignore"),
            "*.tmp
/docs/generated/
docs/
!docs/
",
        )
        .expect("repository gitignore should exist");
        fs::write(
            vault_root.join("guide/.gitignore"),
            "draft-*.md
",
        )
        .expect("vault gitignore should exist");
        fs::write(vault_root.join("index.md"), "# Home").expect("home");
        fs::write(vault_root.join("guide/setup.md"), "# Setup").expect("setup");
        fs::write(vault_root.join("guide/draft-plan.md"), "# Draft").expect("draft");
        fs::write(vault_root.join("scratch.tmp"), "tmp").expect("scratch");
        fs::write(vault_root.join("generated/api.md"), "# API").expect("generated");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");

        assert_eq!(
            document_paths(database.connection()),
            vec!["guide/setup.md".to_string(), "index.md".to_string()]
        );
    }

    #[test]
    fn scan_indexes_a_vault_directory_ignored_by_its_repository() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let repository = temp_dir.path().join("code");
        let vault_root = repository.join("private-notes");
        fs::create_dir_all(repository.join(".git")).expect("git marker should be created");
        fs::write(repository.join(".git/HEAD"), "ref: refs/heads/main\n").expect("HEAD");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::write(
            repository.join(".gitignore"),
            "private-notes/
",
        )
        .expect("repository gitignore should exist");
        fs::write(vault_root.join("idea.md"), "# Idea").expect("idea");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");

        assert_eq!(
            document_paths(database.connection()),
            vec!["idea.md".to_string()]
        );
    }

    #[test]
    fn fixture_config_is_loaded_with_obsidian_defaults() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        let loaded = load_vault_config(&paths);

        assert!(loaded.diagnostics.is_empty());
        assert_eq!(loaded.config.link_resolution, LinkResolutionMode::Shortest);
        assert_eq!(loaded.config.link_style, LinkStylePreference::Wikilink);
        assert_eq!(
            loaded.config.property_types.get("status"),
            Some(&"text".to_string())
        );
    }

    #[test]
    fn dataview_plugin_settings_control_inline_expression_prefixes() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(vault_root.join(".obsidian/plugins/dataview"))
            .expect("dataview plugin dir should be created");
        fs::write(
            vault_root.join(".obsidian/plugins/dataview/data.json"),
            r#"{
              "inlineQueryPrefix": "dv:"
            }"#,
        )
        .expect("dataview settings should be written");
        fs::write(
            vault_root.join("Dashboard.md"),
            "status:: draft\n`dv: this.status`\n`= this.other`\n",
        )
        .expect("note should be written");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let expressions: Vec<String> = database
            .connection()
            .prepare(
                "
                SELECT inline_expressions.expression
                FROM inline_expressions
                JOIN documents ON documents.id = inline_expressions.document_id
                WHERE documents.path = 'Dashboard.md'
                ORDER BY inline_expressions.byte_offset_start
                ",
            )
            .expect("statement should prepare")
            .query_map([], |row| row.get(0))
            .expect("query should succeed")
            .collect::<Result<Vec<_>, _>>()
            .expect("rows should collect");

        assert_eq!(expressions, vec!["this.status".to_string()]);
    }

    #[test]
    fn broken_frontmatter_vault_emits_parse_diagnostics() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("broken-frontmatter", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        let summary = scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");

        assert_eq!(summary.discovered, 2);
        assert_eq!(count_rows(database.connection(), "documents"), 2);
        assert_eq!(count_rows(database.connection(), "diagnostics"), 1);
        assert_eq!(
            diagnostic_kinds(database.connection()),
            vec!["parse_error".to_string()]
        );
    }

    #[test]
    fn messy_block_scalar_frontmatter_is_recovered_without_parse_errors() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::create_dir_all(&vault_root).expect("vault should be created");
        fs::write(
            vault_root.join("card.md"),
            concat!(
                "---\n",
                "title: Panam\n",
                "cardFirstMessage: |-\n",
                "  **Panam:** First line.\n",
                "![Tumblr](assets/example.gif)\n",
                "cardSummary: Summary\n",
                "---\n",
                "\n",
                "# Card\n",
                "\n",
                "Body.\n",
            ),
        )
        .expect("fixture note should be written");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");

        assert_eq!(
            diagnostic_count_by_kind(database.connection(), "parse_error"),
            0
        );
        assert_eq!(count_rows(database.connection(), "documents"), 1);
    }

    #[test]
    fn ambiguous_links_fixture_resolves_and_emits_diagnostics() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("ambiguous-links", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let resolved = resolved_links(database.connection());

        assert_eq!(
            resolved,
            vec![
                (
                    "Projects/Source.md".to_string(),
                    "[[Topic]]".to_string(),
                    Some("Projects/Topic.md".to_string())
                ),
                (
                    "Projects/Source.md".to_string(),
                    "[[Archived Topic]]".to_string(),
                    Some("Archive/Topic.md".to_string())
                ),
                ("Root.md".to_string(), "[[Topic]]".to_string(), None),
            ]
        );
        assert_eq!(
            diagnostic_kinds(database.connection()),
            vec!["unresolved_link".to_string()]
        );
    }

    /// Target-pool changes re-resolve only documents whose links share a
    /// resolution key with an old or new target; after every structural edit
    /// the incremental index must equal a full rebuild.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn target_pool_changes_resolve_exactly_like_a_full_scan() {
        type Edit<'a> = (&'a str, Box<dyn Fn() + 'a>);
        fn snapshot(connection: &rusqlite::Connection) -> Vec<String> {
            let mut rows = Vec::new();
            for sql in [
                "SELECT source.path || '|' || links.raw_text || '|' || links.byte_offset || '|'
                        || COALESCE(target.path, '-')
                 FROM links JOIN documents AS source ON source.id = links.source_document_id
                 LEFT JOIN documents AS target ON target.id = links.resolved_target_id
                 ORDER BY 1",
                "SELECT key || '|' || observed_type || '|' || usage_count || '|' || namespace
                 FROM property_catalog ORDER BY 1",
            ] {
                let mut statement = connection.prepare(sql).unwrap();
                rows.extend(
                    statement
                        .query_map([], |row| row.get::<_, String>(0))
                        .unwrap()
                        .map(Result::unwrap),
                );
            }
            // Diagnostics name candidate documents by ID, which a rebuild
            // reassigns, so candidates compare as a set of paths.
            let mut statement = connection
                .prepare(
                    "SELECT documents.path, diagnostics.kind, diagnostics.message,
                            diagnostics.detail
                     FROM diagnostics JOIN documents ON documents.id = diagnostics.document_id",
                )
                .unwrap();
            let diagnostics = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect::<Vec<_>>();
            rows.extend(
                diagnostics
                    .into_iter()
                    .map(|(path, kind, message, detail)| {
                        let detail = normalize_diagnostic_detail(connection, &detail);
                        format!("{path}|{kind}|{message}|{detail}")
                    }),
            );
            rows.sort();
            rows
        }
        let temp_dir = TempDir::new().unwrap();
        let root = temp_dir.path().join("vault");
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        let write = |path: &str, contents: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        };
        write(
            "Hub.md",
            "---\nstatus: open\n---\n[[Alpha]] [[Beta]] [[Later]] [[Nick]] [[notes/Gamma]] [rel](notes/Gamma.md) [[Dup]] [[Missing]]\n",
        );
        write(
            "Alpha.md",
            "---\naliases: [Nick]\npriority: 1\n---\n[[Hub]]\n",
        );
        write("Beta.md", "[[Alpha]] [[../Hub]]\n");
        write(
            "notes/Gamma.md",
            "---\ntags: [x]\n---\n[[Beta]] [up](../Hub.md)\n",
        );
        write("notes/Dup.md", "dup one\n");
        write("Unrelated.md", "---\nowner: me\n---\n[[Elsewhere]]\n");
        let paths = VaultPaths::new(&root);
        scan_vault(&paths, ScanMode::Full).unwrap();
        let edits: Vec<Edit<'_>> = vec![
            (
                "a new note resolves a missing link",
                Box::new(|| write("Later.md", "new\n")),
            ),
            (
                "a same-name note makes a link ambiguous",
                Box::new(|| write("other/Dup.md", "dup two\n")),
            ),
            (
                "a target note is deleted",
                Box::new(|| fs::remove_file(root.join("Beta.md")).unwrap()),
            ),
            (
                "a target note is renamed",
                Box::new(|| {
                    fs::rename(root.join("Alpha.md"), root.join("notes/Alpha.md")).unwrap();
                }),
            ),
            (
                "an alias moves to another note",
                Box::new(|| {
                    write("notes/Alpha.md", "---\npriority: 1\n---\n[[Hub]]\n");
                    write("Later.md", "---\naliases: [Nick]\n---\nnew\n");
                }),
            ),
            (
                "the last note with a property is deleted",
                Box::new(|| fs::remove_file(root.join("Unrelated.md")).unwrap()),
            ),
            (
                "a deleted note comes back",
                Box::new(|| write("Beta.md", "[[Alpha]] [[Nick]]\n")),
            ),
            (
                "a property changes type and another is removed",
                Box::new(|| {
                    write("notes/Alpha.md", "---\npriority: high\n---\n[[Hub]]\n");
                    write(
                        "Hub.md",
                        "[[Alpha]] [[Later]] [[Nick]] [[Dup]]\nstatus:: inline\n",
                    );
                }),
            ),
        ];
        for (name, edit) in edits {
            edit();
            scan_vault(&paths, ScanMode::Incremental).unwrap();
            let database = CacheDatabase::open(&paths).unwrap();
            let incremental = snapshot(database.connection());
            drop(database);
            scan_vault(&paths, ScanMode::Full).unwrap();
            let database = CacheDatabase::open(&paths).unwrap();
            let full = snapshot(database.connection());
            let only_incremental = incremental
                .iter()
                .filter(|row| !full.contains(row))
                .collect::<Vec<_>>();
            let only_full = full
                .iter()
                .filter(|row| !incremental.contains(row))
                .collect::<Vec<_>>();
            assert!(
                only_incremental.is_empty() && only_full.is_empty(),
                "{name}: incremental only {only_incremental:#?}, full only {only_full:#?}"
            );
        }
    }

    #[test]
    fn incremental_scan_reresolves_links_when_aliases_change() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::write(
            vault_root.join("Target.md"),
            "---\naliases:\n  - Old Name\n---\n# Target\n",
        )
        .expect("target should be written");
        fs::write(
            vault_root.join("Source.md"),
            "See [[New Name]] and [[Old Name]].\n",
        )
        .expect("source should be written");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("full scan should succeed");

        fs::write(
            vault_root.join("Target.md"),
            "---\naliases:\n  - New Name\n---\n# Target renamed alias\n",
        )
        .expect("target should be rewritten");
        scan_vault(&paths, ScanMode::Incremental).expect("incremental scan should succeed");

        let database = CacheDatabase::open(&paths).expect("database should open");
        assert_eq!(
            resolved_links(database.connection()),
            vec![
                (
                    "Source.md".to_string(),
                    "[[New Name]]".to_string(),
                    Some("Target.md".to_string())
                ),
                ("Source.md".to_string(), "[[Old Name]]".to_string(), None),
            ]
        );
        assert_eq!(
            diagnostic_kinds(database.connection()),
            vec!["unresolved_link".to_string()]
        );
    }

    #[test]
    fn fixture_vaults_reindex_idempotently() {
        for fixture in fixture_names() {
            let temp_dir = TempDir::new().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault(fixture, &vault_root);
            let paths = VaultPaths::new(&vault_root);

            scan_vault(&paths, ScanMode::Full).expect("full scan should succeed");
            let before = cache_signature(
                CacheDatabase::open(&paths)
                    .expect("database should open")
                    .connection(),
            );

            let summary =
                scan_vault(&paths, ScanMode::Incremental).expect("incremental scan should succeed");
            let after = cache_signature(
                CacheDatabase::open(&paths)
                    .expect("database should open")
                    .connection(),
            );

            assert_eq!(summary.added, 0, "fixture {fixture} should not add rows");
            assert_eq!(
                summary.updated, 0,
                "fixture {fixture} should not update rows"
            );
            assert_eq!(
                summary.deleted, 0,
                "fixture {fixture} should not delete rows"
            );
            assert_eq!(before, after, "fixture {fixture} should be idempotent");
        }
    }

    /// A full scan replaces every document ID, and clears the cache with
    /// foreign keys off, so every table referencing documents must be
    /// cleared too: none may keep rows for IDs that no longer exist.
    #[test]
    fn full_rescans_leave_no_rows_for_replaced_documents() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir");
        std::fs::write(
            vault_root.join("Note.md"),
            "# Note\n\n%% Waypoint %%\n\n[[Other]] #tag\n- [ ] task\n",
        )
        .expect("note");
        std::fs::write(vault_root.join("Other.md"), "---\nkey: value\n---\n").expect("note");
        std::fs::write(
            vault_root.join("Board.canvas"),
            r#"{"nodes":[{"id":"a","type":"file","file":"Note.md","x":0,"y":0,"width":1,"height":1},{"id":"b","type":"text","text":"[[Other]]","x":0,"y":0,"width":1,"height":1}],"edges":[{"id":"e","fromNode":"a","toNode":"b"}]}"#,
        )
        .expect("canvas");
        let paths = VaultPaths::new(&vault_root);
        for _ in 0..3 {
            scan_vault(&paths, ScanMode::Full).expect("full scan should succeed");
        }
        let database = CacheDatabase::open(&paths).expect("database should open");
        let connection = database.connection();
        let references = connection
            .prepare(
                "SELECT m.name, f.\"from\" FROM sqlite_master m
                 JOIN pragma_foreign_key_list(m.name) f
                 WHERE m.type = 'table' AND f.\"table\" = 'documents'",
            )
            .expect("statement should prepare")
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .expect("query should succeed")
            .map(Result::unwrap)
            .collect::<Vec<_>>();
        assert!(references.len() > 20, "{references:?}");
        let mut checked = 0;
        for (table, column) in references {
            let rows: i64 = connection
                .query_row(&format!("SELECT COUNT(*) FROM \"{table}\""), [], |row| {
                    row.get(0)
                })
                .expect("count");
            checked += usize::from(rows > 0);
            let orphans: i64 = connection
                .query_row(
                    &format!(
                        "SELECT COUNT(*) FROM \"{table}\" WHERE \"{column}\" IS NOT NULL
                         AND \"{column}\" NOT IN (SELECT id FROM documents)"
                    ),
                    [],
                    |row| row.get(0),
                )
                .expect("count");
            assert_eq!(
                orphans, 0,
                "{table}.{column} keeps rows for replaced documents"
            );
        }
        assert!(checked > 8, "too few populated tables: {checked}");
    }

    #[test]
    fn rebuild_matches_incremental_cache_state_for_fixture_vaults() {
        for fixture in fixture_names() {
            let temp_dir = TempDir::new().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault(fixture, &vault_root);
            let paths = VaultPaths::new(&vault_root);

            scan_vault(&paths, ScanMode::Full).expect("full scan should succeed");
            let baseline = cache_signature(
                CacheDatabase::open(&paths)
                    .expect("database should open")
                    .connection(),
            );

            crate::rebuild_vault(&paths, &crate::RebuildQuery { dry_run: false })
                .expect("rebuild should succeed");
            let rebuilt = cache_signature(
                CacheDatabase::open(&paths)
                    .expect("database should open")
                    .connection(),
            );

            assert_eq!(
                baseline, rebuilt,
                "fixture {fixture} should rebuild to the same logical state"
            );
        }
    }

    fn fixture_names() -> [&'static str; 7] {
        [
            "basic",
            "ambiguous-links",
            "mixed-properties",
            "broken-frontmatter",
            "move-rewrite",
            "attachments",
            "bases",
        ]
    }

    fn cache_signature(connection: &Connection) -> Value {
        json!({
            "documents": document_signature_rows(connection),
            "headings": heading_signature_rows(connection),
            "block_refs": block_ref_signature_rows(connection),
            "links": link_signature_rows(connection),
            "aliases": alias_signature_rows(connection),
            "tags": tag_signature_rows(connection),
            "chunks": chunk_signature_rows(connection),
            "search_chunk_content": search_signature_rows(connection),
            "diagnostics": diagnostic_signature_rows(connection),
            "properties": property_signature_rows(connection),
            "property_values": property_value_signature_rows(connection),
            "property_list_items": property_list_item_signature_rows(connection),
            "property_catalog": property_catalog_signature_rows(connection),
        })
    }

    fn document_paths(connection: &Connection) -> Vec<String> {
        let mut statement = connection
            .prepare("SELECT path FROM documents ORDER BY path")
            .expect("statement should prepare");
        let rows = statement
            .query_map([], |row| row.get(0))
            .expect("query should succeed");

        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn resolved_links(connection: &Connection) -> Vec<(String, String, Option<String>)> {
        let mut statement = connection
            .prepare(
                "
                SELECT source.path, links.raw_text, target.path
                FROM links
                JOIN documents AS source ON source.id = links.source_document_id
                LEFT JOIN documents AS target ON target.id = links.resolved_target_id
                ORDER BY source.path, links.byte_offset
                ",
            )
            .expect("statement should prepare");
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .expect("query should succeed");

        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn diagnostic_kinds(connection: &Connection) -> Vec<String> {
        let mut statement = connection
            .prepare("SELECT kind FROM diagnostics ORDER BY kind")
            .expect("statement should prepare");
        let rows = statement
            .query_map([], |row| row.get(0))
            .expect("query should succeed");

        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn diagnostic_ids_by_kind(connection: &Connection, kind: &str) -> Vec<String> {
        let mut statement = connection
            .prepare("SELECT id FROM diagnostics WHERE kind = ?1 ORDER BY id")
            .expect("statement should prepare");
        let rows = statement
            .query_map([kind], |row| row.get(0))
            .expect("query should succeed");

        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn diagnostic_count_by_kind(connection: &Connection, kind: &str) -> i64 {
        connection
            .query_row(
                "SELECT COUNT(*) FROM diagnostics WHERE kind = ?1",
                [kind],
                |row| row.get(0),
            )
            .expect("diagnostic count should be readable")
    }

    fn count_rows(connection: &Connection, table_name: &str) -> i64 {
        connection
            .query_row(&format!("SELECT COUNT(*) FROM {table_name}"), [], |row| {
                row.get(0)
            })
            .expect("row count should be readable")
    }

    fn search_chunk_paths(connection: &Connection, query: &str) -> Vec<String> {
        let mut statement = connection
            .prepare(
                "
                SELECT DISTINCT documents.path
                FROM search_chunks_fts
                JOIN search_chunk_content ON search_chunks_fts.rowid = search_chunk_content.id
                JOIN documents ON documents.id = search_chunk_content.document_id
                WHERE search_chunks_fts MATCH ?1
                ORDER BY documents.path
                ",
            )
            .expect("statement should prepare");
        let rows = statement
            .query_map([query], |row| row.get(0))
            .expect("query should succeed");

        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn chunk_search_rows(connection: &Connection) -> Vec<(i64, String, String)> {
        let mut statement = connection
            .prepare(
                "
                SELECT id, chunk_id, content
                FROM search_chunk_content
                ORDER BY id
                ",
            )
            .expect("statement should prepare");
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .expect("query should succeed");

        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn chunk_ids_for_document(connection: &Connection, path: &str) -> Vec<String> {
        let mut statement = connection
            .prepare(
                "
                SELECT chunks.id
                FROM chunks
                JOIN documents ON documents.id = chunks.document_id
                WHERE documents.path = ?1
                ORDER BY chunks.sequence_index
                ",
            )
            .expect("statement should prepare");
        let rows = statement
            .query_map([path], |row| row.get(0))
            .expect("query should succeed");

        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn property_value_type(connection: &Connection, path: &str, key: &str) -> Option<String> {
        connection
            .query_row(
                "
                SELECT property_values.value_type
                FROM property_values
                JOIN documents ON documents.id = property_values.document_id
                WHERE documents.path = ?1 AND property_values.key = ?2
                ",
                params![path, key],
                |row| row.get(0),
            )
            .ok()
    }

    fn property_list_items(connection: &Connection, path: &str, key: &str) -> Vec<String> {
        let mut statement = connection
            .prepare(
                "
                SELECT property_list_items.value_text
                FROM property_list_items
                JOIN documents ON documents.id = property_list_items.document_id
                WHERE documents.path = ?1 AND property_list_items.key = ?2
                ORDER BY property_list_items.item_index
                ",
            )
            .expect("statement should prepare");
        let rows = statement
            .query_map(params![path, key], |row| row.get(0))
            .expect("query should succeed");

        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn document_signature_rows(connection: &Connection) -> Vec<Value> {
        let mut statement = connection
            .prepare(
                "
                SELECT path, filename, extension, raw_frontmatter, file_size, parser_version
                FROM documents
                ORDER BY path
                ",
            )
            .expect("statement should prepare");
        let rows = statement
            .query_map([], |row| {
                Ok(json!({
                    "path": row.get::<_, String>(0)?,
                    "filename": row.get::<_, String>(1)?,
                    "extension": row.get::<_, String>(2)?,
                    "raw_frontmatter": row.get::<_, Option<String>>(3)?,
                    "file_size": row.get::<_, i64>(4)?,
                    "parser_version": row.get::<_, u32>(5)?,
                }))
            })
            .expect("query should succeed");
        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn search_content_rows(connection: &Connection) -> Vec<(String, String)> {
        let mut statement = connection
            .prepare(
                "
                SELECT documents.path, search_chunk_content.content
                FROM search_chunk_content
                JOIN documents ON documents.id = search_chunk_content.document_id
                ORDER BY documents.path, search_chunk_content.id
                ",
            )
            .expect("statement should prepare");
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .expect("query should succeed");
        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn heading_signature_rows(connection: &Connection) -> Vec<Value> {
        let mut statement = connection
            .prepare(
                "
                SELECT documents.path, headings.level, headings.text, headings.byte_offset
                FROM headings
                JOIN documents ON documents.id = headings.document_id
                ORDER BY documents.path, headings.byte_offset
                ",
            )
            .expect("statement should prepare");
        let rows = statement
            .query_map([], |row| {
                Ok(json!({
                    "document_path": row.get::<_, String>(0)?,
                    "level": row.get::<_, i64>(1)?,
                    "text": row.get::<_, String>(2)?,
                    "byte_offset": row.get::<_, i64>(3)?,
                }))
            })
            .expect("query should succeed");
        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn block_ref_signature_rows(connection: &Connection) -> Vec<Value> {
        let mut statement = connection
            .prepare(
                "
                SELECT
                    documents.path,
                    block_refs.block_id_text,
                    block_refs.block_id_byte_offset,
                    block_refs.target_block_byte_start,
                    block_refs.target_block_byte_end
                FROM block_refs
                JOIN documents ON documents.id = block_refs.document_id
                ORDER BY documents.path, block_refs.block_id_byte_offset
                ",
            )
            .expect("statement should prepare");
        let rows = statement
            .query_map([], |row| {
                Ok(json!({
                    "document_path": row.get::<_, String>(0)?,
                    "block_id_text": row.get::<_, String>(1)?,
                    "block_id_byte_offset": row.get::<_, i64>(2)?,
                    "target_block_byte_start": row.get::<_, i64>(3)?,
                    "target_block_byte_end": row.get::<_, i64>(4)?,
                }))
            })
            .expect("query should succeed");
        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn link_signature_rows(connection: &Connection) -> Vec<Value> {
        let mut statement = connection
            .prepare(
                "
                SELECT
                    source.path,
                    links.raw_text,
                    links.link_kind,
                    links.display_text,
                    links.target_path_candidate,
                    links.target_heading,
                    links.target_block,
                    target.path,
                    links.origin_context,
                    links.byte_offset
                FROM links
                JOIN documents AS source ON source.id = links.source_document_id
                LEFT JOIN documents AS target ON target.id = links.resolved_target_id
                ORDER BY source.path, links.byte_offset, links.raw_text
                ",
            )
            .expect("statement should prepare");
        let rows = statement
            .query_map([], |row| {
                Ok(json!({
                    "source_path": row.get::<_, String>(0)?,
                    "raw_text": row.get::<_, String>(1)?,
                    "link_kind": row.get::<_, String>(2)?,
                    "display_text": row.get::<_, Option<String>>(3)?,
                    "target_path_candidate": row.get::<_, Option<String>>(4)?,
                    "target_heading": row.get::<_, Option<String>>(5)?,
                    "target_block": row.get::<_, Option<String>>(6)?,
                    "resolved_target_path": row.get::<_, Option<String>>(7)?,
                    "origin_context": row.get::<_, String>(8)?,
                    "byte_offset": row.get::<_, i64>(9)?,
                }))
            })
            .expect("query should succeed");
        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn alias_signature_rows(connection: &Connection) -> Vec<Value> {
        let mut statement = connection
            .prepare(
                "
                SELECT documents.path, aliases.alias_text
                FROM aliases
                JOIN documents ON documents.id = aliases.document_id
                ORDER BY documents.path, aliases.alias_text
                ",
            )
            .expect("statement should prepare");
        let rows = statement
            .query_map([], |row| {
                Ok(json!({
                    "document_path": row.get::<_, String>(0)?,
                    "alias_text": row.get::<_, String>(1)?,
                }))
            })
            .expect("query should succeed");
        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn tag_signature_rows(connection: &Connection) -> Vec<Value> {
        let mut statement = connection
            .prepare(
                "
                SELECT documents.path, tags.tag_text
                FROM tags
                JOIN documents ON documents.id = tags.document_id
                ORDER BY documents.path, tags.tag_text
                ",
            )
            .expect("statement should prepare");
        let rows = statement
            .query_map([], |row| {
                Ok(json!({
                    "document_path": row.get::<_, String>(0)?,
                    "tag_text": row.get::<_, String>(1)?,
                }))
            })
            .expect("query should succeed");
        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn chunk_signature_rows(connection: &Connection) -> Vec<Value> {
        let mut statement = connection
            .prepare(
                "
                SELECT
                    documents.path,
                    chunks.sequence_index,
                    chunks.heading_path,
                    chunks.byte_offset_start,
                    chunks.byte_offset_end,
                    chunks.content_hash,
                    chunks.content,
                    chunks.chunk_strategy,
                    chunks.chunk_version
                FROM chunks
                JOIN documents ON documents.id = chunks.document_id
                ORDER BY documents.path, chunks.sequence_index
                ",
            )
            .expect("statement should prepare");
        let rows = statement
            .query_map([], |row| {
                Ok(json!({
                    "document_path": row.get::<_, String>(0)?,
                    "sequence_index": row.get::<_, i64>(1)?,
                    "heading_path": row.get::<_, String>(2)?,
                    "byte_offset_start": row.get::<_, i64>(3)?,
                    "byte_offset_end": row.get::<_, i64>(4)?,
                    "content_hash": blob_to_hex(&row.get::<_, Vec<u8>>(5)?),
                    "content": row.get::<_, String>(6)?,
                    "chunk_strategy": row.get::<_, String>(7)?,
                    "chunk_version": row.get::<_, i64>(8)?,
                }))
            })
            .expect("query should succeed");
        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn search_signature_rows(connection: &Connection) -> Vec<Value> {
        let mut statement = connection
            .prepare(
                "
                SELECT documents.path, search_chunk_content.content, search_chunk_content.document_title,
                       search_chunk_content.aliases, search_chunk_content.headings
                FROM search_chunk_content
                JOIN documents ON documents.id = search_chunk_content.document_id
                ORDER BY documents.path, search_chunk_content.id
                ",
            )
            .expect("statement should prepare");
        let rows = statement
            .query_map([], |row| {
                Ok(json!({
                    "document_path": row.get::<_, String>(0)?,
                    "content": row.get::<_, String>(1)?,
                    "document_title": row.get::<_, String>(2)?,
                    "aliases": row.get::<_, String>(3)?,
                    "headings": row.get::<_, String>(4)?,
                }))
            })
            .expect("query should succeed");
        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn diagnostic_signature_rows(connection: &Connection) -> Vec<Value> {
        let mut statement = connection
            .prepare(
                "
                SELECT documents.path, diagnostics.kind, diagnostics.message, diagnostics.detail
                FROM diagnostics
                LEFT JOIN documents ON documents.id = diagnostics.document_id
                ORDER BY documents.path, diagnostics.kind, diagnostics.message, diagnostics.detail
                ",
            )
            .expect("statement should prepare");
        let rows = statement
            .query_map([], |row| {
                Ok(json!({
                    "document_path": row.get::<_, Option<String>>(0)?,
                    "kind": row.get::<_, String>(1)?,
                    "message": row.get::<_, String>(2)?,
                    "detail": normalize_diagnostic_detail(connection, &row.get::<_, String>(3)?),
                }))
            })
            .expect("query should succeed");
        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn normalize_diagnostic_detail(connection: &Connection, detail: &str) -> Value {
        let Ok(mut parsed) = serde_json::from_str::<Value>(detail) else {
            return Value::String(detail.to_string());
        };
        let Some(matches) = parsed.get_mut("matches").and_then(Value::as_array_mut) else {
            return parsed;
        };

        let mut normalized = matches
            .iter()
            .filter_map(Value::as_str)
            .map(|document_id| {
                connection
                    .query_row(
                        "SELECT path FROM documents WHERE id = ?1",
                        [document_id],
                        |row| row.get::<_, String>(0),
                    )
                    .unwrap_or_else(|_| document_id.to_string())
            })
            .collect::<Vec<_>>();
        normalized.sort();
        *matches = normalized.into_iter().map(Value::String).collect();

        parsed
    }

    fn property_signature_rows(connection: &Connection) -> Vec<Value> {
        let mut statement = connection
            .prepare(
                "
                SELECT documents.path, properties.raw_yaml, properties.canonical_json
                FROM properties
                JOIN documents ON documents.id = properties.document_id
                ORDER BY documents.path
                ",
            )
            .expect("statement should prepare");
        let rows = statement
            .query_map([], |row| {
                Ok(json!({
                    "document_path": row.get::<_, String>(0)?,
                    "raw_yaml": row.get::<_, String>(1)?,
                    "canonical_json": row.get::<_, String>(2)?,
                }))
            })
            .expect("query should succeed");
        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn property_value_signature_rows(connection: &Connection) -> Vec<Value> {
        let mut statement = connection
            .prepare(
                "
                SELECT
                    documents.path,
                    property_values.key,
                    property_values.value_text,
                    property_values.value_number,
                    property_values.value_bool,
                    property_values.value_date,
                    property_values.value_type
                FROM property_values
                JOIN documents ON documents.id = property_values.document_id
                ORDER BY documents.path, property_values.key
                ",
            )
            .expect("statement should prepare");
        let rows = statement
            .query_map([], |row| {
                Ok(json!({
                    "document_path": row.get::<_, String>(0)?,
                    "key": row.get::<_, String>(1)?,
                    "value_text": row.get::<_, Option<String>>(2)?,
                    "value_number": row.get::<_, Option<f64>>(3)?,
                    "value_bool": row.get::<_, Option<i64>>(4)?,
                    "value_date": row.get::<_, Option<String>>(5)?,
                    "value_type": row.get::<_, String>(6)?,
                }))
            })
            .expect("query should succeed");
        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn property_list_item_signature_rows(connection: &Connection) -> Vec<Value> {
        let mut statement = connection
            .prepare(
                "
                SELECT documents.path, property_list_items.key, property_list_items.item_index, property_list_items.value_text
                FROM property_list_items
                JOIN documents ON documents.id = property_list_items.document_id
                ORDER BY documents.path, property_list_items.key, property_list_items.item_index
                ",
            )
            .expect("statement should prepare");
        let rows = statement
            .query_map([], |row| {
                Ok(json!({
                    "document_path": row.get::<_, String>(0)?,
                    "key": row.get::<_, String>(1)?,
                    "item_index": row.get::<_, i64>(2)?,
                    "value_text": row.get::<_, String>(3)?,
                }))
            })
            .expect("query should succeed");
        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn property_catalog_signature_rows(connection: &Connection) -> Vec<Value> {
        let mut statement = connection
            .prepare(
                "
                SELECT key, observed_type, usage_count, namespace
                FROM property_catalog
                ORDER BY key, observed_type, namespace
                ",
            )
            .expect("statement should prepare");
        let rows = statement
            .query_map([], |row| {
                Ok(json!({
                    "key": row.get::<_, String>(0)?,
                    "observed_type": row.get::<_, String>(1)?,
                    "usage_count": row.get::<_, i64>(2)?,
                    "namespace": row.get::<_, String>(3)?,
                }))
            })
            .expect("query should succeed");
        rows.map(|row| row.expect("row should deserialize"))
            .collect()
    }

    fn blob_to_hex(bytes: &[u8]) -> String {
        let mut hex = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            use std::fmt::Write as _;
            write!(&mut hex, "{byte:02x}").expect("writing to string should succeed");
        }
        hex
    }

    fn copy_fixture_vault(name: &str, destination: &Path) {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/vaults")
            .join(name);

        copy_dir_recursive(&source, destination);
        fs::create_dir_all(destination.join(".vulcan")).expect(".vulcan dir should be created");
    }

    fn write_attachment_extraction_config(vault_root: &Path) {
        fs::create_dir_all(vault_root.join(".vulcan")).expect("config dir should exist");
        fs::write(
            vault_root.join(".vulcan/config.local.toml"),
            "[extraction]\ncommand = \"sh\"\nargs = [\"-c\", \"cat \\\"$1.txt\\\"\", \"sh\", \"{path}\"]\nextensions = [\"pdf\", \"png\"]\nmax_output_bytes = 4096\n",
        )
        .expect("config should write");
    }

    fn write_attachment_sidecar(vault_root: &Path, relative_path: &str, contents: &str) {
        let path = vault_root.join(relative_path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("sidecar parent should exist");
        }
        fs::write(path, contents).expect("sidecar should write");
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

    fn silverbullet_vault(temp_dir: &TempDir) -> VaultPaths {
        let vault_root = temp_dir.path().join("vault");
        let write = |path: &str, contents: &str| {
            let path = vault_root.join(path);
            fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            fs::write(path, contents).expect("file");
        };
        write(
            ".vulcan/config.toml",
            "[silverbullet]\nspaces = [\"Space\"]\n",
        );
        write("Space/Notes.md", "# Notes\n\nTop $top\n");
        write("Space/docs/api/Notes.md", "# API notes\n");
        write(
            "Space/docs/api/Auth.md",
            "[[Notes]] [[notes]] [[Notes@L2C1]] [[Notes#Notes]] [[$top]] [[$gone]] \
             [[Outside]] [[^Library/Std]] [[x@y]]\n",
        );
        write("Outside.md", "[[Notes]] [[Notes@L2C1]]\n");
        VaultPaths::new(&vault_root)
    }

    fn diagnostic_details(connection: &Connection, kind: &str) -> Vec<(String, Value)> {
        let mut statement = connection
            .prepare(
                "SELECT d.message, d.detail FROM diagnostics d
                 JOIN documents s ON s.id = d.document_id
                 WHERE d.kind = ?1 ORDER BY s.path, d.message",
            )
            .expect("statement should prepare");
        statement
            .query_map([kind], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .expect("query should succeed")
            .map(|row| {
                let (message, detail) = row.expect("row");
                (message, serde_json::from_str(&detail).expect("detail json"))
            })
            .collect()
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn silverbullet_space_folders_resolve_with_silverbullet_rules() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let paths = silverbullet_vault(&temp_dir);
        scan_vault(&paths, ScanMode::Full).expect("full scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let connection = database.connection();
        let auth = "Space/docs/api/Auth.md";
        let root = "Space/Notes.md";
        let near = "Space/docs/api/Notes.md";
        let link = |source: &str, raw: &str, target: Option<&str>| {
            (
                source.to_string(),
                raw.to_string(),
                target.map(str::to_string),
            )
        };
        assert_eq!(
            resolved_links(connection),
            [
                link("Outside.md", "[[Notes]]", Some(root)),
                link("Outside.md", "[[Notes@L2C1]]", None),
                link(auth, "[[Notes]]", Some(root)),
                link(auth, "[[notes]]", Some(near)),
                link(auth, "[[Notes@L2C1]]", Some(root)),
                link(auth, "[[Notes#Notes]]", Some(root)),
                link(auth, "[[$top]]", Some(root)),
                link(auth, "[[$gone]]", None),
                link(auth, "[[Outside]]", None),
                link(auth, "[[^Library/Std]]", None),
                link(auth, "[[x@y]]", None),
            ]
        );

        let refs = {
            let mut statement = connection
                .prepare(
                    "SELECT r.reference, r.path, r.meta, r.detail_kind, r.detail,
                         r.resolved_path, r.ambiguous
                     FROM silverbullet_refs r JOIN links l ON l.id = r.link_id
                     ORDER BY l.byte_offset",
                )
                .expect("statement should prepare");
            statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, bool>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, bool>(6)?,
                    ))
                })
                .expect("query should succeed")
                .map(|row| row.expect("row"))
                .collect::<Vec<_>>()
        };
        assert_eq!(refs.len(), 9, "{refs:?}");
        let some = |value: &str| Some(value.to_string());
        assert_eq!(
            refs[2],
            (
                "Notes@L2C1".to_string(),
                some("Notes.md"),
                false,
                some("line-column"),
                some("2:1"),
                some("Notes.md"),
                false
            )
        );
        assert_eq!(refs[1].5, some("docs/api/Notes.md"));
        assert!(refs[1].6, "case variant is ambiguous");
        assert_eq!(
            (refs[4].3.clone(), refs[4].4.clone()),
            (some("anchor"), some("top"))
        );
        assert!(refs[7].2, "caret link is a meta link");
        assert_eq!(refs[8].1, None, "SilverBullet reads [[x@y]] as text");

        let targets = {
            let mut statement = connection
                .prepare(
                    "SELECT d.path, t.kind, t.name, t.line FROM silverbullet_targets t
                     JOIN documents d ON d.id = t.document_id ORDER BY d.path, t.byte_offset",
                )
                .expect("statement should prepare");
            statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                })
                .expect("query should succeed")
                .map(|row| row.expect("row"))
                .collect::<Vec<_>>()
        };
        let target = |path: &str, kind: &str, name: &str, line| {
            (path.to_string(), kind.to_string(), name.to_string(), line)
        };
        assert_eq!(
            targets,
            [
                target(root, "header", "Notes", 1),
                target(root, "anchor", "top", 3),
                target(near, "header", "API notes", 1),
            ]
        );

        let unresolved = diagnostic_details(connection, "unresolved_link")
            .into_iter()
            .map(|(message, detail)| (message, detail["reason"].as_str().map(str::to_string)))
            .collect::<Vec<_>>();
        assert_eq!(
            unresolved,
            [
                (
                    "Unresolved link target: Notes@L2C1".to_string(),
                    some("unresolved")
                ),
                (
                    format!("Ambiguous link target: notes (SilverBullet follows {near})"),
                    some("ambiguous")
                ),
                (
                    "No `$gone` anchor in the SilverBullet space".to_string(),
                    some("unresolved")
                ),
                (
                    "Unresolved link target: Outside".to_string(),
                    some("unresolved")
                ),
            ]
        );
        let disagreements = diagnostic_details(connection, "silverbullet_link")
            .into_iter()
            .map(|(_, detail)| {
                (
                    detail["raw_text"].as_str().unwrap_or_default().to_string(),
                    detail["reason"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect::<BTreeSet<_>>();
        let disagreement = |raw: &str, kind: &str| (raw.to_string(), kind.to_string());
        assert_eq!(
            disagreements,
            BTreeSet::from([
                disagreement("[[Notes]]", "different-target"),
                disagreement("[[notes]]", "silverbullet-ambiguous"),
                disagreement("[[Notes@L2C1]]", "silverbullet-only"),
                disagreement("[[Notes#Notes]]", "different-target"),
                disagreement("[[$top]]", "silverbullet-only"),
                disagreement("[[Outside]]", "obsidian-only"),
                disagreement("[[x@y]]", "silverbullet-text"),
            ])
        );
        drop(database);

        // An incremental scan with no changes keeps everything.
        scan_vault(&paths, ScanMode::Incremental).expect("incremental scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        assert_eq!(
            diagnostic_count_by_kind(database.connection(), "silverbullet_link"),
            7
        );
        drop(database);

        // Switching the mode off returns the notes to Obsidian semantics.
        fs::write(paths.config_file(), "").expect("config");
        scan_vault(&paths, ScanMode::Incremental).expect("incremental scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let connection = database.connection();
        for table in ["silverbullet_refs", "silverbullet_targets"] {
            let count: i64 = connection
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .expect("count");
            assert_eq!(count, 0, "{table}");
        }
        assert_eq!(diagnostic_count_by_kind(connection, "silverbullet_link"), 0);
        let links = resolved_links(connection);
        assert!(
            links.contains(&link(auth, "[[Notes]]", Some(near))),
            "{links:?}"
        );
        assert!(links.contains(&link(auth, "[[Notes@L2C1]]", None)));
        // Obsidian reads `$top]] [[$` as math, so the two anchor links merge.
        assert!(
            !links.iter().any(|(_, raw, _)| raw == "[[$top]]"),
            "{links:?}"
        );
    }

    #[test]
    fn silverbullet_scans_index_constructs_and_skip_directive_links() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let root = temp_dir.path();
        fs::create_dir_all(root.join(".vulcan")).expect("dir");
        fs::create_dir_all(root.join("Space")).expect("dir");
        fs::write(
            root.join(".vulcan/config.toml"),
            "[silverbullet]\nspaces = [\"Space\"]\n",
        )
        .expect("config");
        let page = "${total = 3} ${query[[from index.tag \"x\"]]} [[Real]]\n\n\
             <!--#lua query[[from index.tag \"task\"]] -->\n* [[Baked]]\n<!--/lua-->\n\n\
             Ask @pete -- @ada\n";
        fs::write(root.join("Space/Page.md"), page).expect("page");
        fs::write(root.join("Outside.md"), page).expect("outside");
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).expect("scan");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let connection = database.connection();
        let rows = |sql: &str| {
            let mut statement = connection.prepare(sql).expect("statement");
            statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                })
                .expect("query")
                .map(|row| row.expect("row"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            rows(
                "SELECT t.kind, t.name, t.host FROM silverbullet_targets t
                 WHERE t.kind IN ('baked', 'variable', 'mention') ORDER BY t.byte_offset"
            ),
            [
                ("variable".to_string(), "total".to_string(), None),
                (
                    "baked".to_string(),
                    "query[[from index.tag \"task\"]]".to_string(),
                    None
                ),
                ("mention".to_string(), "pete".to_string(), None),
                (
                    "mention".to_string(),
                    "ada".to_string(),
                    Some("signature".to_string())
                ),
            ]
        );
        // The space page keeps no link from inside `${…}`; the baked body
        // is indexed as ordinary Markdown.
        assert_eq!(
            rows(
                "SELECT s.path, l.raw_text, NULL FROM links l
                 JOIN documents s ON s.id = l.source_document_id
                 WHERE s.path = 'Space/Page.md' ORDER BY l.byte_offset"
            )
            .into_iter()
            .map(|(_, raw, _)| raw)
            .collect::<Vec<_>>(),
            ["[[Real]]", "[[Baked]]"]
        );
    }

    #[test]
    fn silverbullet_full_and_incremental_scans_agree() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let paths = silverbullet_vault(&temp_dir);
        fs::write(paths.config_file(), "").expect("config");
        scan_vault(&paths, ScanMode::Full).expect("full scan should succeed");
        fs::write(
            paths.config_file(),
            "[silverbullet]\nspaces = [\"Space\"]\n",
        )
        .expect("config");
        scan_vault(&paths, ScanMode::Incremental).expect("incremental scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let incremental = (
            resolved_links(database.connection()),
            diagnostic_details(database.connection(), "silverbullet_link").len(),
        );
        drop(database);
        scan_vault(&paths, ScanMode::Full).expect("full scan should succeed");
        let database = CacheDatabase::open(&paths).expect("database should open");
        let full = (
            resolved_links(database.connection()),
            diagnostic_details(database.connection(), "silverbullet_link").len(),
        );
        assert_eq!(incremental, full);
        assert_eq!(full.1, 7);
    }
}
