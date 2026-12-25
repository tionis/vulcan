//! The update log of an epoch and the store around it (design §6.6).
//!
//! Every live or parked epoch has one log, `collab/epochs/<epoch>.ylog` in
//! the vault's device-local operational state (never inside the vault,
//! never synced), guarded by an exclusive OS lock on `<epoch>.lock` that
//! whichever process hosts or recovers the epoch holds. A log is a header
//! followed by length-prefixed, checksummed [`Record`]s; replaying them
//! rebuilds the document, its base and its pending flush
//! ([`super::recovery`]). Logs are keyed by epoch, not by path, so a note
//! deleted and recreated at the same path never revives the deleted note's
//! history; `collab/index.json` ([`EpochIndex`]) maps paths to their live or
//! parked epoch and remembers how ended epochs ended.
//!
//! Records are written at once and synced in groups: the host decides when
//! ([`CollabLog::sync`]), and acknowledges or broadcasts an editor's update
//! only after its record is synced.

use super::host::Principal;
use crate::state_lock::StateLock;
use crate::{device_state, durable_file, AppError};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use vulcan_core::VaultPaths;

/// The log format this build writes and reads.
pub const FORMAT_VERSION: u32 = 1;

const MAGIC: &[u8; 8] = b"VCOLLAB\n";

/// A record longer than this is taken for a torn or corrupt tail rather than
/// allocated: the largest legitimate record is a snapshot of an encoded
/// document at its cap plus its base.
const MAX_RECORD_BYTES: u32 = 256 << 20;

/// Ended epochs are remembered this long, so late clients learn whether
/// their epoch's text reached the file.
pub const ENDED_RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1000;

/// What a log starts with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogHeader {
    pub version: u32,
    /// The note's path when the epoch was seeded; the index holds where it
    /// is now.
    pub path: String,
    pub epoch: String,
    pub seed_client: u64,
    pub bom: bool,
    pub crlf: bool,
}

/// The normalized text the file is known to hold, and the file's hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Base {
    pub hash: String,
    pub text: String,
}

/// Everything a compacted log needs to continue: replaces every record
/// before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// The whole document as one v1 update.
    pub state: Vec<u8>,
    pub base: Base,
    /// Who contributed since the last completed flush, oldest first.
    pub contributors: Vec<Principal>,
    /// Client id → the principal key that owns it this epoch.
    pub owners: Vec<(u64, String)>,
    /// Every server client id any run of this epoch used.
    pub runs: Vec<u64>,
    /// The last completed flush did not commit.
    pub uncommitted: bool,
    /// Who the last completed flush wrote as.
    pub last_writer: Option<Principal>,
}

/// One log record (design §6.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    /// A process run started hosting the epoch under this client id.
    Run {
        client: u64,
    },
    /// An applied editor update and who sent it.
    Update {
        update: Vec<u8>,
        contributor: Principal,
    },
    /// An outside write merged in: the server's transaction (empty when the
    /// merge changed nothing) and the base it moved to, in one record.
    Merge {
        update: Vec<u8>,
        base: Base,
    },
    /// A flush is about to write `text` (normalized) over a file hashing to
    /// `old_hash`.
    FlushIntent {
        text: String,
        old_hash: String,
    },
    /// The flush wrote `written` (the file's text, denormalized).
    Flushed {
        hash: String,
        written: String,
        commit: bool,
        writer: Principal,
    },
    /// The flush did not write.
    FlushAborted {
        reason: String,
    },
    Snapshot(Box<Snapshot>),
}

impl Record {
    fn kind(&self) -> u8 {
        match self {
            Self::Run { .. } => 1,
            Self::Update { .. } => 2,
            Self::Merge { .. } => 3,
            Self::FlushIntent { .. } => 4,
            Self::Flushed { .. } => 5,
            Self::FlushAborted { .. } => 6,
            Self::Snapshot(_) => 7,
        }
    }

    /// A short name, for tests and reports.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Run { .. } => "run",
            Self::Update { .. } => "update",
            Self::Merge { .. } => "merge",
            Self::FlushIntent { .. } => "flush_intent",
            Self::Flushed { .. } => "flushed",
            Self::FlushAborted { .. } => "flush_aborted",
            Self::Snapshot(_) => "snapshot",
        }
    }

    fn encode_body(&self, out: &mut Vec<u8>) {
        out.push(self.kind());
        match self {
            Self::Run { client } => put_u64(out, *client),
            Self::Update {
                update,
                contributor,
            } => {
                put_bytes(out, update);
                put_json(out, contributor);
            }
            Self::Merge { update, base } => {
                put_bytes(out, update);
                put_base(out, base);
            }
            Self::FlushIntent { text, old_hash } => {
                put_bytes(out, text.as_bytes());
                put_bytes(out, old_hash.as_bytes());
            }
            Self::Flushed {
                hash,
                written,
                commit,
                writer,
            } => {
                put_bytes(out, hash.as_bytes());
                put_bytes(out, written.as_bytes());
                out.push(u8::from(*commit));
                put_json(out, writer);
            }
            Self::FlushAborted { reason } => put_bytes(out, reason.as_bytes()),
            Self::Snapshot(snapshot) => {
                put_bytes(out, &snapshot.state);
                put_base(out, &snapshot.base);
                put_json(out, &snapshot.contributors);
                put_json(out, &snapshot.owners);
                put_json(out, &snapshot.runs);
                out.push(u8::from(snapshot.uncommitted));
                put_json(out, &snapshot.last_writer);
            }
        }
    }

    fn decode_body(body: &[u8]) -> Result<Self, String> {
        let (&kind, rest) = body.split_first().ok_or("an empty record")?;
        let mut reader = Reader(rest);
        let record = match kind {
            1 => Self::Run {
                client: reader.u64()?,
            },
            2 => Self::Update {
                update: reader.bytes()?.to_vec(),
                contributor: reader.json()?,
            },
            3 => Self::Merge {
                update: reader.bytes()?.to_vec(),
                base: reader.base()?,
            },
            4 => Self::FlushIntent {
                text: reader.string()?,
                old_hash: reader.string()?,
            },
            5 => Self::Flushed {
                hash: reader.string()?,
                written: reader.string()?,
                commit: reader.bool()?,
                writer: reader.json()?,
            },
            6 => Self::FlushAborted {
                reason: reader.string()?,
            },
            7 => Self::Snapshot(Box::new(Snapshot {
                state: reader.bytes()?.to_vec(),
                base: reader.base()?,
                contributors: reader.json()?,
                owners: reader.json()?,
                runs: reader.json()?,
                uncommitted: reader.bool()?,
                last_writer: reader.json()?,
            })),
            other => return Err(format!("unknown record kind {other}")),
        };
        if !reader.0.is_empty() {
            return Err(format!("bytes after a {} record", record.name()));
        }
        Ok(record)
    }

    /// The record as it is stored: `u32 length | u32 crc32 | kind | payload`.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut body = Vec::new();
        self.encode_body(&mut body);
        frame(&body)
    }
}

fn frame(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 8);
    out.extend_from_slice(&u32::try_from(body.len()).unwrap_or(u32::MAX).to_le_bytes());
    out.extend_from_slice(&crc32fast::hash(body).to_le_bytes());
    out.extend_from_slice(body);
    out
}

fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_le_bytes());
    out.extend_from_slice(bytes);
}

fn put_json<T: Serialize>(out: &mut Vec<u8>, value: &T) {
    put_bytes(
        out,
        &serde_json::to_vec(value).expect("log metadata serializes"),
    );
}

fn put_base(out: &mut Vec<u8>, base: &Base) {
    put_bytes(out, base.hash.as_bytes());
    put_bytes(out, base.text.as_bytes());
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], String> {
        if self.0.len() < count {
            return Err("a truncated record".into());
        }
        let (head, rest) = self.0.split_at(count);
        self.0 = rest;
        Ok(head)
    }

    fn u64(&mut self) -> Result<u64, String> {
        let bytes = self.take(8)?;
        Ok(u64::from_le_bytes(bytes.try_into().expect("eight bytes")))
    }

    fn bool(&mut self) -> Result<bool, String> {
        match self.take(1)? {
            [0] => Ok(false),
            [1] => Ok(true),
            _ => Err("a flag other than 0 or 1".into()),
        }
    }

    fn bytes(&mut self) -> Result<&'a [u8], String> {
        let length = self.take(4)?;
        let length = u32::from_le_bytes(length.try_into().expect("four bytes"));
        self.take(usize::try_from(length).map_err(|_| "a length beyond memory")?)
    }

    fn string(&mut self) -> Result<String, String> {
        String::from_utf8(self.bytes()?.to_vec()).map_err(|_| "text that is not UTF-8".into())
    }

    fn json<T: for<'de> Deserialize<'de>>(&mut self) -> Result<T, String> {
        serde_json::from_slice(self.bytes()?).map_err(|error| error.to_string())
    }

    fn base(&mut self) -> Result<Base, String> {
        Ok(Base {
            hash: self.string()?,
            text: self.string()?,
        })
    }
}

fn encode_header(header: &LogHeader) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend(frame(
        &serde_json::to_vec(header).expect("the log header serializes"),
    ));
    out
}

/// Why a log could not be read.
#[derive(Debug)]
pub enum LogError {
    Io(io::Error),
    /// The header is missing, corrupt or of an unknown version: the log is
    /// never replayed partially (design §6.6 step 5).
    Broken(String),
}

impl std::fmt::Display for LogError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "{error}"),
            Self::Broken(reason) => write!(formatter, "the log is unreadable: {reason}"),
        }
    }
}

/// A log as read from disk.
#[derive(Debug, Clone)]
pub struct ReadLog {
    pub header: LogHeader,
    pub records: Vec<Record>,
    /// Where the last whole record ends.
    pub valid_len: u64,
    /// Bytes after it were torn or corrupt.
    pub torn: bool,
}

/// Reads a log, stopping at the first torn or corrupt record.
///
/// # Errors
///
/// [`LogError::Broken`] for a bad header or an undecodable record that
/// passed its checksum; [`LogError::Io`] when the file cannot be read.
pub fn read_log(path: &Path) -> Result<ReadLog, LogError> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|mut file| file.read_to_end(&mut bytes))
        .map_err(LogError::Io)?;
    parse_log(&bytes)
}

/// [`read_log`] over bytes.
///
/// # Errors
///
/// As [`read_log`].
pub fn parse_log(bytes: &[u8]) -> Result<ReadLog, LogError> {
    let rest = bytes
        .strip_prefix(MAGIC.as_slice())
        .ok_or_else(|| LogError::Broken("not a co-editing log".into()))?;
    let Frame::Whole(header, mut offset) = next_frame(rest) else {
        return Err(LogError::Broken("a torn header".into()));
    };
    let header: LogHeader = serde_json::from_slice(header)
        .map_err(|error| LogError::Broken(format!("a corrupt header: {error}")))?;
    if header.version != FORMAT_VERSION {
        return Err(LogError::Broken(format!(
            "format version {} (this build reads {FORMAT_VERSION})",
            header.version
        )));
    }
    let mut records = Vec::new();
    let mut torn = false;
    loop {
        match next_frame(&rest[offset..]) {
            Frame::End => break,
            Frame::Torn => {
                torn = true;
                break;
            }
            Frame::Whole(body, used) => {
                records.push(Record::decode_body(body).map_err(LogError::Broken)?);
                offset += used;
            }
        }
    }
    Ok(ReadLog {
        header,
        records,
        valid_len: (MAGIC.len() + offset) as u64,
        torn,
    })
}

enum Frame<'a> {
    End,
    Torn,
    Whole(&'a [u8], usize),
}

fn next_frame(bytes: &[u8]) -> Frame<'_> {
    if bytes.is_empty() {
        return Frame::End;
    }
    if bytes.len() < 8 {
        return Frame::Torn;
    }
    let length = u32::from_le_bytes(bytes[..4].try_into().expect("four bytes"));
    let crc = u32::from_le_bytes(bytes[4..8].try_into().expect("four bytes"));
    let Ok(length) = usize::try_from(length) else {
        return Frame::Torn;
    };
    if length > MAX_RECORD_BYTES as usize || bytes.len() < 8 + length {
        return Frame::Torn;
    }
    let body = &bytes[8..8 + length];
    if crc32fast::hash(body) != crc {
        return Frame::Torn;
    }
    Frame::Whole(body, 8 + length)
}

/// An open, locked log being appended to.
#[derive(Debug)]
pub struct CollabLog {
    /// `None` only when reopening the log after a compaction failed.
    file: Option<File>,
    path: PathBuf,
    header: LogHeader,
    lock: StateLock,
    unsynced: bool,
    /// Records since the last compaction.
    records: usize,
    len: u64,
    /// How much of the log is durable.
    synced_len: u64,
}

impl CollabLog {
    /// Writes a new log holding `records` and syncs it, under `lock`.
    ///
    /// # Errors
    ///
    /// I/O errors.
    pub fn create(
        store: &CollabStore,
        lock: StateLock,
        header: LogHeader,
        records: &[Record],
    ) -> Result<Self, AppError> {
        let path = store.log_path(&header.epoch);
        let bytes = log_bytes(&header, records);
        durable_file::replace(&path, &bytes)?;
        Self::open_at(path, lock, header, bytes.len() as u64, records.len())
    }

    /// Continues a log that was read, cutting a torn tail off at
    /// `valid_len`.
    ///
    /// # Errors
    ///
    /// I/O errors.
    pub fn resume(store: &CollabStore, lock: StateLock, read: &ReadLog) -> Result<Self, AppError> {
        let path = store.log_path(&read.header.epoch);
        let file = OpenOptions::new()
            .write(true)
            .open(&path)
            .map_err(AppError::operation)?;
        file.set_len(read.valid_len).map_err(AppError::operation)?;
        file.sync_all().map_err(AppError::operation)?;
        drop(file);
        Self::open_at(
            path,
            lock,
            read.header.clone(),
            read.valid_len,
            read.records.len(),
        )
    }

    fn open_at(
        path: PathBuf,
        lock: StateLock,
        header: LogHeader,
        len: u64,
        records: usize,
    ) -> Result<Self, AppError> {
        let file = open_append(&path)?;
        Ok(Self {
            file: Some(file),
            path,
            header,
            lock,
            unsynced: false,
            records,
            len,
            synced_len: len,
        })
    }

    #[must_use]
    pub fn header(&self) -> &LogHeader {
        &self.header
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Records since the last compaction.
    #[must_use]
    pub fn records(&self) -> usize {
        self.records
    }

    /// The log's size in bytes.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.len
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// How much of the log survives a power loss now.
    #[must_use]
    pub fn synced_len(&self) -> u64 {
        self.synced_len
    }

    /// Records were written since the last sync.
    #[must_use]
    pub fn needs_sync(&self) -> bool {
        self.unsynced
    }

    /// Writes `record` now; it is durable after the next [`Self::sync`].
    ///
    /// # Errors
    ///
    /// I/O errors.
    pub fn append(&mut self, record: &Record) -> io::Result<()> {
        let bytes = record.encode();
        self.file()?.write_all(&bytes)?;
        self.len += bytes.len() as u64;
        self.records += 1;
        self.unsynced = true;
        Ok(())
    }

    /// Makes every written record durable.
    ///
    /// # Errors
    ///
    /// I/O errors.
    pub fn sync(&mut self) -> io::Result<()> {
        if self.unsynced {
            self.file()?.sync_data()?;
            self.unsynced = false;
            self.synced_len = self.len;
        }
        Ok(())
    }

    /// Replaces the log, atomically, with one holding only `records`
    /// (compaction: a snapshot and this run's record).
    ///
    /// # Errors
    ///
    /// I/O errors; the old log stays as it was.
    pub fn compact(&mut self, records: &[Record]) -> Result<(), AppError> {
        let bytes = log_bytes(&self.header, records);
        // Windows refuses to replace a file that is open, so the log is
        // closed around the replacement and reopened after it, replaced or
        // not. Records written before stay in the OS's cache of the file and
        // the next sync makes them durable through the new handle.
        self.file = None;
        let replaced = durable_file::replace(&self.path, &bytes);
        self.file = Some(open_append(&self.path)?);
        replaced?;
        self.len = bytes.len() as u64;
        self.synced_len = self.len;
        self.records = records.len();
        self.unsynced = false;
        Ok(())
    }

    fn file(&mut self) -> io::Result<&mut File> {
        self.file
            .as_mut()
            .ok_or_else(|| io::Error::other("the log could not be reopened after a compaction"))
    }

    /// Syncs and gives up the log, keeping the file; the lock is released
    /// when the returned value is dropped.
    #[must_use]
    pub fn close(mut self) -> StateLock {
        let _ = self.sync();
        self.lock
    }
}

fn open_append(path: &Path) -> Result<File, AppError> {
    OpenOptions::new()
        .append(true)
        .open(path)
        .map_err(AppError::operation)
}

fn log_bytes(header: &LogHeader, records: &[Record]) -> Vec<u8> {
    let mut bytes = encode_header(header);
    for record in records {
        bytes.extend(record.encode());
    }
    bytes
}

/// A path's epoch that still has a log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EpochState {
    /// A process hosts it, or did when it stopped (recovery picks it up).
    Live,
    /// Compacted and released; revived when the note is opened again.
    Parked,
}

/// A refused flush that keeps a document unflushed (doctor's
/// `collab_unflushed`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unflushed {
    pub reason: String,
    pub since_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexEntry {
    pub epoch: String,
    pub state: EpochState,
    pub since_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unflushed: Option<Unflushed>,
}

/// How an epoch ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ended {
    /// The epoch's text is known to have reached the file.
    pub flushed: bool,
    pub at_ms: u64,
    pub path: String,
}

/// `collab/index.json`: path → live or parked epoch, and ended epochs.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EpochIndex {
    #[serde(default)]
    pub paths: BTreeMap<String, IndexEntry>,
    #[serde(default)]
    pub ended: BTreeMap<String, Ended>,
}

impl EpochIndex {
    /// `epoch` is live at `path`.
    pub fn set(&mut self, path: &str, epoch: &str, state: EpochState, now_ms: u64) {
        let unflushed = self
            .paths
            .get(path)
            .filter(|entry| entry.epoch == epoch)
            .and_then(|entry| entry.unflushed.clone());
        self.paths.insert(
            path.to_string(),
            IndexEntry {
                epoch: epoch.to_string(),
                state,
                since_ms: now_ms,
                unflushed,
            },
        );
    }

    /// Records (or clears) why `epoch` stays unflushed.
    pub fn set_unflushed(&mut self, epoch: &str, unflushed: Option<&Unflushed>) {
        for entry in self.paths.values_mut() {
            if entry.epoch == epoch {
                entry.unflushed = unflushed.cloned();
            }
        }
    }

    /// Ends `epoch` (last at `path`): it leaves the paths and is remembered
    /// with whether its text reached the file. Prunes ended epochs past
    /// their retention.
    pub fn end(&mut self, epoch: &str, path: &str, flushed: bool, now_ms: u64) {
        self.paths.retain(|_, entry| entry.epoch != epoch);
        self.ended.insert(
            epoch.to_string(),
            Ended {
                flushed,
                at_ms: now_ms,
                path: path.to_string(),
            },
        );
        self.ended
            .retain(|_, ended| now_ms.saturating_sub(ended.at_ms) < ENDED_RETENTION_MS);
    }

    /// Moves the epoch at `from` to `to` (a note moved, design §9.4); an
    /// epoch left at `to` (its note deleted outside Vulcan while parked)
    /// ends, its text having reached the file it had. `false` when no epoch
    /// lives at `from`.
    pub fn rekey(&mut self, from: &str, to: &str, now_ms: u64) -> bool {
        let Some(entry) = self.paths.remove(from) else {
            return false;
        };
        if let Some(displaced) = self.paths.get(to).map(|entry| entry.epoch.clone()) {
            self.end(&displaced, to, true, now_ms);
        }
        self.paths.insert(to.to_string(), entry);
        true
    }

    /// Where `epoch` lives now, if it has a log.
    #[must_use]
    pub fn find(&self, epoch: &str) -> Option<(&str, &IndexEntry)> {
        self.paths
            .iter()
            .find(|(_, entry)| entry.epoch == epoch)
            .map(|(path, entry)| (path.as_str(), entry))
    }

    /// Whether an ended `epoch`'s text reached the file; `None` when it is
    /// unknown or has not ended.
    #[must_use]
    pub fn flushed(&self, epoch: &str) -> Option<bool> {
        self.ended.get(epoch).map(|ended| ended.flushed)
    }
}

/// The co-editing state of one vault: logs, the index, broken logs and
/// recovery records, under `collab/` in its operational state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollabStore {
    root: PathBuf,
}

impl CollabStore {
    /// The store of `paths`' vault.
    ///
    /// # Errors
    ///
    /// When the operational state directory cannot be determined.
    pub fn open(paths: &VaultPaths) -> Result<Self, AppError> {
        Ok(Self::at(device_state::path(paths, Path::new("collab"))?))
    }

    /// A store at `root` (tests).
    #[must_use]
    pub fn at(root: PathBuf) -> Self {
        Self { root }
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[must_use]
    pub fn log_path(&self, epoch: &str) -> PathBuf {
        self.root.join("epochs").join(format!("{epoch}.ylog"))
    }

    fn lock_path(&self, epoch: &str) -> PathBuf {
        self.root.join("epochs").join(format!("{epoch}.lock"))
    }

    #[must_use]
    pub fn broken_dir(&self) -> PathBuf {
        self.root.join("broken")
    }

    #[must_use]
    pub fn recovery_dir(&self) -> PathBuf {
        self.root.join("recovery")
    }

    /// Takes `epoch`'s log lock without waiting.
    ///
    /// # Errors
    ///
    /// `state_locked` when another process (or document) holds it.
    pub fn lock_epoch(&self, epoch: &str) -> Result<StateLock, AppError> {
        StateLock::acquire(&self.lock_path(epoch), || {
            format!("the co-editing log of epoch {epoch} is held by another process")
        })
    }

    /// Deletes `epoch`'s log and lock file. The caller holds the lock.
    ///
    /// # Errors
    ///
    /// I/O errors.
    pub fn remove_log(&self, epoch: &str) -> Result<(), AppError> {
        durable_file::remove(&self.log_path(epoch))?;
        let _ = fs::remove_file(self.lock_path(epoch));
        Ok(())
    }

    /// Moves `epoch`'s unreadable log to `broken/` (doctor's
    /// `collab_recovery_failed`).
    ///
    /// # Errors
    ///
    /// I/O errors.
    pub fn move_broken(&self, epoch: &str) -> Result<PathBuf, AppError> {
        let target = self.broken_dir().join(format!("{epoch}.ylog"));
        fs::create_dir_all(self.broken_dir()).map_err(AppError::operation)?;
        fs::rename(self.log_path(epoch), &target).map_err(AppError::operation)?;
        Ok(target)
    }

    /// The broken logs, by file name.
    ///
    /// # Errors
    ///
    /// I/O errors other than a missing directory.
    pub fn broken_logs(&self) -> Result<Vec<String>, AppError> {
        list_files(&self.broken_dir(), "ylog")
    }

    fn index_path(&self) -> PathBuf {
        self.root.join("index.json")
    }

    /// Reads the index (empty when there is none).
    ///
    /// # Errors
    ///
    /// I/O errors and a corrupt index.
    pub fn index(&self) -> Result<EpochIndex, AppError> {
        match fs::read(self.index_path()) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(AppError::operation),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(EpochIndex::default()),
            Err(error) => Err(AppError::operation(error)),
        }
    }

    /// Changes the index under its own lock, waiting for other writers.
    ///
    /// # Errors
    ///
    /// I/O errors and a corrupt index.
    pub fn update_index<T>(
        &self,
        change: impl FnOnce(&mut EpochIndex) -> T,
    ) -> Result<T, AppError> {
        fs::create_dir_all(&self.root).map_err(AppError::operation)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.root.join("index.lock"))
            .map_err(AppError::operation)?;
        lock.lock_exclusive().map_err(AppError::operation)?;
        let result = (|| {
            let mut index = self.index()?;
            let before = index.clone();
            let value = change(&mut index);
            if index != before {
                let bytes = serde_json::to_vec_pretty(&index).map_err(AppError::operation)?;
                durable_file::replace(&self.index_path(), &bytes)?;
            }
            Ok(value)
        })();
        let _ = FileExt::unlock(&lock);
        result
    }

    /// Bytes used by logs and recovery records, for the per-vault quota.
    #[must_use]
    pub fn usage_bytes(&self) -> u64 {
        [
            self.root.join("epochs"),
            self.recovery_dir(),
            self.broken_dir(),
        ]
        .iter()
        .filter_map(|dir| fs::read_dir(dir).ok())
        .flatten()
        .filter_map(|entry| entry.ok()?.metadata().ok())
        .filter(fs::Metadata::is_file)
        .map(|metadata| metadata.len())
        .sum()
    }
}

/// The files in `dir` with `extension`, by name, sorted.
pub(crate) fn list_files(dir: &Path, extension: &str) -> Result<Vec<String>, AppError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(AppError::operation(error)),
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == extension))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort();
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn principal(key: &str) -> Principal {
        Principal {
            key: key.into(),
            name: key.into(),
            profile: Some("editor".into()),
            grant: None,
        }
    }

    fn header() -> LogHeader {
        LogHeader {
            version: FORMAT_VERSION,
            path: "Plan.md".into(),
            epoch: "01JEPOCH".into(),
            seed_client: 7,
            bom: false,
            crlf: true,
        }
    }

    fn every_record() -> Vec<Record> {
        let base = Base {
            hash: "h".into(),
            text: "line\n".into(),
        };
        vec![
            Record::Snapshot(Box::new(Snapshot {
                state: vec![1, 2, 3],
                base: base.clone(),
                contributors: vec![principal("human:ada")],
                owners: vec![(42, "human:ada".into())],
                runs: vec![9],
                uncommitted: true,
                last_writer: Some(principal("human:ada")),
            })),
            Record::Run { client: 9 },
            Record::Update {
                update: vec![4, 5],
                contributor: principal("grant:bot"),
            },
            Record::Merge {
                update: Vec::new(),
                base,
            },
            Record::FlushIntent {
                text: "line\n".into(),
                old_hash: "h".into(),
            },
            Record::Flushed {
                hash: "w".into(),
                written: "line\r\n".into(),
                commit: false,
                writer: principal("human:ada"),
            },
            Record::FlushAborted {
                reason: "stale".into(),
            },
        ]
    }

    #[test]
    fn records_round_trip_and_a_torn_tail_is_cut_at_the_last_whole_record() {
        let records = every_record();
        let bytes = log_bytes(&header(), &records);
        let read = parse_log(&bytes).unwrap();
        assert_eq!(read.header, header());
        assert_eq!(read.records, records);
        assert!(!read.torn);
        assert_eq!(read.valid_len, bytes.len() as u64);

        // Every cut inside the records keeps exactly the whole records
        // before it.
        let header_len = encode_header(&header()).len();
        let mut boundaries = vec![header_len];
        for record in &records {
            boundaries.push(boundaries.last().unwrap() + record.encode().len());
        }
        for cut in header_len..bytes.len() {
            let read = parse_log(&bytes[..cut]).unwrap();
            let whole = boundaries.iter().filter(|end| **end <= cut).count() - 1;
            assert_eq!(read.records, records[..whole], "cut at {cut}");
            assert_eq!(read.torn, !boundaries.contains(&cut), "cut at {cut}");
            assert_eq!(read.valid_len, boundaries[whole] as u64);
        }
        // A flipped byte in the last record reads as a torn tail.
        let mut corrupt = bytes.clone();
        *corrupt.last_mut().unwrap() ^= 0xFF;
        let read = parse_log(&corrupt).unwrap();
        assert_eq!(read.records.len(), records.len() - 1);
        assert!(read.torn);
    }

    #[test]
    fn a_bad_header_or_version_is_broken_never_replayed() {
        assert!(matches!(parse_log(b""), Err(LogError::Broken(_))));
        assert!(matches!(
            parse_log(b"VCOLLAB\n\x01"),
            Err(LogError::Broken(_))
        ));
        let mut newer = header();
        newer.version = FORMAT_VERSION + 1;
        assert!(matches!(
            parse_log(&encode_header(&newer)),
            Err(LogError::Broken(reason)) if reason.contains("format version")
        ));
        // A record that passes its checksum but cannot be decoded is
        // corruption, not a torn tail.
        let mut bytes = encode_header(&header());
        bytes.extend(frame(&[99]));
        assert!(matches!(parse_log(&bytes), Err(LogError::Broken(_))));
    }

    #[test]
    fn a_log_appends_syncs_compacts_and_holds_its_lock() {
        let dir = tempfile::tempdir().unwrap();
        let store = CollabStore::at(dir.path().join("collab"));
        let lock = store.lock_epoch("01JEPOCH").unwrap();
        let mut log = CollabLog::create(&store, lock, header(), &every_record()[..2]).unwrap();
        assert!(!log.needs_sync());
        // A second holder (another process or document) is refused.
        assert_eq!(
            store.lock_epoch("01JEPOCH").unwrap_err().code(),
            Some(crate::state_lock::STATE_LOCKED)
        );
        for record in &every_record()[2..] {
            log.append(record).unwrap();
        }
        assert!(log.needs_sync());
        assert!(log.synced_len() < log.len());
        log.sync().unwrap();
        assert!(!log.needs_sync());
        assert_eq!(log.synced_len(), log.len());
        assert_eq!(log.records(), every_record().len());
        let read = read_log(log.path()).unwrap();
        assert_eq!(read.records, every_record());
        assert_eq!(read.valid_len, log.len());

        log.compact(&every_record()[..2]).unwrap();
        assert_eq!(log.records(), 2);
        log.append(&Record::Run { client: 10 }).unwrap();
        let read = read_log(log.path()).unwrap();
        assert_eq!(read.records.len(), 3);

        // Resuming cuts a torn tail off before appending.
        let path = log.path().to_path_buf();
        drop(log.close());
        let mut bytes = fs::read(&path).unwrap();
        bytes.extend_from_slice(&[1, 2, 3]);
        fs::write(&path, &bytes).unwrap();
        let read = read_log(&path).unwrap();
        assert!(read.torn);
        let lock = store.lock_epoch("01JEPOCH").unwrap();
        let mut log = CollabLog::resume(&store, lock, &read).unwrap();
        log.append(&Record::Run { client: 11 }).unwrap();
        log.sync().unwrap();
        let read = read_log(&path).unwrap();
        assert!(!read.torn);
        assert_eq!(read.records.last(), Some(&Record::Run { client: 11 }));
    }

    #[test]
    fn rekeying_moves_an_epoch_and_ends_one_left_at_the_destination() {
        let mut index = EpochIndex::default();
        assert!(!index.rekey("A.md", "B.md", 1));
        index.set("A.md", "E1", EpochState::Live, 1);
        index.set("B.md", "E0", EpochState::Parked, 1);
        assert!(index.rekey("A.md", "B.md", 2));
        assert!(!index.paths.contains_key("A.md"));
        assert_eq!(index.paths["B.md"].epoch, "E1");
        assert_eq!(index.flushed("E0"), Some(true));
    }

    #[test]
    fn the_index_tracks_paths_and_ended_epochs() {
        let dir = tempfile::tempdir().unwrap();
        let store = CollabStore::at(dir.path().join("collab"));
        assert_eq!(store.index().unwrap(), EpochIndex::default());
        store
            .update_index(|index| index.set("Plan.md", "E1", EpochState::Live, 10))
            .unwrap();
        store
            .update_index(|index| {
                index.set_unflushed(
                    "E1",
                    Some(&Unflushed {
                        reason: "denied".into(),
                        since_ms: 11,
                    }),
                );
            })
            .unwrap();
        let index = store.index().unwrap();
        assert_eq!(index.find("E1").unwrap().0, "Plan.md");
        assert_eq!(index.flushed("E1"), None);
        // Parking keeps the unflushed reason of the same epoch.
        store
            .update_index(|index| index.set("Plan.md", "E1", EpochState::Parked, 12))
            .unwrap();
        assert!(store.index().unwrap().paths["Plan.md"].unflushed.is_some());

        store
            .update_index(|index| index.end("E1", "Plan.md", true, 20))
            .unwrap();
        let index = store.index().unwrap();
        assert!(index.find("E1").is_none());
        assert_eq!(index.flushed("E1"), Some(true));
        assert_eq!(index.ended["E1"].path, "Plan.md");
        // Ended epochs are pruned after their retention.
        store
            .update_index(|index| index.end("E2", "Other.md", false, 20 + ENDED_RETENTION_MS))
            .unwrap();
        let index = store.index().unwrap();
        assert_eq!(index.flushed("E1"), None);
        assert_eq!(index.flushed("E2"), Some(false));
    }
}
