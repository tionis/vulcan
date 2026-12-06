//! Where hub records live: the [`HubStreamStore`] interface, modelled on
//! `PicoMQ` streams, and the default local append-only log.
//!
//! Sequences start at 0, are dense and never change; an append is
//! acknowledged only once durable; reads page forward. There is no keyed
//! compaction: the index folds latest-per-key state itself.

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use fs2::FileExt;
use ulid::Ulid;

use super::record::HubRecord;
use super::HubError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppendAck {
    /// The sequence of the first appended record.
    pub start: u64,
    /// The next free sequence after the append.
    pub next: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReadBatch {
    /// `(sequence, record)` in order.
    pub records: Vec<(u64, HubRecord)>,
    /// Where the next read starts.
    pub next: u64,
    /// Whether the read reached the tail.
    pub up_to_date: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamBounds {
    /// The first retained sequence.
    pub start: u64,
    /// The next free sequence.
    pub next: u64,
}

pub trait HubStreamStore: Send + Sync {
    /// Appends records in order once they are durable.
    fn append(&self, records: &[HubRecord]) -> Result<AppendAck, HubError>;
    /// Records from `from` (inclusive), at most `limit`. A `from` below the
    /// first retained sequence is an error ([`HubError::Trimmed`]).
    fn read(&self, from: u64, limit: usize) -> Result<ReadBatch, HubError>;
    fn bounds(&self) -> Result<StreamBounds, HubError>;
    /// A stable identifier of this stream; a different value means a
    /// different stream, and indexes built from the old one are discarded.
    fn identity(&self) -> String;
}

const LOG_FILE: &str = "stream.jsonl";
const OFFSETS_FILE: &str = "stream.offsets";
const ID_FILE: &str = "stream.id";
const LOCK_FILE: &str = "stream.lock";
/// The longest record line the local log accepts.
const MAX_RECORD_BYTES: usize = 1024 * 1024;

/// The default store: an append-only JSON Lines file in the vault's
/// device-local state directory, with a sidecar of record offsets.
#[derive(Debug, Clone)]
pub struct LocalLogStore {
    directory: PathBuf,
    identity: String,
}

impl LocalLogStore {
    /// Opens (creating when missing) the log in `directory`, repairing a
    /// torn tail left by a crash mid-append.
    pub fn open(directory: impl Into<PathBuf>) -> Result<Self, HubError> {
        let directory = directory.into();
        fs::create_dir_all(&directory).map_err(|error| io_error(&directory, &error))?;
        let lock = lock_file(&directory)?;
        lock.lock_exclusive()
            .map_err(|error| io_error(&directory, &error))?;
        let id_path = directory.join(ID_FILE);
        let created = match fs::read_to_string(&id_path) {
            Ok(text) => text.trim().to_string(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let id = Ulid::new().to_string();
                write_synced(&id_path, id.as_bytes())?;
                id
            }
            Err(error) => return Err(io_error(&id_path, &error)),
        };
        repair(&directory)?;
        drop(lock);
        Ok(Self {
            identity: format!("local:{created}"),
            directory,
        })
    }

    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    fn offsets(&self) -> Result<Vec<u64>, HubError> {
        read_offsets(&self.directory)
    }
}

impl HubStreamStore for LocalLogStore {
    fn append(&self, records: &[HubRecord]) -> Result<AppendAck, HubError> {
        let lock = lock_file(&self.directory)?;
        lock.lock_exclusive()
            .map_err(|error| io_error(&self.directory, &error))?;
        let log_path = self.directory.join(LOG_FILE);
        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(|error| io_error(&log_path, &error))?;
        let mut offset = log
            .seek(SeekFrom::End(0))
            .map_err(|error| io_error(&log_path, &error))?;
        let start = self.offsets()?.len() as u64;
        let mut lines = Vec::new();
        let mut offsets = Vec::new();
        for record in records {
            let mut line = serde_json::to_vec(record)
                .map_err(|error| HubError::Internal(error.to_string()))?;
            if line.len() > MAX_RECORD_BYTES {
                return Err(HubError::Invalid(format!(
                    "a hub record may be at most {MAX_RECORD_BYTES} bytes"
                )));
            }
            line.push(b'\n');
            offsets.extend_from_slice(&offset.to_le_bytes());
            offset += line.len() as u64;
            lines.extend_from_slice(&line);
        }
        // The log first, then the offsets: a record is part of the stream
        // once its offset is, and a crash between the two leaves a tail that
        // the next open truncates (it was never acknowledged).
        log.write_all(&lines)
            .and_then(|()| log.sync_data())
            .map_err(|error| io_error(&log_path, &error))?;
        let offsets_path = self.directory.join(OFFSETS_FILE);
        let mut index = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&offsets_path)
            .map_err(|error| io_error(&offsets_path, &error))?;
        index
            .write_all(&offsets)
            .and_then(|()| index.sync_data())
            .map_err(|error| io_error(&offsets_path, &error))?;
        Ok(AppendAck {
            start,
            next: start + records.len() as u64,
        })
    }

    fn read(&self, from: u64, limit: usize) -> Result<ReadBatch, HubError> {
        let offsets = self.offsets()?;
        let next_free = offsets.len() as u64;
        if from >= next_free || limit == 0 {
            return Ok(ReadBatch {
                records: Vec::new(),
                next: from,
                up_to_date: from >= next_free,
            });
        }
        let log_path = self.directory.join(LOG_FILE);
        let mut log = File::open(&log_path).map_err(|error| io_error(&log_path, &error))?;
        let first = usize::try_from(from).unwrap_or(usize::MAX);
        let last = first.saturating_add(limit).min(offsets.len());
        log.seek(SeekFrom::Start(offsets[first]))
            .map_err(|error| io_error(&log_path, &error))?;
        let mut reader = BufReader::new(log);
        let mut records = Vec::with_capacity(last - first);
        for sequence in first..last {
            let mut line = String::new();
            reader
                .read_line(&mut line)
                .map_err(|error| io_error(&log_path, &error))?;
            let record: HubRecord = serde_json::from_str(line.trim_end()).map_err(|error| {
                HubError::Store(format!(
                    "{} record {sequence} is not a hub record: {error}",
                    log_path.display()
                ))
            })?;
            records.push((sequence as u64, record));
        }
        Ok(ReadBatch {
            records,
            next: last as u64,
            up_to_date: last as u64 >= next_free,
        })
    }

    fn bounds(&self) -> Result<StreamBounds, HubError> {
        Ok(StreamBounds {
            start: 0,
            next: self.offsets()?.len() as u64,
        })
    }

    fn identity(&self) -> String {
        self.identity.clone()
    }
}

fn lock_file(directory: &Path) -> Result<File, HubError> {
    let path = directory.join(LOCK_FILE);
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|error| io_error(&path, &error))
}

fn read_offsets(directory: &Path) -> Result<Vec<u64>, HubError> {
    let path = directory.join(OFFSETS_FILE);
    let mut bytes = Vec::new();
    match File::open(&path) {
        Ok(mut file) => {
            file.read_to_end(&mut bytes)
                .map_err(|error| io_error(&path, &error))?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(io_error(&path, &error)),
    }
    Ok(bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|chunk| u64::from_le_bytes(*chunk))
        .collect())
}

/// Truncates what a crash left after the last acknowledged record: a partial
/// offset entry, and log bytes past the end of the last indexed line.
fn repair(directory: &Path) -> Result<(), HubError> {
    let offsets_path = directory.join(OFFSETS_FILE);
    if let Ok(metadata) = fs::metadata(&offsets_path) {
        let whole = metadata.len() - metadata.len() % 8;
        if whole != metadata.len() {
            truncate(&offsets_path, whole)?;
        }
    }
    let offsets = read_offsets(directory)?;
    let log_path = directory.join(LOG_FILE);
    let Ok(metadata) = fs::metadata(&log_path) else {
        if offsets.is_empty() {
            return Ok(());
        }
        return Err(HubError::Store(format!(
            "{} is missing but {} lists records",
            log_path.display(),
            offsets_path.display()
        )));
    };
    let end = match offsets.last() {
        None => 0,
        Some(&last) => {
            let mut log = File::open(&log_path).map_err(|error| io_error(&log_path, &error))?;
            log.seek(SeekFrom::Start(last))
                .map_err(|error| io_error(&log_path, &error))?;
            let mut line = Vec::new();
            BufReader::new(log)
                .read_until(b'\n', &mut line)
                .map_err(|error| io_error(&log_path, &error))?;
            if line.last() != Some(&b'\n') {
                return Err(HubError::Store(format!(
                    "{}: the last acknowledged record is incomplete",
                    log_path.display()
                )));
            }
            last + line.len() as u64
        }
    };
    if metadata.len() > end {
        truncate(&log_path, end)?;
    }
    Ok(())
}

fn truncate(path: &Path, length: u64) -> Result<(), HubError> {
    let file = OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|error| io_error(path, &error))?;
    file.set_len(length)
        .and_then(|()| file.sync_data())
        .map_err(|error| io_error(path, &error))
}

fn write_synced(path: &Path, bytes: &[u8]) -> Result<(), HubError> {
    let mut file = File::create(path).map_err(|error| io_error(path, &error))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| io_error(path, &error))
}

fn io_error(path: &Path, error: &std::io::Error) -> HubError {
    HubError::Store(format!("{}: {error}", path.display()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::hub::record::{GrantNamedData, TYPE_GRANT_NAMED};

    pub(crate) fn record(name: &str) -> HubRecord {
        HubRecord::new(
            TYPE_GRANT_NAMED,
            None,
            &GrantNamedData {
                grant_key: "k".to_string(),
                name: name.to_string(),
            },
            jiff::Timestamp::UNIX_EPOCH,
        )
        .unwrap()
    }

    /// The contract every store implements; run against each adapter.
    pub(crate) fn store_contract(store: &dyn HubStreamStore) {
        assert_eq!(store.bounds().unwrap(), StreamBounds { start: 0, next: 0 });
        let empty = store.read(0, 10).unwrap();
        assert!(empty.records.is_empty());
        assert!(empty.up_to_date);

        let ack = store.append(&[record("a"), record("b")]).unwrap();
        assert_eq!(ack, AppendAck { start: 0, next: 2 });
        let ack = store.append(&[record("c")]).unwrap();
        assert_eq!(ack, AppendAck { start: 2, next: 3 });
        assert_eq!(store.bounds().unwrap().next, 3);

        let first = store.read(0, 2).unwrap();
        assert_eq!(first.records.len(), 2);
        assert_eq!(first.records[0].0, 0);
        assert_eq!(first.next, 2);
        assert!(!first.up_to_date);
        let rest = store.read(first.next, 10).unwrap();
        assert_eq!(rest.records.len(), 1);
        assert_eq!(rest.records[0].0, 2);
        assert_eq!(rest.records[0].1.data["name"], "c");
        assert!(rest.up_to_date);
        let past = store.read(10, 10).unwrap();
        assert!(past.records.is_empty());
        assert!(past.up_to_date);
        assert!(!store.identity().is_empty());
    }

    #[test]
    fn local_log_meets_the_store_contract() {
        let temporary = tempfile::tempdir().unwrap();
        let store = LocalLogStore::open(temporary.path().join("hub")).unwrap();
        store_contract(&store);
        let reopened = LocalLogStore::open(store.directory()).unwrap();
        assert_eq!(reopened.identity(), store.identity());
        assert_eq!(reopened.bounds().unwrap().next, 3);
        let other = LocalLogStore::open(temporary.path().join("other")).unwrap();
        assert_ne!(other.identity(), store.identity());
    }

    #[test]
    fn local_log_drops_a_torn_tail() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("hub");
        let store = LocalLogStore::open(&directory).unwrap();
        store.append(&[record("a")]).unwrap();
        // A crash after writing the log line but before its offset, and a
        // half-written second line.
        let mut log = OpenOptions::new()
            .append(true)
            .open(directory.join(LOG_FILE))
            .unwrap();
        log.write_all(b"{\"unacknowledged\":true}\n{\"half")
            .unwrap();
        let mut offsets = OpenOptions::new()
            .append(true)
            .open(directory.join(OFFSETS_FILE))
            .unwrap();
        offsets.write_all(&[1, 2, 3]).unwrap();
        drop((log, offsets));

        let store = LocalLogStore::open(&directory).unwrap();
        assert_eq!(store.bounds().unwrap().next, 1);
        store.append(&[record("b")]).unwrap();
        let batch = store.read(0, 10).unwrap();
        let names: Vec<_> = batch
            .records
            .iter()
            .map(|(_, record)| record.data["name"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(names, ["a", "b"]);
    }
}
