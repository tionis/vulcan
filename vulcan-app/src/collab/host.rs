//! `CollabHost`: one open note's document, its connections, its flushes and
//! the outside writes it merges, as a synchronous state machine (design §6,
//! §8, §10). It is driven by [`CollabHost::join`], [`CollabHost::on_frame`],
//! [`CollabHost::disconnect`], [`CollabHost::on_file_event`],
//! [`CollabHost::tick`] and [`CollabHost::on_flush_done`], and answers with
//! [`Output`]s: frames to send, connections to close, and flushes to run.
//! Tests drive it with a fake clock and a fake file; the daemon drives it
//! from one actor thread per document.
//!
//! The flush is two-phase. [`Output::Flush`] hands out a [`FlushJob`] that
//! writes through the note-write workflow wherever the driver runs it, and
//! outside-write detection stays paused until its outcome comes back to
//! [`CollabHost::on_flush_done`], which moves the base to what was written
//! before detection resumes: the host never mistakes its own write for
//! someone else's (review A1).
//!
//! With a [`CollabStore`] the host keeps the epoch's update log
//! ([`super::log`]): every applied update, merge and flush step is a record,
//! and an editor's update is acknowledged or broadcast to the others only
//! after its record is synced (design §6.6).

use super::awareness::{self, Entry, Presence};
use super::doc::{denormalize, file_hash, normalize, CollabDoc, FileStyle, NotCoeditable};
use super::log::{
    Base, CollabLog, CollabStore, EpochState, LogHeader, Record, Snapshot, Unflushed,
    FORMAT_VERSION,
};
use super::protocol::{self, CloseReason, Holder, Incoming, Mode, Settled, VulcanMessage};
use super::renames::RenameProbe;
use super::validate::{self, Admission, Refusal};
use super::CollabSettings;
use crate::integrations::live::{now_unix_ms, LiveText};
use crate::state_lock::StateLock;
use crate::AppError;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use yrs::updates::decoder::Decode;
use yrs::{StateVector, Update};

/// A connection's id, chosen by the driver.
pub type ConnId = u64;

/// Who a connection (or a contribution) acts for.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Principal {
    /// Stable identity: `human:<name>` for a person, `grant:<name>` for a
    /// bearer grant.
    pub key: String,
    /// The name presence shows.
    pub name: String,
    /// The permission profile bounding the caller (already capped by the
    /// listener's ceiling), re-resolved from configuration on every check.
    pub profile: Option<String>,
    /// The MCP grant the caller came through, for attribution.
    pub grant: Option<String>,
}

/// What a principal may do with the note now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Signed out, expired, or the profile no longer exists.
    Gone,
    /// May not read the note (the same answer as a missing note).
    None,
    Read,
    Write,
}

/// Decides authority, re-resolving profiles from configuration each time.
pub trait CollabAuthority: Send {
    /// What `principal` may do with `path` while it holds `text` (the live
    /// document's text, so rules that read tags see the live frontmatter).
    fn access(&self, principal: &Principal, path: &str, text: &str) -> Access;
    /// Whether `principal`'s rules read the note's content, so every change
    /// must be rechecked before it is broadcast.
    fn depends_on_content(&self, principal: &Principal) -> bool;
}

/// A file's size and modification time, for change detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStat {
    pub len: u64,
    pub modified: Option<SystemTime>,
}

/// One flush, as the note-write workflow receives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlushRequest {
    pub path: String,
    /// The text to write (denormalized); `None` to commit what an earlier
    /// flush wrote without writing again.
    pub text: Option<String>,
    /// The hash the file must still have.
    pub expected_hash: String,
    /// The profile the write runs under: the most recent contributor who
    /// may still write the note (design §8.2).
    pub principal: Principal,
    /// Everyone who contributed since the last completed flush, most recent
    /// first, for attribution.
    pub contributors: Vec<Principal>,
    /// Whether this flush commits (last leave) or not (intermediate).
    pub commit: bool,
}

/// The note on disk, as the host sees and writes it.
pub trait NoteFile: Send + Sync {
    /// The file's size and mtime; `None` when it is gone.
    ///
    /// # Errors
    ///
    /// I/O errors other than a missing file.
    fn stat(&self) -> std::io::Result<Option<FileStat>>;
    /// The file's bytes; `None` when it is gone.
    ///
    /// # Errors
    ///
    /// I/O errors other than a missing file.
    fn read(&self) -> std::io::Result<Option<Vec<u8>>>;
    /// Writes `request.text` through the note-write workflow, only while the
    /// file hashes to `request.expected_hash`. Returns what the file holds
    /// now, which mdbase rules may have extended. This is the commit point.
    ///
    /// # Errors
    ///
    /// `stale_content` (or mdbase's `concurrent_modification`) when the file
    /// changed; anything else refuses the flush.
    fn write(&self, request: &FlushRequest) -> Result<String, AppError>;
    /// After a write (or for a commit-only request): refresh the cache,
    /// record attribution, and commit per policy. Best effort; returns an
    /// error to report, never undoing the write.
    fn after_write(&self, request: &FlushRequest) -> Option<String>;
}

/// Why a flush did not write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlushError {
    /// The file changed since the base: merge the outside write and retry.
    Stale(String),
    /// Permission, validation, a hook's veto, or I/O before the write.
    Refused(String),
}

/// Whether a write error means the file moved under the flush.
#[must_use]
pub fn is_stale(error: &AppError) -> bool {
    matches!(
        error.code(),
        Some("stale_content" | "concurrent_modification")
    )
}

/// A flush to run off the host, then hand back to
/// [`CollabHost::on_flush_done`].
pub struct FlushJob {
    file: Arc<dyn NoteFile>,
    request: FlushRequest,
}

impl std::fmt::Debug for FlushJob {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FlushJob")
            .field("request", &self.request)
            .finish_non_exhaustive()
    }
}

/// How a flush went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlushOutcome {
    /// What the file holds after the write; `None` for a commit-only flush.
    pub result: Result<Option<String>, FlushError>,
    /// A failed refresh or commit after the write, reported but not a
    /// failed flush (review A2).
    pub after_error: Option<String>,
}

impl FlushJob {
    #[must_use]
    pub fn request(&self) -> &FlushRequest {
        &self.request
    }

    /// Runs the write and the best-effort steps after it.
    #[must_use]
    pub fn run(self) -> FlushOutcome {
        let result = match &self.request.text {
            None => Ok(None),
            Some(_) => match self.file.write(&self.request) {
                Ok(written) => Ok(Some(written)),
                Err(error) if is_stale(&error) => Err(FlushError::Stale(error.to_string())),
                Err(error) => Err(FlushError::Refused(error.to_string())),
            },
        };
        let after_error = if result.is_ok() {
            self.file.after_write(&self.request)
        } else {
            None
        };
        FlushOutcome {
            result,
            after_error,
        }
    }
}

/// What the host asks its driver to do.
#[derive(Debug)]
pub enum Output {
    Send {
        to: ConnId,
        frame: Vec<u8>,
    },
    /// Close the connection (after sending what was queued for it).
    Close {
        to: ConnId,
        reason: CloseReason,
    },
    Flush(FlushJob),
}

/// Why a join was refused before the upgrade.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinError {
    /// 404: the note is missing or outside the caller's read paths.
    NotFound,
    /// 503: a connection limit.
    Busy,
}

/// A token bucket: `rate` per second, holding `burst` seconds' worth.
#[derive(Debug, Clone)]
struct Bucket {
    rate: f64,
    capacity: f64,
    tokens: f64,
    at: Instant,
}

impl Bucket {
    fn new(rate: f64, burst: Duration, now: Instant) -> Self {
        let capacity = rate * burst.as_secs_f64().max(1.0 / rate.max(1.0));
        Self {
            rate,
            capacity,
            tokens: capacity,
            at: now,
        }
    }

    /// Takes `amount`; `false` when the bucket ran dry.
    fn take(&mut self, amount: f64, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.at).as_secs_f64();
        self.tokens = (self.tokens + elapsed * self.rate).min(self.capacity);
        self.at = now;
        if self.tokens < amount {
            return false;
        }
        self.tokens -= amount;
        true
    }
}

struct Connection {
    principal: Principal,
    mode: Mode,
    settled: Settled,
    reason: Option<String>,
    bound: Vec<u64>,
    content_dependent: bool,
    last_seen: Instant,
    last_ping: Instant,
    ack_due: bool,
    last_ack: Option<Instant>,
    updates: Bucket,
    bytes: Bucket,
    awareness: Bucket,
    /// For a `stale` connection: whether its epoch's text reached the file.
    flushed: Option<bool>,
}

enum FlushState {
    Idle,
    InFlight {
        /// The normalized text handed to the write (`T`).
        snapshot: String,
        /// The last contribution the snapshot holds.
        seq: u64,
        commit: bool,
        writer: Principal,
    },
}

/// What the host needs to start.
pub struct HostParams {
    /// The note's resolved (indexed) path.
    pub path: String,
    /// The file's bytes now.
    pub bytes: Vec<u8>,
    pub file: Arc<dyn NoteFile>,
    pub authority: Box<dyn CollabAuthority>,
    pub settings: CollabSettings,
    pub now: Instant,
    /// Where the epoch's update log lives; `None` hosts without one (tests
    /// of the host alone).
    pub store: Option<CollabStore>,
}

/// Why a document could not be opened.
#[derive(Debug)]
pub enum OpenError {
    NotCoeditable(NotCoeditable),
    /// The update log or the index could not be written.
    Store(AppError),
}

impl From<NotCoeditable> for OpenError {
    fn from(error: NotCoeditable) -> Self {
        Self::NotCoeditable(error)
    }
}

impl From<AppError> for OpenError {
    fn from(error: AppError) -> Self {
        Self::Store(error)
    }
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotCoeditable(error) => write!(formatter, "{error}"),
            Self::Store(error) => write!(formatter, "{error}"),
        }
    }
}

/// A document and what it carries besides its text, seeded or replayed
/// from a log.
pub(super) struct Restored {
    pub doc: CollabDoc,
    pub base: Base,
    pub style: FileStyle,
    /// Contributors since the last completed flush, oldest first.
    pub contributions: Vec<Principal>,
    pub owners: HashMap<u64, String>,
    /// Every server client id of the epoch, this run's included.
    pub runs: Vec<u64>,
    pub uncommitted: bool,
    pub last_writer: Option<Principal>,
}

/// One open note's co-editing state.
#[allow(clippy::struct_excessive_bools)] // independent flags, not states
pub struct CollabHost {
    path: String,
    settings: CollabSettings,
    file: Arc<dyn NoteFile>,
    authority: Box<dyn CollabAuthority>,
    live: LiveText<CollabDoc>,
    style: FileStyle,
    base_hash: String,
    encoded_estimate: usize,
    connections: BTreeMap<ConnId, Connection>,
    /// Client id → the principal who first used it this epoch.
    owners: HashMap<u64, String>,
    reserved: Vec<u64>,
    presence: Presence,
    /// Contributions since the last completed flush, oldest first.
    contributions: Vec<(u64, Principal)>,
    seq: u64,
    last_change: Option<Instant>,
    first_unflushed: Option<Instant>,
    edit_left_at: Option<Instant>,
    flush: FlushState,
    stale_attempts: u32,
    /// Flushes refused since a requester started waiting for one.
    refused_awaited: u32,
    retry_at: Option<Instant>,
    retry_now: bool,
    refused: Option<String>,
    uncommitted: bool,
    /// Who the last completed flush wrote as, for the commit-bearing flush
    /// when nothing changed since.
    last_writer: Option<Principal>,
    last_stat: Option<FileStat>,
    last_stat_at: Instant,
    last_hash_at: Instant,
    last_recheck: Instant,
    /// Why the document stopped flushing (`orphaned`, `not_coeditable`).
    blocked: Option<&'static str>,
    /// The last status sent: saved, error.
    status: (bool, Option<String>),
    flushed_at: Option<u64>,
    store: Option<CollabStore>,
    log: Option<CollabLog>,
    /// A failed log's lock, still held so no other process recovers it.
    failed_lock: Option<StateLock>,
    /// The log could not be written: editors became readers.
    log_failed: bool,
    /// Broadcasts (and the connection they skip) waiting for their record
    /// to be synced.
    held: Vec<(Option<ConnId>, Vec<u8>)>,
    /// Connections whose acknowledgment waits for the sync.
    ack_held: Vec<ConnId>,
    /// What acknowledgments may cover: the state when the log last synced.
    synced: StateVector,
    last_sync: Instant,
    runs: Vec<u64>,
    /// When the last connection left (or the host started without one).
    idle_since: Option<Instant>,
    /// Since when a refused flush or a block keeps the document unflushed.
    unflushed_since: Option<Instant>,
    /// The encoded document reached its cap: flush, then move everyone to a
    /// fresh epoch (design §6.4).
    rolling: bool,
    /// The document is being given up (shutdown, a stop or delete request):
    /// it flushes and commits at once and may park without waiting.
    winding_down: bool,
    /// A move or hold waits for the flush it asked for with
    /// [`CollabHost::flush_now`].
    flush_awaited: bool,
    /// A move is under way: no outside-write detection and no flushes until
    /// [`CollabHost::rekey`] or [`CollabHost::resume`].
    paused: bool,
    /// Since when the file is gone: no flushes while the service looks for
    /// the note it was renamed to, and an orphan after the rename grace
    /// (design §9.4).
    missing_since: Option<Instant>,
}

/// How a document parked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parked {
    /// The epoch that is parked now: a fresh one after a rollover.
    pub epoch: String,
    pub rolled_over: bool,
}

impl std::fmt::Debug for CollabHost {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CollabHost")
            .field("path", &self.path)
            .field("epoch", &self.live.document().epoch())
            .field("connections", &self.connections.len())
            .finish_non_exhaustive()
    }
}

impl CollabHost {
    /// Seeds a new epoch from the file's bytes, and starts its log when
    /// there is a store.
    ///
    /// # Errors
    ///
    /// When the file is not UTF-8 or larger than the text cap, or the log
    /// cannot be written.
    pub fn new(params: HostParams) -> Result<Self, OpenError> {
        let normalized = normalize(&params.bytes)?;
        let max = params.settings.max_note_bytes;
        if normalized.text.len() > max {
            return Err(NotCoeditable::TooLarge {
                bytes: normalized.text.len(),
                max,
            }
            .into());
        }
        let doc = CollabDoc::seed(&normalized.text);
        let runs = vec![doc.run_client()];
        let restored = Restored {
            doc,
            base: Base {
                hash: file_hash(&params.bytes),
                text: normalized.text,
            },
            style: normalized.style,
            contributions: Vec::new(),
            owners: HashMap::new(),
            runs,
            uncommitted: false,
            last_writer: None,
        };
        let log = match &params.store {
            Some(store) => Some(start_log(store, &params.path, &restored)?),
            None => None,
        };
        Ok(Self::assemble(params, restored, log))
    }

    /// The host of a seeded or replayed document. `params.bytes` is unused.
    pub(super) fn assemble(params: HostParams, restored: Restored, log: Option<CollabLog>) -> Self {
        let Restored {
            doc,
            base,
            style,
            contributions,
            owners,
            runs,
            uncommitted,
            last_writer,
        } = restored;
        let mut reserved = vec![doc.seed_client()];
        reserved.extend(runs.iter().copied());
        let encoded_estimate = doc.encode_state().len();
        let synced = doc.state_vector();
        let stat = params.file.stat().ok().flatten();
        let now = params.now;
        let contributions: Vec<(u64, Principal)> = (1_u64..).zip(contributions).collect();
        Self {
            path: params.path,
            settings: params.settings,
            file: params.file,
            authority: params.authority,
            live: LiveText::with_base(Box::new(doc), base.text),
            style,
            base_hash: base.hash,
            encoded_estimate,
            connections: BTreeMap::new(),
            owners,
            reserved,
            presence: Presence::default(),
            seq: contributions.len() as u64,
            contributions,
            last_change: None,
            first_unflushed: None,
            edit_left_at: None,
            flush: FlushState::Idle,
            stale_attempts: 0,
            refused_awaited: 0,
            retry_at: None,
            retry_now: false,
            refused: None,
            uncommitted,
            last_writer,
            last_stat: stat,
            last_stat_at: now,
            last_hash_at: now,
            last_recheck: now,
            blocked: None,
            status: (true, None),
            flushed_at: None,
            store: params.store,
            log,
            failed_lock: None,
            log_failed: false,
            held: Vec::new(),
            ack_held: Vec::new(),
            synced,
            last_sync: now,
            runs,
            idle_since: Some(now),
            unflushed_since: None,
            rolling: false,
            winding_down: false,
            flush_awaited: false,
            paused: false,
            missing_since: None,
        }
    }

    /// A replayed document goes live without connections (design §6.6
    /// steps 3–4): an outside write since the base is merged at once, and
    /// the document flushes and commits as after a last leave.
    pub fn recovered(&mut self, now: Instant) -> Vec<Output> {
        self.edit_left_at = Some(now);
        self.on_file_event(now)
    }

    /// Gives the document up (design §6.7, §7, §9.4): closes every
    /// connection with `reason` and flushes and commits at once, without
    /// the last-leave grace. Once [`Self::settled`], it may park at once.
    pub fn wind_down(&mut self, reason: CloseReason, retry: bool, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        let ids: Vec<ConnId> = self.connections.keys().copied().collect();
        for conn in ids {
            self.close(conn, reason, retry, now, &mut out);
        }
        self.winding_down = true;
        self.edit_left_at = Some(now);
        self.refused_awaited = 0;
        self.retry_refused();
        self.schedule_flush(now, &mut out);
        self.sync_log(now, true, &mut out);
        self.finish(now, &mut out);
        out
    }

    /// Whether the file holds the document's text and nothing waits to be
    /// written or committed.
    #[must_use]
    pub fn settled(&self) -> bool {
        !self.is_dirty() && !self.flush_in_flight() && !self.uncommitted
    }

    /// Whether the document is winding down.
    #[must_use]
    pub fn winding_down(&self) -> bool {
        self.winding_down
    }

    /// Flushes now if there is anything to write (a move asked, design
    /// §9.4), without waiting for the quiet period.
    pub fn flush_now(&mut self, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        self.flush_awaited = true;
        self.refused_awaited = 0;
        if self.is_dirty() {
            self.retry_now = true;
            self.retry_refused();
        }
        self.schedule_flush(now, &mut out);
        self.sync_log(now, false, &mut out);
        self.finish(now, &mut out);
        out
    }

    /// Stops outside-write detection and flushes while a move runs.
    pub fn pause(&mut self) {
        self.paused = true;
        self.flush_awaited = false;
    }

    /// The move or hold that asked for [`Self::flush_now`] stopped waiting
    /// for the flush: a refused one is retried a minute apart again.
    pub fn release_flush(&mut self) {
        self.flush_awaited = false;
    }

    /// Resumes after [`Self::pause`] at the same path (the move failed or
    /// never came): the file is looked at once.
    pub fn resume(&mut self, now: Instant) -> Vec<Output> {
        self.paused = false;
        self.flush_awaited = false;
        self.on_file_event(now)
    }

    /// The note moved to `path` (design §9.4): the document follows it,
    /// the index entry moves, every connection is rechecked for the new
    /// path (one that may not read it is closed as if the note were gone,
    /// so the new path never reaches it) and told the new path, and
    /// detection resumes, taking the move's own rewrite of links inside the
    /// note as an outside write.
    ///
    /// # Errors
    ///
    /// When the index cannot be written; the host stays at its old path.
    pub fn rekey(
        &mut self,
        path: &str,
        file: Arc<dyn NoteFile>,
        now: Instant,
    ) -> Result<Vec<Output>, AppError> {
        if let Some(store) = &self.store {
            let old = self.path.clone();
            store.update_index(|index| {
                index.rekey(&old, path, now_unix_ms());
            })?;
        }
        self.path = path.to_string();
        self.file = file;
        self.last_stat = None;
        self.missing_since = None;
        let mut out = Vec::new();
        let ids: Vec<ConnId> = self.connections.keys().copied().collect();
        for conn in ids {
            let access =
                self.authority
                    .access(&self.connections[&conn].principal, path, self.text());
            let mode = match (access, self.read_only()) {
                (Access::Gone | Access::None, _) => {
                    self.close(conn, CloseReason::Deleted, false, now, &mut out);
                    continue;
                }
                (Access::Write, None) => Mode::Edit,
                _ => Mode::Read,
            };
            let reason = self.read_only().map(str::to_string);
            let connection = self.connections.get_mut(&conn).expect("listed above");
            connection.mode = mode;
            connection.reason = reason;
            let connection = &self.connections[&conn];
            out.push(Output::Send {
                to: conn,
                frame: self.hello(connection),
            });
        }
        if self.edit_connections() == 0 {
            self.edit_left_at.get_or_insert(now);
        }
        self.paused = false;
        self.detect(now, true, &mut out);
        self.schedule_flush(now, &mut out);
        self.sync_log(now, false, &mut out);
        self.finish(now, &mut out);
        Ok(out)
    }

    /// What the note the file was renamed to outside Vulcan must hold while
    /// the file is gone and the rename grace runs (design §9.4): the base's
    /// hash and size. `None` otherwise, for an empty base (any empty note
    /// would match it), and for a base whose file did not round-trip through
    /// normalization (its size is not known).
    #[must_use]
    pub fn rename_probe(&self) -> Option<RenameProbe> {
        self.missing_since?;
        if self.blocked.is_some() || self.paused || self.base().is_empty() {
            return None;
        }
        let bytes = denormalize(self.base(), self.style);
        (file_hash(bytes.as_bytes()) == self.base_hash).then(|| RenameProbe {
            from: self.path.clone(),
            hash: self.base_hash.clone(),
            len: bytes.len() as u64,
        })
    }

    /// The numbers the document runs by.
    #[must_use]
    pub fn settings(&self) -> &CollabSettings {
        &self.settings
    }

    /// The renamed note cannot be followed (several notes match, or the one
    /// that does is another document's): the document is an orphan at once
    /// rather than guess (design §9.4).
    pub fn give_up_rename(&mut self, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        if self.missing_since.take().is_some() {
            self.block("orphaned", now, &mut out);
            self.finish(now, &mut out);
        }
        out
    }

    /// Who is connected, for presence on `/app/live`: each connection's
    /// principal and mode.
    #[must_use]
    pub fn people(&self) -> Vec<(Principal, Mode)> {
        self.connections
            .values()
            .map(|connection| (connection.principal.clone(), connection.mode))
            .collect()
    }

    /// Whether the document may park now: nobody connected for
    /// `park_after`, everything flushed and committed (design §6.4).
    #[must_use]
    pub fn parkable(&self, now: Instant) -> bool {
        self.connections.is_empty()
            && (self.winding_down
                || self.idle_since.is_some_and(|at| {
                    now.saturating_duration_since(at) >= self.settings.park_after
                }))
            && !self.is_dirty()
            && !self.flush_in_flight()
            && !self.uncommitted
            && !self.rolling
            && self.blocked.is_none()
            && self.missing_since.is_none()
            && self.refused.is_none()
            && self.log.is_some()
    }

    /// Whether a refused flush or a block kept the document unflushed for
    /// longer than `unflushed_retention`: its text is to become a recovery
    /// record ([`Self::discard`]).
    #[must_use]
    pub fn expired(&self, now: Instant) -> bool {
        self.unflushed_since.is_some_and(|at| {
            now.saturating_duration_since(at) >= self.settings.unflushed_retention
        })
    }

    /// Parks the document: compacts its log, releases its lock and marks
    /// the epoch parked in the index. A document whose encoded state
    /// outgrew `rollover_factor` times its text parks as a fresh epoch
    /// seeded from the base, the old one ending with `flushed: true`.
    ///
    /// # Errors
    ///
    /// When the document is not [`Self::parkable`] or the store fails; the
    /// host is handed back unchanged.
    pub fn park(mut self, now: Instant) -> Result<Parked, (Box<Self>, AppError)> {
        if !self.parkable(now) {
            return Err((
                Box::new(self),
                AppError::operation("the document cannot park now"),
            ));
        }
        let store = self.store.clone().expect("a parkable host has a log");
        let epoch = self.epoch();
        let now_ms = now_unix_ms();
        let snapshot = self.snapshot();
        let text_len = self.base().len().max(MIN_ROLLOVER_TEXT);
        if snapshot.state.len() > self.settings.rollover_factor.saturating_mul(text_len) {
            let fresh = CollabDoc::seed(self.base());
            let restored = Restored {
                runs: vec![fresh.run_client()],
                doc: fresh,
                base: snapshot.base.clone(),
                style: self.style,
                contributions: Vec::new(),
                owners: HashMap::new(),
                uncommitted: false,
                last_writer: None,
            };
            let new_epoch = restored.doc.epoch().to_string();
            let result = start_log(&store, &self.path, &restored).and_then(|log| {
                drop(log.close());
                store.update_index(|index| {
                    index.end(&epoch, &self.path, true, now_ms);
                    index.set(&self.path, &new_epoch, EpochState::Parked, now_ms);
                })
            });
            if let Err(error) = result {
                return Err((Box::new(self), error));
            }
            let log = self.log.take().expect("a parkable host has a log");
            let lock = log.close();
            let _ = store.remove_log(&epoch);
            drop(lock);
            return Ok(Parked {
                epoch: new_epoch,
                rolled_over: true,
            });
        }
        let records = [
            Record::Snapshot(Box::new(snapshot)),
            Record::Run {
                client: self.live.document().run_client(),
            },
        ];
        let compacted = self
            .log
            .as_mut()
            .expect("a parkable host has a log")
            .compact(&records)
            .and_then(|()| {
                store.update_index(|index| {
                    index.set(&self.path, &epoch, EpochState::Parked, now_ms);
                })
            });
        if let Err(error) = compacted {
            return Err((Box::new(self), error));
        }
        drop(self.log.take().map(CollabLog::close));
        Ok(Parked {
            epoch,
            rolled_over: false,
        })
    }

    /// Gives the document up: closes every connection with `reason`, turns
    /// its text into a recovery record (unless it is empty and flushed),
    /// ends the epoch (`flushed` says whether its text reached the file)
    /// and deletes its log (design §6.4, §9.4).
    pub fn discard(
        mut self,
        reason: CloseReason,
        record_reason: &str,
        flushed: bool,
        now: Instant,
    ) -> (
        Vec<Output>,
        Result<Option<super::recovery::RecoveryRecord>, AppError>,
    ) {
        let mut out = Vec::new();
        let ids: Vec<ConnId> = self.connections.keys().copied().collect();
        for conn in ids {
            self.close(conn, reason, false, now, &mut out);
        }
        let Some(store) = self.store.clone() else {
            return (out, Ok(None));
        };
        let mut contributors: Vec<String> = self
            .contributors()
            .into_iter()
            .map(|principal| principal.name)
            .collect();
        if contributors.is_empty() {
            contributors.extend(
                self.last_writer
                    .iter()
                    .map(|principal| principal.name.clone()),
            );
        }
        let record = super::recovery::RecoveryRecord::new(
            &self.path,
            &self.epoch(),
            denormalize(self.text(), self.style),
            contributors,
            record_reason,
        );
        let result = record.save(&store).and_then(|()| {
            let epoch = self.epoch();
            store.update_index(|index| index.end(&epoch, &self.path, flushed, now_unix_ms()))?;
            let lock = self.log.take().map(CollabLog::close);
            let _ = store.remove_log(&epoch);
            drop(lock);
            drop(self.failed_lock.take());
            Ok(Some(record))
        });
        (out, result)
    }

    /// The epoch's log, while it is kept.
    #[must_use]
    pub fn log(&self) -> Option<&CollabLog> {
        self.log.as_ref()
    }

    /// The store the log lives in.
    #[must_use]
    pub fn store(&self) -> Option<&CollabStore> {
        self.store.as_ref()
    }

    /// Why editors cannot edit, if they cannot.
    fn read_only(&self) -> Option<&'static str> {
        self.blocked
            .or_else(|| self.log_failed.then_some("log_failed"))
    }

    /// What a compacted log holds besides this run's record.
    fn snapshot(&self) -> Snapshot {
        let mut owners: Vec<(u64, String)> = self
            .owners
            .iter()
            .map(|(client, owner)| (*client, owner.clone()))
            .collect();
        owners.sort();
        Snapshot {
            state: self.live.document().encode_state(),
            base: Base {
                hash: self.base_hash.clone(),
                text: self.base().to_string(),
            },
            contributors: self
                .contributions
                .iter()
                .map(|(_, principal)| principal.clone())
                .collect(),
            owners,
            runs: self.runs.clone(),
            uncommitted: self.uncommitted,
            last_writer: self.last_writer.clone(),
        }
    }

    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    #[must_use]
    pub fn epoch(&self) -> String {
        self.live.document().epoch().to_string()
    }

    /// The document's normalized text.
    #[must_use]
    pub fn text(&self) -> &str {
        self.live.document().text()
    }

    /// The normalized text the file is known to hold.
    #[must_use]
    pub fn base(&self) -> &str {
        self.live.base()
    }

    #[must_use]
    pub fn document(&self) -> &CollabDoc {
        self.live.document()
    }

    /// Whether the document holds text the file does not.
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.text() != self.base()
    }

    #[must_use]
    pub fn flush_in_flight(&self) -> bool {
        matches!(self.flush, FlushState::InFlight { .. })
    }

    /// The last flush refusal, while it stands.
    #[must_use]
    pub fn refusal(&self) -> Option<&str> {
        self.refused.as_deref()
    }

    /// Why the document stopped flushing, if it did.
    #[must_use]
    pub fn blocked(&self) -> Option<&'static str> {
        self.blocked
    }

    #[must_use]
    pub fn connection_count(&self) -> usize {
        self.connections.len()
    }

    /// A connection's mode, if it is open.
    #[must_use]
    pub fn mode(&self, conn: ConnId) -> Option<Mode> {
        self.connections
            .get(&conn)
            .map(|connection| connection.mode)
    }

    fn edit_connections(&self) -> usize {
        self.connections
            .values()
            .filter(|connection| connection.mode == Mode::Edit)
            .count()
    }

    fn hello(&self, connection: &Connection) -> Vec<u8> {
        protocol::vulcan_frame(&VulcanMessage::Hello {
            epoch: self.epoch(),
            mode: connection.mode,
            reason: connection.reason.clone(),
            holder: None::<Holder>,
            path: self.path.clone(),
            max_bytes: self.settings.max_note_bytes,
            settled: connection.settled,
            flushed: (connection.settled == Settled::Stale)
                .then(|| connection.flushed.unwrap_or(false)),
        })
    }

    /// Admits a connection for `principal` that asked to resume `epoch`.
    ///
    /// # Errors
    ///
    /// [`JoinError::NotFound`] without read access, [`JoinError::Busy`] at
    /// a connection limit.
    pub fn join(
        &mut self,
        conn: ConnId,
        principal: Principal,
        epoch: Option<&str>,
        now: Instant,
    ) -> Result<Vec<Output>, JoinError> {
        let access = self.authority.access(&principal, &self.path, self.text());
        if matches!(access, Access::Gone | Access::None) {
            return Err(JoinError::NotFound);
        }
        let limits = &self.settings;
        let mine = self
            .connections
            .values()
            .filter(|connection| connection.principal.key == principal.key)
            .count();
        if self.connections.len() >= limits.max_connections_per_document
            || mine >= limits.max_connections_per_principal
        {
            return Err(JoinError::Busy);
        }
        let (mode, reason) = match (access, self.read_only()) {
            (_, Some(blocked)) => (Mode::Read, Some(blocked.to_string())),
            (Access::Write, None) => (Mode::Edit, None),
            _ => (Mode::Read, None),
        };
        let settled = protocol::settle(epoch, &self.epoch());
        let flushed = (settled == Settled::Stale).then(|| self.ended_flushed(epoch));
        let content_dependent = self.authority.depends_on_content(&principal);
        let connection = Connection {
            principal,
            mode,
            settled,
            reason,
            bound: Vec::new(),
            content_dependent,
            last_seen: now,
            last_ping: now,
            ack_due: false,
            last_ack: None,
            updates: Bucket::new(limits.updates_per_second, limits.burst, now),
            bytes: Bucket::new(limits.bytes_per_second, limits.burst, now),
            awareness: Bucket::new(limits.awareness_per_second, Duration::from_secs(1), now),
            flushed,
        };
        let mut out = vec![
            Output::Send {
                to: conn,
                frame: self.hello(&connection),
            },
            // Status goes out on change only: a newcomer is told the current one.
            Output::Send {
                to: conn,
                frame: protocol::vulcan_frame(&VulcanMessage::Status {
                    saved: self.status.0,
                    flushed_at: self.flushed_at,
                    error: self.status.1.clone(),
                }),
            },
        ];
        if settled.syncs() {
            // The step 2 the client asks for holds only synced records.
            self.sync_log(now, true, &mut out);
            out.push(Output::Send {
                to: conn,
                frame: protocol::sync_step1(&self.live.document().state_vector()),
            });
            let states = self.presence.all();
            if !states.is_empty() {
                out.push(Output::Send {
                    to: conn,
                    frame: protocol::awareness_frame(&awareness::encode(&states)),
                });
            }
        }
        if mode == Mode::Edit {
            self.edit_left_at = None;
        }
        self.idle_since = None;
        self.connections.insert(conn, connection);
        Ok(out)
    }

    /// The connection went away (its socket closed).
    pub fn disconnect(&mut self, conn: ConnId, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        self.remove(conn, now, &mut out);
        out
    }

    fn remove(&mut self, conn: ConnId, now: Instant, out: &mut Vec<Output>) {
        let Some(connection) = self.connections.remove(&conn) else {
            return;
        };
        let removed = self.presence.remove(&connection.bound);
        if !removed.is_empty() {
            self.broadcast(
                out,
                None,
                &protocol::awareness_frame(&awareness::encode(&removed)),
            );
        }
        if connection.mode == Mode::Edit && self.edit_connections() == 0 {
            self.edit_left_at = Some(now);
        }
        if self.connections.is_empty() {
            self.idle_since = Some(now);
        }
    }

    fn close(
        &mut self,
        conn: ConnId,
        reason: CloseReason,
        retry: bool,
        now: Instant,
        out: &mut Vec<Output>,
    ) {
        if reason != CloseReason::Timeout {
            out.push(Output::Send {
                to: conn,
                frame: protocol::vulcan_frame(&VulcanMessage::Closing { reason, retry }),
            });
        }
        out.push(Output::Close { to: conn, reason });
        self.remove(conn, now, out);
    }

    /// Sends `frame` to every syncing connection but `except`.
    fn broadcast(&self, out: &mut Vec<Output>, except: Option<ConnId>, frame: &[u8]) {
        for (id, connection) in &self.connections {
            if Some(*id) != except && connection.settled.syncs() {
                out.push(Output::Send {
                    to: *id,
                    frame: frame.to_vec(),
                });
            }
        }
    }

    /// A frame arrived on `conn`.
    pub fn on_frame(&mut self, conn: ConnId, frame: &[u8], now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        let max_message = self.settings.max_message_bytes;
        let Some(connection) = self.connections.get_mut(&conn) else {
            return out;
        };
        connection.last_seen = now;
        if frame.len() > max_message {
            self.close(conn, CloseReason::Limit, false, now, &mut out);
            return out;
        }
        #[allow(clippy::cast_precision_loss)]
        let within_rate = connection.bytes.take(frame.len() as f64, now);
        if !within_rate {
            self.close(conn, CloseReason::Limit, true, now, &mut out);
            return out;
        }
        let Ok(incoming) = protocol::decode(frame) else {
            self.close(conn, CloseReason::InvalidUpdate, false, now, &mut out);
            return out;
        };
        let syncs = connection.settled.syncs();
        match incoming {
            Incoming::SyncStep1(vector) if syncs => {
                // Never hand out items a crash could still lose.
                self.sync_log(now, true, &mut out);
                out.push(Output::Send {
                    to: conn,
                    frame: protocol::sync_step2(&self.live.document().diff(&vector)),
                });
            }
            Incoming::SyncStep2(update) | Incoming::Update(update) if syncs => {
                if !connection.updates.take(1.0, now) {
                    self.close(conn, CloseReason::Limit, true, now, &mut out);
                    return out;
                }
                if connection.mode == Mode::Edit {
                    self.apply_update(conn, update, now, &mut out);
                }
            }
            Incoming::Awareness(payload) if syncs => {
                if connection.awareness.take(1.0, now) {
                    self.apply_awareness(conn, payload, now, &mut out);
                }
            }
            Incoming::QueryAwareness if syncs => out.push(Output::Send {
                to: conn,
                frame: protocol::awareness_frame(&awareness::encode(&self.presence.all())),
            }),
            Incoming::Vulcan(VulcanMessage::Ping) => out.push(Output::Send {
                to: conn,
                frame: protocol::vulcan_frame(&VulcanMessage::Pong),
            }),
            _ => {}
        }
        self.sync_log(now, false, &mut out);
        self.finish(now, &mut out);
        out
    }

    /// Whether `conn` may bind client id `client`.
    fn may_bind(&self, conn: ConnId, client: u64) -> bool {
        let Some(connection) = self.connections.get(&conn) else {
            return false;
        };
        !self.reserved.contains(&client)
            && self
                .owners
                .get(&client)
                .is_none_or(|owner| *owner == connection.principal.key)
            && !self
                .connections
                .iter()
                .any(|(id, other)| *id != conn && other.bound.contains(&client))
    }

    fn bind(&mut self, conn: ConnId, clients: &[u64]) {
        if let Some(connection) = self.connections.get_mut(&conn) {
            for client in clients {
                if !connection.bound.contains(client) {
                    connection.bound.push(*client);
                }
                self.owners
                    .insert(*client, connection.principal.key.clone());
            }
        }
    }

    fn apply_update(&mut self, conn: ConnId, bytes: &[u8], now: Instant, out: &mut Vec<Output>) {
        if self.rolling {
            // Everyone moves to a fresh epoch as `stale` once the text is
            // flushed; a client with updates not acknowledged by then saves
            // a copy (design §6.4).
            return;
        }
        if self.encoded_estimate.saturating_add(bytes.len()) > self.settings.max_encoded_bytes() {
            self.rolling = true;
            self.retry_now = true;
            self.schedule_flush(now, out);
            return;
        }
        let refusal = |host: &mut Self, refusal: Refusal, out: &mut Vec<Output>| {
            let (reason, retry) = match refusal {
                Refusal::Invalid(_) => (CloseReason::InvalidUpdate, false),
                Refusal::Limit(_) => (CloseReason::Limit, false),
            };
            host.close(conn, reason, retry, now, out);
        };
        let parsed = match validate::parse_update(bytes) {
            Ok(parsed) => parsed,
            Err(error) => return refusal(self, error, out),
        };
        let bound = self.connections[&conn].bound.clone();
        let admitted = {
            let doc = self.live.document();
            let clock = |client| doc.clock(client);
            let may_bind = |client| self.may_bind(conn, client);
            validate::admit(
                &parsed,
                bytes.len(),
                &Admission {
                    clock: &clock,
                    bound: &bound,
                    may_bind: &may_bind,
                    text_bytes: doc.text().len(),
                    max_text_bytes: self.settings.max_note_bytes,
                    encoded_bytes: self.encoded_estimate,
                    max_encoded_bytes: self.settings.max_encoded_bytes(),
                },
            )
        };
        let newly_bound = match admitted {
            Ok(newly_bound) => newly_bound,
            Err(error) => return refusal(self, error, out),
        };
        let Ok(update) = Update::decode_v1(bytes) else {
            return refusal(self, Refusal::Invalid("undecodable".into()), out);
        };
        let before = self.text().to_string();
        let vector = self.live.document().state_vector();
        if self.live.document_mut().apply(update).is_err() {
            return refusal(self, Refusal::Invalid("not applicable".into()), out);
        }
        self.bind(conn, &newly_bound);
        self.encoded_estimate += bytes.len();
        let changed = self.text() != before || self.live.document().state_vector() != vector;
        // Acknowledged once the record is synced.
        self.ack_held.push(conn);
        if !changed {
            return;
        }
        self.seq += 1;
        let principal = self.connections[&conn].principal.clone();
        self.contributions.push((self.seq, principal.clone()));
        self.append(
            &Record::Update {
                update: bytes.to_vec(),
                contributor: principal,
            },
            now,
            out,
        );
        self.changed(now);
        // Content-dependent rules see the change before anyone receives it.
        self.recheck_content(now, out);
        self.held.push((Some(conn), protocol::sync_update(bytes)));
    }

    /// Writes a record to the log, if there is one.
    fn append(&mut self, record: &Record, now: Instant, out: &mut Vec<Output>) {
        if let Some(log) = &mut self.log {
            if log.append(record).is_err() {
                self.fail_log(now, out);
            }
        }
    }

    /// Syncs the log when records wait and the group window passed (or at
    /// once when `force`d), then releases what waited for it: broadcasts and
    /// acknowledgments. Compacts a log that grew past its record budget.
    fn sync_log(&mut self, now: Instant, force: bool, out: &mut Vec<Output>) {
        if let Some(log) = &mut self.log {
            if log.needs_sync() {
                let due =
                    now.saturating_duration_since(self.last_sync) >= self.settings.log_sync_every;
                if !force && !due {
                    return;
                }
                let synced = log.sync();
                self.last_sync = now;
                if synced.is_err() {
                    self.fail_log(now, out);
                }
            }
        }
        self.release(out);
        if self
            .log
            .as_ref()
            .is_some_and(|log| log.records() >= self.settings.compact_every)
        {
            self.compact(now, out);
        }
    }

    /// Everything written is durable: send what waited for it.
    fn release(&mut self, out: &mut Vec<Output>) {
        if !self.log_failed {
            self.synced = self.live.document().state_vector();
            for conn in std::mem::take(&mut self.ack_held) {
                if let Some(connection) = self.connections.get_mut(&conn) {
                    connection.ack_due = true;
                }
            }
        }
        for (except, frame) in std::mem::take(&mut self.held) {
            self.broadcast(out, except, &frame);
        }
    }

    /// Rewrites the log as a snapshot and this run's record (design §6.6),
    /// never while a flush's intent is open.
    fn compact(&mut self, now: Instant, out: &mut Vec<Output>) {
        if self.flush_in_flight() || self.log.is_none() {
            return;
        }
        let snapshot = self.snapshot();
        let state_len = snapshot.state.len();
        let records = [
            Record::Snapshot(Box::new(snapshot)),
            Record::Run {
                client: self.live.document().run_client(),
            },
        ];
        let compacted = self
            .log
            .as_mut()
            .map(|log| log.compact(&records))
            .expect("checked above");
        match compacted {
            Ok(()) => {
                self.encoded_estimate = state_len;
                self.last_sync = now;
                self.release(out);
            }
            Err(_) => self.fail_log(now, out),
        }
    }

    /// The log cannot be written: nothing more may be acknowledged, so
    /// editors become readers. The document keeps flushing what it holds,
    /// and the log's lock stays held.
    fn fail_log(&mut self, now: Instant, out: &mut Vec<Output>) {
        if let Some(log) = self.log.take() {
            self.failed_lock = Some(log.close());
        }
        self.log_failed = true;
        self.ack_held.clear();
        let ids: Vec<ConnId> = self.connections.keys().copied().collect();
        let reason = self.read_only().map(str::to_string);
        for conn in ids {
            let connection = self.connections.get_mut(&conn).expect("listed above");
            if connection.mode == Mode::Read && connection.reason.is_some() {
                continue;
            }
            connection.mode = Mode::Read;
            connection.reason.clone_from(&reason);
            let connection = &self.connections[&conn];
            out.push(Output::Send {
                to: conn,
                frame: self.hello(connection),
            });
        }
        if self.edit_connections() == 0 {
            self.edit_left_at.get_or_insert(now);
        }
        self.release(out);
    }

    /// Whether the ended `epoch` is known to have reached the file.
    fn ended_flushed(&self, epoch: Option<&str>) -> bool {
        match (&self.store, epoch) {
            (Some(store), Some(epoch)) => store
                .index()
                .ok()
                .and_then(|index| index.flushed(epoch))
                .unwrap_or(false),
            _ => false,
        }
    }

    /// Records in the index why the document stays unflushed, or that it
    /// no longer does (doctor's `collab_unflushed`). Best effort.
    fn note_unflushed(&self, reason: Option<&str>) {
        if let Some(store) = &self.store {
            let epoch = self.epoch();
            let unflushed = reason.map(|reason| Unflushed {
                reason: reason.to_string(),
                since_ms: now_unix_ms(),
            });
            let _ = store.update_index(|index| {
                let current = index
                    .find(&epoch)
                    .and_then(|(_, entry)| entry.unflushed.clone());
                if current.as_ref().map(|current| &current.reason)
                    != unflushed.as_ref().map(|new| &new.reason)
                {
                    index.set_unflushed(&epoch, unflushed.as_ref());
                }
            });
        }
    }

    /// A refused flush is tried again at once when a move, delete or stop
    /// asks for one, as at the next change: what refused it (an I/O error,
    /// a file another program held open) may be gone, and the request
    /// answers within its wait, long before the minute's retry.
    fn retry_refused(&mut self) {
        if self.refused.is_some() {
            self.retry_at = None;
        }
    }

    fn changed(&mut self, now: Instant) {
        self.last_change = Some(now);
        self.first_unflushed.get_or_insert(now);
        if self.refused.is_some() {
            // A refused flush is retried on the next change.
            self.retry_at = None;
            self.retry_now = false;
        }
    }

    fn apply_awareness(
        &mut self,
        conn: ConnId,
        payload: &[u8],
        now: Instant,
        out: &mut Vec<Output>,
    ) {
        let Ok(entries) = awareness::decode(payload) else {
            self.close(conn, CloseReason::InvalidUpdate, false, now, out);
            return;
        };
        let mut accepted = Vec::new();
        for entry in entries {
            let bound = &self.connections[&conn].bound;
            if !bound.contains(&entry.client) {
                if bound.len() >= validate::MAX_BOUND_IDS || !self.may_bind(conn, entry.client) {
                    continue;
                }
                self.bind(conn, &[entry.client]);
            }
            let json = if entry.is_removal() {
                entry.json
            } else {
                let name = &self.connections[&conn].principal.name;
                match awareness::rewrite(&entry.json, name) {
                    Some(json) => json,
                    None => continue,
                }
            };
            accepted.push(Entry {
                client: entry.client,
                clock: entry.clock,
                json,
            });
        }
        let changed = self.presence.apply(accepted);
        if !changed.is_empty() {
            // Echoed to the sender too, so a lone editor still hears frames.
            self.broadcast(
                out,
                None,
                &protocol::awareness_frame(&awareness::encode(&changed)),
            );
        }
    }

    /// Rechecks every connection whose rules read the content.
    fn recheck_content(&mut self, now: Instant, out: &mut Vec<Output>) {
        let dependent: Vec<ConnId> = self
            .connections
            .iter()
            .filter(|(_, connection)| connection.content_dependent)
            .map(|(id, _)| *id)
            .collect();
        for conn in dependent {
            self.recheck(conn, now, out);
        }
    }

    /// Re-resolves one connection's authority: a lost read grant closes it,
    /// a changed write grant changes its mode with a new `hello`.
    fn recheck(&mut self, conn: ConnId, now: Instant, out: &mut Vec<Output>) {
        let Some(connection) = self.connections.get(&conn) else {
            return;
        };
        let access = self
            .authority
            .access(&connection.principal, &self.path, self.text());
        let content_dependent = self.authority.depends_on_content(&connection.principal);
        let mode = match (access, self.read_only()) {
            (Access::Gone | Access::None, _) => {
                self.close(conn, CloseReason::Revoked, false, now, out);
                return;
            }
            (Access::Write, None) => Mode::Edit,
            _ => Mode::Read,
        };
        let reason = self.read_only().map(str::to_string);
        let connection = self.connections.get_mut(&conn).expect("checked above");
        connection.content_dependent = content_dependent;
        if connection.mode != mode || connection.reason != reason {
            connection.mode = mode;
            connection.reason = reason;
            let connection = &self.connections[&conn];
            out.push(Output::Send {
                to: conn,
                frame: self.hello(connection),
            });
            if mode == Mode::Read && self.edit_connections() == 0 {
                self.edit_left_at = Some(now);
            } else if mode == Mode::Edit {
                self.edit_left_at = None;
            }
        }
    }

    /// The daemon's watcher saw the file change: look now.
    pub fn on_file_event(&mut self, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        self.detect(now, true, &mut out);
        self.schedule_flush(now, &mut out);
        self.sync_log(now, false, &mut out);
        self.finish(now, &mut out);
        out
    }

    /// Advances the clock: keep-alives, rechecks, outside writes, flushes,
    /// acknowledgments and status.
    pub fn tick(&mut self, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        let timings = self.settings.clone();
        let silent: Vec<ConnId> = self
            .connections
            .iter()
            .filter(|(_, connection)| {
                now.saturating_duration_since(connection.last_seen) >= timings.silence_close
            })
            .map(|(id, _)| *id)
            .collect();
        for conn in silent {
            self.close(conn, CloseReason::Timeout, true, now, &mut out);
        }
        for (id, connection) in &mut self.connections {
            if now.saturating_duration_since(connection.last_ping) >= timings.ping_every {
                connection.last_ping = now;
                out.push(Output::Send {
                    to: *id,
                    frame: protocol::vulcan_frame(&VulcanMessage::Ping),
                });
            }
        }
        if now.saturating_duration_since(self.last_recheck) >= timings.recheck_every {
            self.last_recheck = now;
            let all: Vec<ConnId> = self.connections.keys().copied().collect();
            for conn in all {
                self.recheck(conn, now, &mut out);
            }
        }
        self.revive_orphan(now, &mut out);
        self.detect(now, false, &mut out);
        self.schedule_flush(now, &mut out);
        self.sync_log(now, false, &mut out);
        self.finish(now, &mut out);
        out
    }

    /// An orphan whose note was recreated with exactly the document's text
    /// ("Recreate here", design §9.4) is the note again: the file becomes
    /// the base, and editing and flushing resume. A file with any other
    /// text is someone else's note, which the orphan does not adopt.
    fn revive_orphan(&mut self, now: Instant, out: &mut Vec<Output>) {
        if self.blocked != Some("orphaned")
            || now.saturating_duration_since(self.last_stat_at) < self.settings.stat_every
        {
            return;
        }
        self.last_stat_at = now;
        let Ok(Some(bytes)) = self.file.read() else {
            return;
        };
        let Ok(normalized) = normalize(&bytes) else {
            return;
        };
        if normalized.text != self.text() {
            return;
        }
        let hash = file_hash(&bytes);
        self.append(
            &Record::Merge {
                update: Vec::new(),
                base: Base {
                    hash: hash.clone(),
                    text: normalized.text.clone(),
                },
            },
            now,
            out,
        );
        self.sync_log(now, true, out);
        self.live.applied(&normalized.text);
        self.base_hash = hash;
        self.last_stat = None;
        self.blocked = None;
        self.unflushed_since = None;
        self.note_unflushed(None);
        let all: Vec<ConnId> = self.connections.keys().copied().collect();
        for conn in all {
            self.recheck(conn, now, out);
        }
    }

    /// Acknowledgments and status, after any change.
    fn finish(&mut self, now: Instant, out: &mut Vec<Output>) {
        let ack_every = self.settings.ack_every;
        let synced = &self.synced;
        for (id, connection) in &mut self.connections {
            let due = connection.ack_due
                && connection
                    .last_ack
                    .is_none_or(|at| now.saturating_duration_since(at) >= ack_every);
            if !due {
                continue;
            }
            connection.ack_due = false;
            connection.last_ack = Some(now);
            let clocks = connection
                .bound
                .iter()
                .map(|client| (client.to_string(), synced.get(&yrs::ClientID::new(*client))))
                .collect();
            out.push(Output::Send {
                to: *id,
                frame: protocol::vulcan_frame(&VulcanMessage::Ack { clocks }),
            });
        }
        let error = self.refused.clone().or_else(|| {
            (self.stale_attempts > self.settings.stale_immediate_retries)
                .then(|| "the file keeps changing".to_string())
        });
        let error = match (self.blocked, error) {
            (Some(blocked), _) => Some(match blocked {
                "orphaned" => "the note was moved or deleted outside Vulcan".to_string(),
                other => other.to_string(),
            }),
            (None, error) => error,
        };
        let status = (!self.is_dirty() && !self.flush_in_flight(), error);
        if status != self.status {
            self.status = status.clone();
            let frame = protocol::vulcan_frame(&VulcanMessage::Status {
                saved: status.0,
                flushed_at: self.flushed_at,
                error: status.1,
            });
            for id in self.connections.keys() {
                out.push(Output::Send {
                    to: *id,
                    frame: frame.clone(),
                });
            }
        }
    }

    /// Looks for outside writes (design §6.3): a stat every
    /// `stat_every`, a hash when it changed and unconditionally every
    /// `hash_every`, or at once when `force`d. Paused while a flush runs.
    fn detect(&mut self, now: Instant, force: bool, out: &mut Vec<Output>) {
        if self.flush_in_flight() || self.blocked.is_some() || self.paused {
            return;
        }
        let stat_due = now.saturating_duration_since(self.last_stat_at) >= self.settings.stat_every;
        let hash_due = now.saturating_duration_since(self.last_hash_at) >= self.settings.hash_every;
        if !force && !stat_due && !hash_due {
            return;
        }
        self.last_stat_at = now;
        let stat = match self.file.stat() {
            Ok(Some(stat)) => stat,
            Ok(None) => return self.file_missing(now, out),
            Err(_) => return,
        };
        // Back within the grace (a delete and rewrite, a rename undone): the
        // file is the note again, whatever it holds.
        self.missing_since = None;
        let stat_changed = self.last_stat != Some(stat);
        self.last_stat = Some(stat);
        if !force && !stat_changed && !hash_due {
            return;
        }
        self.last_hash_at = now;
        let bytes = match self.file.read() {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return self.file_missing(now, out),
            Err(_) => return,
        };
        let hash = file_hash(&bytes);
        if hash == self.base_hash {
            return;
        }
        let Ok(normalized) = normalize(&bytes) else {
            return self.block("not_coeditable", now, out);
        };
        if normalized.text == self.base() {
            self.base_hash = hash;
        } else {
            self.merge_file(&normalized.text, &hash, now, out);
        }
    }

    /// The file is gone: flushing stops while the service looks for the note
    /// it was renamed to ([`Self::rename_probe`]), and once the rename grace
    /// has passed without one the document is an orphan (design §9.4).
    fn file_missing(&mut self, now: Instant, out: &mut Vec<Output>) {
        let since = *self.missing_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= self.settings.rename_grace {
            self.missing_since = None;
            self.block("orphaned", now, out);
        }
    }

    /// The file moved from the base to `file` (hashing to `hash`): merge it
    /// into the document and move the base, logging both in one record and
    /// broadcasting the server's transaction once it is synced. `false` when
    /// the merge failed and the base stayed.
    fn merge_file(&mut self, file: &str, hash: &str, now: Instant, out: &mut Vec<Output>) -> bool {
        if self.live.sync(file).is_err() {
            return false;
        }
        let updates = self.live.document_mut().take_local_updates();
        let update = match updates.as_slice() {
            [] => Vec::new(),
            [one] => one.clone(),
            many => yrs::merge_updates_v1(many).unwrap_or_else(|_| many.concat()),
        };
        self.append(
            &Record::Merge {
                update,
                base: Base {
                    hash: hash.to_string(),
                    text: file.to_string(),
                },
            },
            now,
            out,
        );
        self.sync_log(now, true, out);
        self.base_hash = hash.to_string();
        if updates.is_empty() {
            return true;
        }
        self.encoded_estimate += updates.iter().map(Vec::len).sum::<usize>();
        self.recheck_content(now, out);
        for update in updates {
            self.broadcast(out, None, &protocol::sync_update(&update));
        }
        true
    }

    /// Stops flushing: every editor becomes a reader with the reason.
    fn block(&mut self, reason: &'static str, now: Instant, out: &mut Vec<Output>) {
        if self.blocked.is_some() {
            return;
        }
        self.blocked = Some(reason);
        self.unflushed_since.get_or_insert(now);
        self.note_unflushed(Some(reason));
        let ids: Vec<ConnId> = self.connections.keys().copied().collect();
        for conn in ids {
            let connection = self.connections.get_mut(&conn).expect("listed above");
            connection.mode = Mode::Read;
            connection.reason = Some(reason.to_string());
            let connection = &self.connections[&conn];
            out.push(Output::Send {
                to: conn,
                frame: self.hello(connection),
            });
        }
        self.edit_left_at = Some(now);
    }

    /// The contributors since the last completed flush, most recent first,
    /// each once.
    fn contributors(&self) -> Vec<Principal> {
        let mut seen = Vec::<Principal>::new();
        for (_, principal) in self.contributions.iter().rev() {
            if !seen.iter().any(|known| known.key == principal.key) {
                seen.push(principal.clone());
            }
        }
        seen
    }

    /// Starts a flush when one is due (design §6.2).
    fn schedule_flush(&mut self, now: Instant, out: &mut Vec<Output>) {
        if self.flush_in_flight()
            || self.blocked.is_some()
            || self.paused
            || self.missing_since.is_some()
        {
            return;
        }
        if self.retry_at.is_some_and(|at| now < at) {
            return;
        }
        if self.rolling && !self.is_dirty() {
            self.roll_over(now, out);
            return;
        }
        let timings = &self.settings;
        let leaving = self.edit_connections() == 0
            && (self.winding_down
                || self
                    .edit_left_at
                    .is_some_and(|at| now.saturating_duration_since(at) >= timings.leave_grace));
        let dirty = self.is_dirty();
        if !dirty {
            if leaving && self.uncommitted {
                // The commit-bearing flush: commit what intermediate flushes wrote.
                self.start_flush(None, true, now, out);
            }
            self.first_unflushed = None;
            return;
        }
        let quiet = self
            .last_change
            .is_none_or(|at| now.saturating_duration_since(at) >= timings.quiet);
        let overdue = self
            .first_unflushed
            .is_some_and(|at| now.saturating_duration_since(at) >= timings.max_unflushed);
        if self.retry_now || leaving || quiet || overdue {
            let text = self.text().to_string();
            self.start_flush(Some(text), leaving, now, out);
        }
    }

    fn start_flush(
        &mut self,
        text: Option<String>,
        commit: bool,
        now: Instant,
        out: &mut Vec<Output>,
    ) {
        let snapshot = text.clone().unwrap_or_else(|| self.base().to_string());
        let contributors = self.contributors();
        let principal = contributors
            .iter()
            .chain(self.last_writer.iter().filter(|_| text.is_none()))
            .find(|principal| {
                self.authority.access(principal, &self.path, &snapshot) == Access::Write
            })
            .cloned();
        let principal = match (principal, text.is_some()) {
            (Some(principal), _) => principal,
            (None, false) => {
                // Nothing to write and nobody left to commit as: leave the
                // commit to the next writer or the batched worker.
                self.uncommitted = false;
                return;
            }
            (None, true) => {
                self.refuse("no editor may write this note now".to_string(), now);
                return;
            }
        };
        if text.is_some() {
            // The intent is durable before the write can happen.
            self.append(
                &Record::FlushIntent {
                    text: snapshot.clone(),
                    old_hash: self.base_hash.clone(),
                },
                now,
                out,
            );
            self.sync_log(now, true, out);
        }
        self.flush = FlushState::InFlight {
            snapshot: snapshot.clone(),
            seq: self.seq,
            commit,
            writer: principal.clone(),
        };
        self.retry_now = false;
        self.last_writer = Some(principal.clone());
        out.push(Output::Flush(FlushJob {
            file: Arc::clone(&self.file),
            request: FlushRequest {
                path: self.path.clone(),
                text: text.map(|text| denormalize(&text, self.style)),
                expected_hash: self.base_hash.clone(),
                principal,
                contributors,
                commit,
            },
        }));
    }

    /// Moves every connection to a fresh epoch seeded from the base, which
    /// the file holds: the old epoch ends with `flushed: true` and everyone
    /// gets `hello {settled: "stale", flushed: true}` (design §6.4).
    fn roll_over(&mut self, now: Instant, out: &mut Vec<Output>) {
        let old_epoch = self.epoch();
        let fresh = CollabDoc::seed(self.base());
        let restored = Restored {
            runs: vec![fresh.run_client()],
            doc: fresh,
            base: Base {
                hash: self.base_hash.clone(),
                text: self.base().to_string(),
            },
            style: self.style,
            contributions: Vec::new(),
            owners: HashMap::new(),
            uncommitted: self.uncommitted,
            last_writer: self.last_writer.clone(),
        };
        if let Some(store) = self.store.clone() {
            match start_log(&store, &self.path, &restored) {
                Ok(log) => {
                    let _ = store.update_index(|index| {
                        index.end(&old_epoch, &self.path, true, now_unix_ms());
                        index.set(
                            &self.path,
                            &restored.doc.epoch().to_string(),
                            EpochState::Live,
                            now_unix_ms(),
                        );
                    });
                    let old = self.log.replace(log).map(CollabLog::close);
                    let _ = store.remove_log(&old_epoch);
                    drop(old);
                    drop(self.failed_lock.take());
                    self.log_failed = false;
                }
                Err(_) => {
                    // Without a log for the new epoch, keep refusing updates
                    // and try again on the next tick.
                    return;
                }
            }
        }
        let Restored {
            doc, runs, base, ..
        } = restored;
        self.reserved = vec![doc.seed_client(), doc.run_client()];
        self.runs = runs;
        self.encoded_estimate = doc.encode_state().len();
        self.synced = doc.state_vector();
        self.live = LiveText::with_base(Box::new(doc), base.text);
        self.owners.clear();
        self.contributions.clear();
        self.presence = Presence::default();
        self.held.clear();
        self.ack_held.clear();
        self.rolling = false;
        let ids: Vec<ConnId> = self.connections.keys().copied().collect();
        for conn in ids {
            let connection = self.connections.get_mut(&conn).expect("listed above");
            connection.settled = Settled::Stale;
            connection.flushed = Some(true);
            connection.bound.clear();
            let connection = &self.connections[&conn];
            out.push(Output::Send {
                to: conn,
                frame: self.hello(connection),
            });
        }
        let _ = now;
    }

    fn refuse(&mut self, reason: String, now: Instant) {
        self.unflushed_since.get_or_insert(now);
        self.note_unflushed(Some(&reason));
        self.refused = Some(reason);
        self.retry_at = Some(now + self.refused_wait());
        self.retry_now = true;
    }

    /// How long a refused flush waits before it is tried again: a minute,
    /// but while a requester waits for the flush (a move or hold that asked
    /// for it, a stop or delete winding the document down) from a second,
    /// doubling up to that minute, so that what refused it for a moment (a
    /// file another program held open) does not fail the requester or keep
    /// the note past its wait.
    fn refused_wait(&mut self) -> Duration {
        if !self.winding_down && !self.flush_awaited {
            return self.settings.refused_retry;
        }
        let exponent = self.refused_awaited.min(16);
        self.refused_awaited += 1;
        (self.settings.backoff_start * (1_u32 << exponent)).min(self.settings.refused_retry)
    }

    /// A flush finished (design §6.2 steps 3–4 and its outcomes).
    pub fn on_flush_done(&mut self, outcome: FlushOutcome, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        let FlushState::InFlight {
            snapshot,
            seq,
            commit,
            writer,
        } = std::mem::replace(&mut self.flush, FlushState::Idle)
        else {
            return out;
        };
        match outcome.result {
            Ok(Some(written)) => {
                let hash = file_hash(written.as_bytes());
                self.append(
                    &Record::Flushed {
                        hash: hash.clone(),
                        written: written.clone(),
                        commit,
                        writer,
                    },
                    now,
                    &mut out,
                );
                // Synced at once: recovery need not guess whether it happened.
                self.sync_log(now, true, &mut out);
                self.base_hash.clone_from(&hash);
                let written = normalize(written.as_bytes())
                    .map_or_else(|_| snapshot.clone(), |normalized| normalized.text);
                // The file moved from T to W, the document from T to D.
                self.live.applied(&snapshot);
                if written != snapshot {
                    let _ = self.merge_file(&written, &hash, now, &mut out);
                }
                if self.refused.is_some() {
                    self.note_unflushed(None);
                }
                self.unflushed_since = None;
                self.contributions.retain(|(at, _)| *at > seq);
                self.stale_attempts = 0;
                self.retry_at = None;
                self.retry_now = false;
                self.refused = None;
                self.uncommitted = !commit;
                self.first_unflushed = self.is_dirty().then_some(now);
                self.flushed_at = Some(now_unix_ms());
                // Step 4: reread at once; another hash is an outside write
                // with base W.
                self.detect(now, true, &mut out);
                self.compact(now, &mut out);
            }
            Ok(None) => self.uncommitted = false,
            Err(FlushError::Stale(reason)) => {
                self.append(&Record::FlushAborted { reason }, now, &mut out);
                self.sync_log(now, true, &mut out);
                self.stale_attempts += 1;
                let immediate = self.settings.stale_immediate_retries;
                self.retry_now = true;
                self.retry_at = (self.stale_attempts > immediate).then(|| {
                    let exponent = (self.stale_attempts - immediate - 1).min(16);
                    let backoff = self.settings.backoff_start * (1_u32 << exponent);
                    now + backoff.min(self.settings.backoff_max)
                });
                self.detect(now, true, &mut out);
            }
            Err(FlushError::Refused(reason)) => {
                self.append(
                    &Record::FlushAborted {
                        reason: reason.clone(),
                    },
                    now,
                    &mut out,
                );
                self.sync_log(now, true, &mut out);
                self.refuse(reason, now);
            }
        }
        if let Some(error) = outcome.after_error {
            // Reported once; it does not make the flush a failure.
            let frame = protocol::vulcan_frame(&VulcanMessage::Status {
                saved: !self.is_dirty(),
                flushed_at: self.flushed_at,
                error: Some(error),
            });
            for id in self.connections.keys() {
                out.push(Output::Send {
                    to: *id,
                    frame: frame.clone(),
                });
            }
        }
        self.schedule_flush(now, &mut out);
        self.sync_log(now, false, &mut out);
        self.finish(now, &mut out);
        out
    }
}

/// Below this many bytes of text a parking document is compared with this
/// size instead, so tiny notes do not roll over on every park.
const MIN_ROLLOVER_TEXT: usize = 4096;

/// Starts the log of a newly seeded epoch: locks it, writes its snapshot and
/// this run's record, and indexes the path's live epoch.
pub(super) fn start_log(
    store: &CollabStore,
    path: &str,
    restored: &Restored,
) -> Result<CollabLog, AppError> {
    let epoch = restored.doc.epoch().to_string();
    let lock = store.lock_epoch(&epoch)?;
    let header = LogHeader {
        version: FORMAT_VERSION,
        path: path.to_string(),
        epoch: epoch.clone(),
        seed_client: restored.doc.seed_client(),
        bom: restored.style.bom,
        crlf: restored.style.crlf,
    };
    let snapshot = Snapshot {
        state: restored.doc.encode_state(),
        base: restored.base.clone(),
        contributors: Vec::new(),
        owners: Vec::new(),
        runs: restored.runs.clone(),
        uncommitted: false,
        last_writer: None,
    };
    let log = CollabLog::create(
        store,
        lock,
        header,
        &[
            Record::Snapshot(Box::new(snapshot)),
            Record::Run {
                client: restored.doc.run_client(),
            },
        ],
    )?;
    store.update_index(|index| index.set(path, &epoch, EpochState::Live, now_unix_ms()))?;
    Ok(log)
}
