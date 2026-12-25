//! Crash recovery, revival, orphans and recovery records (design §6.4,
//! §6.6, §9.4).
//!
//! [`open`] is how a document comes to life: it revives a parked epoch or
//! recovers a live one whose process died, from its log, or seeds a new one.
//! Recovery replays the log ([`replay`]), resolves a flush that was cut off
//! ([`resolve_intent`]), and hands the document to a [`CollabHost`] that
//! merges any outside write since the base and flushes. A log that cannot be
//! read is moved aside, never replayed partially; a note whose file is gone
//! keeps its text as a [`RecoveryRecord`]. Recovery records are listed,
//! restored and discarded by `vulcan web collab recoveries` and reported by
//! `vulcan doctor`; they are never deleted automatically.

use super::doc::{
    denormalize, file_hash, normalize, random_client_id, CollabDoc, FileStyle, NotCoeditable,
};
use super::host::{CollabHost, HostParams, OpenError, Output, Principal, Restored};
use super::log::{
    list_files, read_log, Base, CollabLog, CollabStore, EpochState, LogError, ReadLog, Record,
};
use super::validate;
use crate::integrations::live::now_unix_ms;
use crate::state_lock::STATE_LOCKED;
use crate::{durable_file, AppError};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use ulid::Ulid;
use vulcan_core::VaultPaths;

/// A log replayed into what the document needs, before the file is looked
/// at.
#[derive(Debug, Clone)]
pub struct Replayed {
    /// The document's updates in order: the last snapshot's state and what
    /// followed.
    pub updates: Vec<Vec<u8>>,
    pub base: Base,
    /// A flush that started and has no outcome: `(T, old_hash)`.
    pub intent: Option<(String, String)>,
    pub contributions: Vec<Principal>,
    pub owners: HashMap<u64, String>,
    pub runs: Vec<u64>,
    pub uncommitted: bool,
    pub last_writer: Option<Principal>,
}

/// Replays a log's records (design §6.6 step 1): the latest base, from a
/// snapshot, merge or flush, and an unmatched flush intent.
///
/// # Errors
///
/// When the log does not start with a snapshot or an update cannot be
/// parsed: the log is broken.
pub fn replay(read: &ReadLog) -> Result<Replayed, String> {
    let style = FileStyle {
        bom: read.header.bom,
        crlf: read.header.crlf,
    };
    let mut records = read.records.iter();
    let Some(Record::Snapshot(first)) = records.next() else {
        return Err("the log does not start with a snapshot".into());
    };
    let mut replayed = Replayed {
        updates: Vec::new(),
        base: first.base.clone(),
        intent: None,
        contributions: Vec::new(),
        owners: HashMap::new(),
        runs: Vec::new(),
        uncommitted: false,
        last_writer: None,
    };
    // Contributions the open intent's text holds.
    let mut covered = 0_usize;
    for record in std::iter::once(&read.records[0]).chain(records) {
        match record {
            Record::Snapshot(snapshot) => {
                replayed.updates = vec![snapshot.state.clone()];
                replayed.base = snapshot.base.clone();
                replayed.intent = None;
                replayed.contributions.clone_from(&snapshot.contributors);
                replayed.owners = snapshot.owners.iter().cloned().collect();
                replayed.runs.clone_from(&snapshot.runs);
                replayed.uncommitted = snapshot.uncommitted;
                replayed.last_writer.clone_from(&snapshot.last_writer);
            }
            Record::Run { client } => {
                if !replayed.runs.contains(client) {
                    replayed.runs.push(*client);
                }
            }
            Record::Update {
                update,
                contributor,
            } => {
                let parsed = validate::parse_update(update)
                    .map_err(|error| format!("a logged update does not parse: {error}"))?;
                for run in &parsed.runs {
                    replayed
                        .owners
                        .entry(run.client)
                        .or_insert_with(|| contributor.key.clone());
                }
                replayed.updates.push(update.clone());
                replayed.contributions.push(contributor.clone());
            }
            Record::Merge { update, base } => {
                if !update.is_empty() {
                    replayed.updates.push(update.clone());
                }
                replayed.base = base.clone();
            }
            Record::FlushIntent { text, old_hash } => {
                replayed.intent = Some((text.clone(), old_hash.clone()));
                covered = replayed.contributions.len();
            }
            Record::Flushed {
                hash,
                written,
                commit,
                writer,
            } => {
                // The base is the text handed over (T); a written text that
                // mdbase extended follows as a merge record, or is merged
                // from T by recovery when that record was lost, which the
                // hash of T (not of W) makes it see.
                replayed.base = match replayed.intent.take() {
                    Some((text, _)) => Base {
                        hash: file_hash(denormalize(&text, style).as_bytes()),
                        text,
                    },
                    None => Base {
                        hash: hash.clone(),
                        text: normalize(written.as_bytes())
                            .map_or_else(|_| String::new(), |normalized| normalized.text),
                    },
                };
                replayed
                    .contributions
                    .drain(..covered.min(replayed.contributions.len()));
                covered = 0;
                replayed.uncommitted = !commit;
                replayed.last_writer = Some(writer.clone());
            }
            Record::FlushAborted { .. } => {
                replayed.intent = None;
                covered = 0;
            }
        }
    }
    Ok(replayed)
}

/// How an unmatched flush intent was resolved (design §6.6 step 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    /// No intent was open.
    None,
    /// The file still has the old hash: the write did not happen.
    NotWritten,
    /// The file holds exactly the flushed text: the write happened.
    Written,
    /// The file holds something else: written and then changed, or never
    /// written because someone else changed it first. `written` says which
    /// the file's lines point to: whether it holds more of the lines the
    /// flush added and lacks more of those it removed than not. The base
    /// becomes the flushed text when written, else stays; the document's
    /// text is kept as a recovery record as well, in case the guess was
    /// wrong.
    Ambiguous { written: bool },
}

/// Resolves `replayed`'s open intent against the file's bytes, moving the
/// base where the intent says.
#[must_use]
pub fn resolve_intent(replayed: &mut Replayed, style: FileStyle, file: Option<&[u8]>) -> Intent {
    let (Some((text, old_hash)), Some(file)) = (replayed.intent.take(), file) else {
        return Intent::None;
    };
    if file_hash(file) == *old_hash {
        return Intent::NotWritten;
    }
    // The hash of T, so a file holding anything else is merged from T.
    let hash = file_hash(denormalize(&text, style).as_bytes());
    if file_hash(file) == hash {
        replayed.base = Base { hash, text };
        return Intent::Written;
    }
    let current = normalize(file).map_or_else(|_| String::new(), |normalized| normalized.text);
    let written = looks_written(&replayed.base.text, &text, &current);
    if written {
        replayed.base = Base { hash, text };
    }
    Intent::Ambiguous { written }
}

/// Whether `file` looks like `before` changed into `flushed` (and then
/// changed further) rather than `before` changed by someone else: it holds
/// more of the lines the flush added, and lacks more of those it removed,
/// than not. Ties count as written.
fn looks_written(before: &str, flushed: &str, file: &str) -> bool {
    fn lines(text: &str) -> HashMap<&str, isize> {
        let mut counts = HashMap::new();
        for line in text.split_inclusive('\n') {
            *counts.entry(line).or_insert(0) += 1;
        }
        counts
    }
    let (before, flushed, file) = (lines(before), lines(flushed), lines(file));
    let (mut written, mut not_written) = (0_isize, 0_isize);
    let keys: std::collections::BTreeSet<&str> =
        before.keys().chain(flushed.keys()).copied().collect();
    for line in keys {
        let change =
            flushed.get(line).copied().unwrap_or(0) - before.get(line).copied().unwrap_or(0);
        let held = file.get(line).copied().unwrap_or(0) - before.get(line).copied().unwrap_or(0);
        if change == 0 {
            continue;
        }
        // How far the file moved this line's count the flush's way.
        let toward = if change > 0 {
            held.clamp(0, change)
        } else {
            (-held).clamp(0, -change)
        };
        written += toward;
        not_written += change.abs() - toward;
    }
    written >= not_written
}

/// The outcome of [`recover`] and [`open`].
pub enum Opened {
    /// The document is live: drive the host, starting with these outputs.
    Live {
        host: Box<CollabHost>,
        outputs: Vec<Output>,
        how: Revival,
    },
    /// Another process (or document) holds the epoch's log.
    Locked { epoch: String },
    /// The log could not be read; it was moved to `collab/broken/` and its
    /// epoch ended with `flushed: false`.
    Broken { epoch: String, reason: String },
    /// The note's file is gone: the document's text became a recovery
    /// record and its epoch ended with `flushed: false`.
    Orphaned { epoch: String, record: String },
}

impl std::fmt::Debug for Opened {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Live { host, how, .. } => formatter
                .debug_struct("Live")
                .field("host", host)
                .field("how", how)
                .finish_non_exhaustive(),
            Self::Locked { epoch } => formatter
                .debug_struct("Locked")
                .field("epoch", epoch)
                .finish(),
            Self::Broken { epoch, reason } => formatter
                .debug_struct("Broken")
                .field("epoch", epoch)
                .field("reason", reason)
                .finish(),
            Self::Orphaned { epoch, record } => formatter
                .debug_struct("Orphaned")
                .field("epoch", epoch)
                .field("record", record)
                .finish(),
        }
    }
}

/// How a live document came to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Revival {
    Seeded,
    /// From a parked or crashed epoch's log.
    Recovered {
        intent: Intent,
        torn: bool,
    },
}

/// Recovers or revives `epoch`'s document at `params.path` from its log
/// (design §6.6). `params.bytes` is unused: the file is read through
/// `params.file`. The store must be in `params.store`.
///
/// # Errors
///
/// I/O errors of the store; a log that cannot be read is
/// [`Opened::Broken`], not an error.
pub fn recover(epoch: &str, params: HostParams) -> Result<Opened, AppError> {
    recover_or_return(epoch, params).map(|(opened, _)| opened)
}

/// [`recover`], handing `params` back when no host was made.
fn recover_or_return(
    epoch: &str,
    params: HostParams,
) -> Result<(Opened, Option<HostParams>), AppError> {
    let store = params
        .store
        .clone()
        .ok_or_else(|| AppError::operation("recovery needs the co-editing store"))?;
    let lock = match store.lock_epoch(epoch) {
        Ok(lock) => lock,
        Err(error) if error.code() == Some(STATE_LOCKED) => {
            return Ok((
                Opened::Locked {
                    epoch: epoch.to_string(),
                },
                Some(params),
            ))
        }
        Err(error) => return Err(error),
    };
    let Loaded {
        read,
        mut replayed,
        doc,
        style,
    } = match load(&store, epoch)? {
        Ok(loaded) => loaded,
        Err(reason) => {
            store.move_broken(epoch)?;
            store.update_index(|index| index.end(epoch, &params.path, false, now_unix_ms()))?;
            let opened = Opened::Broken {
                epoch: epoch.to_string(),
                reason,
            };
            return Ok((opened, Some(params)));
        }
    };
    let file = params.file.read().map_err(AppError::operation)?;
    let intent = resolve_intent(&mut replayed, style, file.as_deref());
    if matches!(intent, Intent::Ambiguous { .. }) {
        RecoveryRecord::new(
            &params.path,
            epoch,
            denormalize(doc.text(), style),
            contributor_names(&replayed),
            "ambiguous_flush",
        )
        .save(&store)?;
    }
    let Some(file) = file else {
        // Orphan (design §9.4): nobody is connected to recreate the note, so
        // the text is kept as a recovery record and the epoch ends.
        let record = keep_and_end(
            &store,
            &params.path,
            epoch,
            &doc,
            style,
            &replayed,
            "orphaned",
        )?;
        drop(lock);
        return Ok((
            Opened::Orphaned {
                epoch: epoch.to_string(),
                record: record.id,
            },
            Some(params),
        ));
    };
    if let Err(error) = normalize(&file) {
        // Not co-editable any more: keep the text, end the epoch.
        let record = keep_and_end(
            &store,
            &params.path,
            epoch,
            &doc,
            style,
            &replayed,
            "not_coeditable",
        )?;
        return Err(AppError::operation_with_code(
            "not_coeditable",
            format!(
                "{error}; the co-edited text was kept as recovery record {}",
                record.id
            ),
        ));
    }
    let loaded = Loaded {
        read,
        replayed,
        doc,
        style,
    };
    go_live(&store, lock, loaded, intent, params).map(|opened| (opened, None))
}

/// A log read, replayed and rebuilt.
struct Loaded {
    read: ReadLog,
    replayed: Replayed,
    doc: CollabDoc,
    style: FileStyle,
}

/// Continues the log under a new run and hands the document to a host
/// (design §6.6 steps 3–4).
fn go_live(
    store: &CollabStore,
    lock: crate::state_lock::StateLock,
    loaded: Loaded,
    intent: Intent,
    params: HostParams,
) -> Result<Opened, AppError> {
    let epoch = loaded.read.header.epoch.clone();
    let Loaded {
        read,
        replayed,
        doc,
        style,
    } = loaded;
    let mut log = CollabLog::resume(store, lock, &read)?;
    let run = doc.run_client();
    let mut records = vec![Record::Run { client: run }];
    if intent != Intent::None {
        // The intent is settled now, so a later replay never resolves it
        // again against a file that has moved on.
        records.push(Record::FlushAborted {
            reason: format!("settled by recovery: {intent:?}"),
        });
        if matches!(
            intent,
            Intent::Written | Intent::Ambiguous { written: true }
        ) {
            records.push(Record::Merge {
                update: Vec::new(),
                base: replayed.base.clone(),
            });
        }
    }
    records
        .iter()
        .try_for_each(|record| log.append(record))
        .and_then(|()| log.sync())
        .map_err(AppError::operation)?;
    store.update_index(|index| index.set(&params.path, &epoch, EpochState::Live, now_unix_ms()))?;
    let mut runs = replayed.runs.clone();
    runs.push(run);
    let now = params.now;
    let restored = Restored {
        doc,
        base: replayed.base,
        style,
        contributions: replayed.contributions,
        owners: replayed.owners,
        runs,
        uncommitted: replayed.uncommitted,
        last_writer: replayed.last_writer,
    };
    let mut host = CollabHost::assemble(params, restored, Some(log));
    let outputs = host.recovered(now);
    Ok(Opened::Live {
        host: Box::new(host),
        outputs,
        how: Revival::Recovered {
            intent,
            torn: read.torn,
        },
    })
}

/// Reads, replays and rebuilds `epoch`'s log; the inner error says why the
/// log is broken.
fn load(store: &CollabStore, epoch: &str) -> Result<Result<Loaded, String>, AppError> {
    let read = match read_log(&store.log_path(epoch)) {
        Ok(read) => read,
        Err(LogError::Broken(reason)) => return Ok(Err(reason)),
        Err(LogError::Io(error)) => return Err(AppError::operation(error)),
    };
    if read.header.epoch != epoch {
        return Ok(Err(format!("the log names epoch {}", read.header.epoch)));
    }
    let Ok(parsed_epoch) = epoch.parse::<Ulid>() else {
        return Ok(Err("the epoch is not a ULID".into()));
    };
    let replayed = match replay(&read) {
        Ok(replayed) => replayed,
        Err(reason) => return Ok(Err(reason)),
    };
    let style = FileStyle {
        bom: read.header.bom,
        crlf: read.header.crlf,
    };
    Ok(rebuild(parsed_epoch, &replayed).map(|doc| Loaded {
        read,
        replayed,
        doc,
        style,
    }))
}

/// The contributors since the last flush, most recent first, each once.
fn contributor_names(replayed: &Replayed) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for principal in replayed.contributions.iter().rev() {
        if !names.contains(&principal.name) {
            names.push(principal.name.clone());
        }
    }
    names
}

/// Keeps a document that cannot go live as a recovery record, ends its
/// epoch unflushed and deletes its log.
fn keep_and_end(
    store: &CollabStore,
    path: &str,
    epoch: &str,
    doc: &CollabDoc,
    style: FileStyle,
    replayed: &Replayed,
    reason: &str,
) -> Result<RecoveryRecord, AppError> {
    let record = RecoveryRecord::new(
        path,
        epoch,
        denormalize(doc.text(), style),
        contributor_names(replayed),
        reason,
    );
    record.save(store)?;
    store.update_index(|index| index.end(epoch, path, false, now_unix_ms()))?;
    store.remove_log(epoch)?;
    Ok(record)
}

/// Rebuilds the document under a fresh run client id that no run of the
/// epoch and no client in its state ever used (review A5).
fn rebuild(epoch: Ulid, replayed: &Replayed) -> Result<CollabDoc, String> {
    let mut avoid = replayed.runs.clone();
    avoid.extend(replayed.owners.keys().copied());
    loop {
        let run = random_client_id(&avoid);
        let doc = CollabDoc::resume(epoch, run, &replayed.updates)
            .map_err(|error| format!("a logged update does not apply: {error}"))?;
        if doc.has_pending() {
            return Err("the logged updates leave gaps".into());
        }
        if doc.clock(run) == 0 {
            return Ok(doc);
        }
        avoid.push(run);
    }
}

/// Opens the document of `params.path` (design §6.1 step 2): revives its
/// parked epoch or recovers its live one if the index has one, else seeds a
/// new epoch. The caller holds the note's session claim. A broken log or an
/// orphan leaves the way free for a fresh seed, which follows at once.
///
/// # Errors
///
/// [`OpenError::NotCoeditable`] for a file that cannot be co-edited,
/// [`OpenError::Store`] for store failures and a full quota.
pub fn open(params: HostParams) -> Result<Opened, OpenError> {
    let store = params
        .store
        .clone()
        .ok_or_else(|| AppError::operation("opening needs the co-editing store"))?;
    let existing = store
        .index()?
        .paths
        .get(&params.path)
        .map(|entry| entry.epoch.clone());
    let params = match existing {
        Some(epoch) => match recover_or_return(&epoch, params)? {
            (Opened::Broken { .. } | Opened::Orphaned { .. }, Some(params)) => params,
            (other, _) => return Ok(other),
        },
        None => params,
    };
    if store.usage_bytes() >= params.settings.max_store_bytes {
        return Err(OpenError::Store(AppError::operation_with_code(
            "collab_busy",
            "co-editing logs and recovery records fill this vault's quota; see `vulcan doctor`",
        )));
    }
    let bytes = params
        .file
        .read()
        .map_err(AppError::operation)?
        .ok_or_else(|| AppError::operation_with_code("not_found", "the note does not exist"))?;
    let params = HostParams { bytes, ..params };
    let host = CollabHost::new(params)?;
    Ok(Opened::Live {
        host: Box::new(host),
        outputs: Vec::new(),
        how: Revival::Seeded,
    })
}

/// A log that needs recovery when a listener starts serving the vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub epoch: String,
    pub path: String,
}

/// The epochs a starting listener recovers (design §6.6): every live epoch
/// in the index, and logs the index does not know (a crash between writing
/// a new log and indexing it), by the path in their header. Logs of ended
/// epochs are deleted.
///
/// # Errors
///
/// I/O errors.
pub fn pending(store: &CollabStore) -> Result<Vec<Pending>, AppError> {
    let index = store.index()?;
    let mut pending: Vec<Pending> = index
        .paths
        .iter()
        .filter(|(_, entry)| entry.state == EpochState::Live)
        .map(|(path, entry)| Pending {
            epoch: entry.epoch.clone(),
            path: path.clone(),
        })
        .collect();
    for name in list_files(&store.root().join("epochs"), "ylog")? {
        let epoch = name.trim_end_matches(".ylog").to_string();
        if index.find(&epoch).is_some() {
            continue;
        }
        if index.ended.contains_key(&epoch) {
            if let Ok(lock) = store.lock_epoch(&epoch) {
                let _ = store.remove_log(&epoch);
                drop(lock);
            }
            continue;
        }
        if let Ok(read) = read_log(&store.log_path(&epoch)) {
            pending.push(Pending {
                epoch,
                path: read.header.path,
            });
        }
    }
    Ok(pending)
}

/// Ends parked epochs older than `retention_ms` with `flushed: true` and
/// deletes their logs (design §6.4); skips any whose lock is held.
/// Returns the expired epochs.
///
/// # Errors
///
/// I/O errors of the index.
pub fn expire_parked(store: &CollabStore, retention_ms: u64) -> Result<Vec<String>, AppError> {
    let now_ms = now_unix_ms();
    let index = store.index()?;
    let mut expired = Vec::new();
    for (path, entry) in &index.paths {
        if entry.state != EpochState::Parked || now_ms.saturating_sub(entry.since_ms) < retention_ms
        {
            continue;
        }
        let Ok(lock) = store.lock_epoch(&entry.epoch) else {
            continue;
        };
        store.update_index(|index| {
            // Only if nobody revived it meanwhile.
            if index
                .paths
                .get(path)
                .is_some_and(|now| now.epoch == entry.epoch && now.state == EpochState::Parked)
            {
                index.end(&entry.epoch, path, true, now_ms);
            }
        })?;
        store.remove_log(&entry.epoch)?;
        drop(lock);
        expired.push(entry.epoch.clone());
    }
    Ok(expired)
}

/// A document's text kept because it could not reach the file (design
/// §9.4): an orphan, an unflushed document past its retention, a deleted
/// note, or a flush recovery could not place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryRecord {
    pub id: String,
    pub path: String,
    pub epoch: String,
    /// The text as the file would hold it (its line endings and BOM).
    pub text: String,
    /// Who contributed since the last flush, most recent first.
    pub contributors: Vec<String>,
    pub created_ms: u64,
    pub reason: String,
}

impl RecoveryRecord {
    #[must_use]
    pub fn new(
        path: &str,
        epoch: &str,
        text: String,
        contributors: Vec<String>,
        reason: &str,
    ) -> Self {
        Self {
            id: Ulid::new().to_string(),
            path: path.to_string(),
            epoch: epoch.to_string(),
            text,
            contributors,
            created_ms: now_unix_ms(),
            reason: reason.to_string(),
        }
    }

    /// Writes the record to `collab/recovery/<id>.json`.
    ///
    /// # Errors
    ///
    /// I/O errors.
    pub fn save(&self, store: &CollabStore) -> Result<(), AppError> {
        let bytes = serde_json::to_vec_pretty(self).map_err(AppError::operation)?;
        durable_file::replace(&record_path(store, &self.id), &bytes)
    }
}

fn record_path(store: &CollabStore, id: &str) -> PathBuf {
    store.recovery_dir().join(format!("{id}.json"))
}

/// A recovery record without its text, as listings show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecoverySummary {
    pub id: String,
    pub path: String,
    pub epoch: String,
    pub reason: String,
    pub created_ms: u64,
    pub bytes: usize,
    pub contributors: Vec<String>,
}

impl From<&RecoveryRecord> for RecoverySummary {
    fn from(record: &RecoveryRecord) -> Self {
        Self {
            id: record.id.clone(),
            path: record.path.clone(),
            epoch: record.epoch.clone(),
            reason: record.reason.clone(),
            created_ms: record.created_ms,
            bytes: record.text.len(),
            contributors: record.contributors.clone(),
        }
    }
}

/// Every recovery record, oldest first.
///
/// # Errors
///
/// I/O errors and unreadable records.
pub fn list_recoveries(store: &CollabStore) -> Result<Vec<RecoveryRecord>, AppError> {
    let mut records = Vec::new();
    for name in list_files(&store.recovery_dir(), "json")? {
        records.push(load_recovery(store, name.trim_end_matches(".json"))?);
    }
    records.sort_by(|left, right| (left.created_ms, &left.id).cmp(&(right.created_ms, &right.id)));
    Ok(records)
}

/// One recovery record.
///
/// # Errors
///
/// `not_found` for an unknown id; I/O errors.
pub fn load_recovery(store: &CollabStore, id: &str) -> Result<RecoveryRecord, AppError> {
    if id.parse::<Ulid>().is_err() {
        return Err(AppError::operation_with_code(
            "not_found",
            format!("no recovery record `{id}`"),
        ));
    }
    let bytes = std::fs::read(record_path(store, id)).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            AppError::operation_with_code("not_found", format!("no recovery record `{id}`"))
        } else {
            AppError::operation(error)
        }
    })?;
    serde_json::from_slice(&bytes).map_err(AppError::operation)
}

/// What restoring a recovery record did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RestoreReport {
    pub id: String,
    /// Where the text went: the record's path when it is free, else a copy
    /// beside it.
    pub path: String,
    /// `path` is the record's own path.
    pub original_path: bool,
    pub dry_run: bool,
}

/// Restores a recovery record as a note through the note-create workflow
/// (under `permission_profile`), at its path when no note is there, else as
/// `<name> (recovered <date>).md` beside it; then deletes the record.
///
/// # Errors
///
/// `not_found` for an unknown id; the create workflow's errors.
pub fn restore_recovery(
    paths: &VaultPaths,
    store: &CollabStore,
    id: &str,
    permission_profile: Option<&str>,
    dry_run: bool,
) -> Result<RestoreReport, AppError> {
    let record = load_recovery(store, id)?;
    let original_free = !paths.vault_root().join(&record.path).exists();
    let target = if original_free {
        record.path.clone()
    } else {
        free_copy_path(paths, &record.path, record.created_ms)
    };
    if !dry_run {
        let body = record.text.strip_prefix('\u{feff}').unwrap_or(&record.text);
        crate::notes::apply_note_create(
            paths,
            &crate::notes::NoteCreateRequest {
                path: target.clone(),
                template: None,
                frontmatter: None,
                body: body.to_string(),
            },
            permission_profile,
            vulcan_core::Verbosity::Quiet,
        )?;
        durable_file::remove(&record_path(store, id))?;
    }
    Ok(RestoreReport {
        id: record.id,
        path: target,
        original_path: original_free,
        dry_run,
    })
}

fn free_copy_path(paths: &VaultPaths, path: &str, created_ms: u64) -> String {
    let date = jiff::Timestamp::from_millisecond(i64::try_from(created_ms).unwrap_or(0))
        .map_or_else(
            |_| String::new(),
            |timestamp| timestamp.strftime("%Y-%m-%d").to_string(),
        );
    let stem = path.strip_suffix(".md").unwrap_or(path);
    (1..1000)
        .map(|attempt| {
            if attempt == 1 {
                format!("{stem} (recovered {date}).md")
            } else {
                format!("{stem} (recovered {date} {attempt}).md")
            }
        })
        .find(|candidate| !paths.vault_root().join(candidate).exists())
        .unwrap_or_else(|| format!("{stem} (recovered {}).md", Ulid::new()))
}

/// Deletes a recovery record.
///
/// # Errors
///
/// `not_found` for an unknown id; I/O errors.
pub fn discard_recovery(
    store: &CollabStore,
    id: &str,
    dry_run: bool,
) -> Result<RecoverySummary, AppError> {
    let record = load_recovery(store, id)?;
    if !dry_run {
        durable_file::remove(&record_path(store, id))?;
    }
    Ok(RecoverySummary::from(&record))
}

/// Whether `bytes` could be co-edited at all, for callers that want to
/// answer before opening.
///
/// # Errors
///
/// As [`normalize`].
pub fn check_coeditable(bytes: &[u8], max_note_bytes: usize) -> Result<(), NotCoeditable> {
    let normalized = normalize(bytes)?;
    if normalized.text.len() > max_note_bytes {
        return Err(NotCoeditable::TooLarge {
            bytes: normalized.text.len(),
            max: max_note_bytes,
        });
    }
    Ok(())
}
