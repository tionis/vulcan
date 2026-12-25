//! The derived, device-local replica of one reference source (a calendar or
//! contact source; `vulcan-app` fills it, queries read it).
//!
//! One SQLite file per source under [`VaultPaths::pim_replica_dir`], separate
//! from `cache.db`. It holds raw resource bytes and refresh metadata, and
//! nothing durable: deleting it is always safe, and the next refresh fetches
//! everything again. An unreadable or unsupported file is therefore replaced
//! rather than migrated.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::VaultPaths;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};

/// A replica could not be opened, read, or written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplicaError(String);

impl ReplicaError {
    fn from_display(error: impl std::fmt::Display) -> Self {
        Self(error.to_string())
    }
}

impl std::fmt::Display for ReplicaError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ReplicaError {}

/// Creates `path` if needed and makes it readable by its owner only:
/// replicas hold private calendar and contact data.
#[cfg(unix)]
fn restrict_to_owner(path: &Path) -> Result<(), ReplicaError> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .map_err(ReplicaError::from_display)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(ReplicaError::from_display)
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)] // One fallible contract across platforms.
fn restrict_to_owner(path: &Path) -> Result<(), ReplicaError> {
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map(|_| ())
        .map_err(ReplicaError::from_display)
}

const SCHEMA_VERSION: i64 = 1;

/// Metadata keys.
pub mod meta {
    /// The connector that filled the replica.
    pub const CONNECTOR: &str = "connector";
    /// Digest of the endpoint the replica came from; a change refetches everything.
    pub const ENDPOINT: &str = "endpoint";
    pub const ETAG: &str = "etag";
    pub const LAST_MODIFIED: &str = "last_modified";
    pub const SYNC_TOKEN: &str = "sync_token";
    pub const CTAG: &str = "ctag";
    /// The DAV collection URL found by discovery.
    pub const COLLECTION: &str = "collection";
    /// Unix seconds of the last full href and `ETag` listing.
    pub const RECONCILED: &str = "reconciled_unix_seconds";
    /// The vCard version requested from an address book, pinned on first sync.
    pub const VCARD_VERSION: &str = "vcard_version";
    /// Unix seconds of the last successful refresh.
    pub const REFRESHED: &str = "refreshed_unix_seconds";
    /// Unix seconds of the last refresh attempt, successful or not.
    pub const ATTEMPTED: &str = "attempted_unix_seconds";
    /// The last refresh error, already free of URLs and credentials.
    pub const LAST_ERROR: &str = "last_error";
    /// The replica's generation: it increases with every refresh that changed
    /// something, and never goes backwards, even across a replaced file.
    pub const GENERATION: &str = "generation";
    /// Unix seconds of the last refresh whose delta was a baseline (a first
    /// load, a full resync, a replaced replica): what was due before it is
    /// not news, so reminders that came due earlier are not sent.
    pub const BASELINE: &str = "baseline_unix_seconds";
}

/// One stored resource: a whole feed body, or one DAV object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    pub href: String,
    pub etag: Option<String>,
    pub body: Vec<u8>,
}

pub struct Replica {
    connection: Connection,
    /// Set when this handle rebuilt the replica (a replaced file, another
    /// endpoint, a full resync), so the refresh's delta is a baseline.
    baseline: bool,
}

/// The replica file of source `name`.
#[must_use]
pub fn replica_path(paths: &VaultPaths, name: &str) -> PathBuf {
    paths.pim_replica_dir().join(format!("{name}.sqlite"))
}

impl Replica {
    /// Opens the replica for writing, creating it, or replacing a file that is
    /// unreadable or from another schema version.
    pub fn open(path: &Path) -> Result<Self, ReplicaError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(ReplicaError::from_display)?;
        }
        if let Ok(replica) = Self::open_existing(path) {
            return Ok(replica);
        }
        // A replaced replica carries the old generation forward, when the old
        // file can still be read, so consumers never see the counter go back.
        let previous = previous_generation(path);
        remove_replica_files(path)?;
        let mut replica = Self::open_existing(path)?;
        replica.baseline = true;
        if previous > 0 {
            replica.set_generation(previous + 1)?;
        }
        Ok(replica)
    }

    fn open_existing(path: &Path) -> Result<Self, ReplicaError> {
        restrict_to_owner(path)?;
        let connection = Connection::open(path).map_err(ReplicaError::from_display)?;
        connection
            .busy_timeout(Duration::from_secs(10))
            .map_err(ReplicaError::from_display)?;
        let version: i64 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(ReplicaError::from_display)?;
        if version != 0 && version != SCHEMA_VERSION {
            return Err(ReplicaError::from_display(format!(
                "unsupported replica schema version {version}"
            )));
        }
        connection
            .execute_batch(&format!(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE IF NOT EXISTS meta (
                     key TEXT PRIMARY KEY,
                     value TEXT NOT NULL
                 ) WITHOUT ROWID;
                 CREATE TABLE IF NOT EXISTS resources (
                     href TEXT PRIMARY KEY,
                     etag TEXT,
                     body BLOB NOT NULL
                 ) WITHOUT ROWID;
                 PRAGMA user_version = {SCHEMA_VERSION};"
            ))
            .map_err(ReplicaError::from_display)?;
        Ok(Self {
            connection,
            baseline: false,
        })
    }

    /// Marks this refresh as rebuilding the replica: its delta is a baseline.
    pub fn mark_baseline(&mut self) {
        self.baseline = true;
    }

    /// Whether this handle rebuilt the replica since it was opened.
    #[must_use]
    pub fn is_baseline(&self) -> bool {
        self.baseline
    }

    /// The replica's generation; zero until something was stored.
    pub fn generation(&self) -> Result<u64, ReplicaError> {
        Ok(self
            .meta(meta::GENERATION)?
            .and_then(|value| value.parse().ok())
            .unwrap_or(0))
    }

    pub fn set_generation(&self, generation: u64) -> Result<(), ReplicaError> {
        self.set_meta(meta::GENERATION, Some(&generation.to_string()))
    }

    /// Opens an existing replica without creating or changing anything.
    /// A missing, unreadable or foreign file reads as no replica.
    #[must_use]
    pub fn open_read_only(path: &Path) -> Option<Self> {
        if !path.is_file() {
            return None;
        }
        let connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()?;
        connection.busy_timeout(Duration::from_secs(10)).ok()?;
        let version: i64 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .ok()?;
        (version == SCHEMA_VERSION).then_some(Self {
            connection,
            baseline: false,
        })
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>, ReplicaError> {
        self.connection
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()
            .map_err(ReplicaError::from_display)
    }

    pub fn set_meta(&self, key: &str, value: Option<&str>) -> Result<(), ReplicaError> {
        match value {
            Some(value) => self.connection.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![key, value],
            ),
            None => self
                .connection
                .execute("DELETE FROM meta WHERE key = ?1", [key]),
        }
        .map_err(ReplicaError::from_display)?;
        Ok(())
    }

    /// Replaces every resource and the given metadata in one transaction, so a
    /// reader sees either the old or the new state, never a mix.
    pub fn replace_all(
        &mut self,
        resources: &[Resource],
        meta: &[(&str, Option<&str>)],
    ) -> Result<(), ReplicaError> {
        self.write(true, resources, &[], meta)
    }

    /// Upserts and deletes resources and writes metadata in one transaction.
    pub fn apply_changes(
        &mut self,
        upserts: &[Resource],
        deletes: &[String],
        meta: &[(&str, Option<&str>)],
    ) -> Result<(), ReplicaError> {
        self.write(false, upserts, deletes, meta)
    }

    fn write(
        &mut self,
        clear: bool,
        upserts: &[Resource],
        deletes: &[String],
        meta: &[(&str, Option<&str>)],
    ) -> Result<(), ReplicaError> {
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(ReplicaError::from_display)?;
        if clear {
            transaction
                .execute("DELETE FROM resources", [])
                .map_err(ReplicaError::from_display)?;
        }
        for href in deletes {
            transaction
                .execute("DELETE FROM resources WHERE href = ?1", [href])
                .map_err(ReplicaError::from_display)?;
        }
        for resource in upserts {
            transaction
                .execute(
                    "INSERT INTO resources (href, etag, body) VALUES (?1, ?2, ?3)
                     ON CONFLICT (href) DO UPDATE SET etag = excluded.etag, body = excluded.body",
                    params![resource.href, resource.etag, resource.body],
                )
                .map_err(ReplicaError::from_display)?;
        }
        for (key, value) in meta {
            match value {
                Some(value) => transaction.execute(
                    "INSERT INTO meta (key, value) VALUES (?1, ?2)
                     ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                    params![key, value],
                ),
                None => transaction.execute("DELETE FROM meta WHERE key = ?1", [key]),
            }
            .map_err(ReplicaError::from_display)?;
        }
        transaction.commit().map_err(ReplicaError::from_display)
    }

    /// Every stored href with its `ETag`.
    pub fn etags(
        &self,
    ) -> Result<std::collections::BTreeMap<String, Option<String>>, ReplicaError> {
        let mut statement = self
            .connection
            .prepare("SELECT href, etag FROM resources")
            .map_err(ReplicaError::from_display)?;
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(ReplicaError::from_display)?;
        rows.collect::<Result<_, _>>()
            .map_err(ReplicaError::from_display)
    }

    pub fn resources(&self) -> Result<Vec<Resource>, ReplicaError> {
        let mut statement = self
            .connection
            .prepare("SELECT href, etag, body FROM resources ORDER BY href")
            .map_err(ReplicaError::from_display)?;
        let rows = statement
            .query_map([], |row| {
                Ok(Resource {
                    href: row.get(0)?,
                    etag: row.get(1)?,
                    body: row.get(2)?,
                })
            })
            .map_err(ReplicaError::from_display)?;
        rows.collect::<Result<_, _>>()
            .map_err(ReplicaError::from_display)
    }

    pub fn resource_count(&self) -> Result<usize, ReplicaError> {
        self.connection
            .query_row("SELECT COUNT(*) FROM resources", [], |row| {
                row.get::<_, i64>(0)
            })
            .map(|count| usize::try_from(count).unwrap_or_default())
            .map_err(ReplicaError::from_display)
    }
}

/// The generation stored in a file `open` is about to replace; zero when it
/// cannot be read.
fn previous_generation(path: &Path) -> u64 {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .ok()
        .and_then(|connection| {
            connection
                .query_row(
                    "SELECT value FROM meta WHERE key = ?1",
                    [meta::GENERATION],
                    |row| row.get::<_, String>(0),
                )
                .ok()
        })
        .and_then(|value| value.parse().ok())
        .unwrap_or(0)
}

/// Deletes a replica and its SQLite companions.
pub fn remove_replica_files(path: &Path) -> Result<(), ReplicaError> {
    for suffix in ["", "-wal", "-shm"] {
        let mut file = path.as_os_str().to_owned();
        file.push(suffix);
        match fs::remove_file(PathBuf::from(file)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(ReplicaError::from_display(error)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resource(href: &str, body: &str) -> Resource {
        Resource {
            href: href.to_string(),
            etag: Some(format!("\"{href}\"")),
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn replace_all_swaps_resources_and_meta_together() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pim/team.sqlite");
        let mut replica = Replica::open(&path).unwrap();
        replica
            .replace_all(
                &[resource("a", "one"), resource("b", "two")],
                &[(meta::ETAG, Some("\"1\""))],
            )
            .unwrap();
        replica
            .replace_all(&[resource("c", "three")], &[(meta::ETAG, None)])
            .unwrap();
        drop(replica);

        let reader = Replica::open_read_only(&path).unwrap();
        assert_eq!(reader.resources().unwrap(), [resource("c", "three")]);
        assert_eq!(reader.resource_count().unwrap(), 1);
        assert_eq!(reader.meta(meta::ETAG).unwrap(), None);
    }

    #[test]
    fn apply_changes_upserts_and_deletes() {
        let dir = tempfile::tempdir().unwrap();
        let mut replica = Replica::open(&dir.path().join("team.sqlite")).unwrap();
        replica
            .replace_all(&[resource("a", "one"), resource("b", "two")], &[])
            .unwrap();
        replica
            .apply_changes(
                &[resource("b", "two v2"), resource("c", "three")],
                &["a".to_string()],
                &[(meta::SYNC_TOKEN, Some("t2"))],
            )
            .unwrap();
        assert_eq!(
            replica.resources().unwrap(),
            [resource("b", "two v2"), resource("c", "three")]
        );
        assert_eq!(
            replica.etags().unwrap().keys().collect::<Vec<_>>(),
            ["b", "c"]
        );
        assert_eq!(
            replica.meta(meta::SYNC_TOKEN).unwrap().as_deref(),
            Some("t2")
        );
    }

    #[test]
    fn foreign_or_corrupt_files_are_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("team.sqlite");
        fs::write(&path, b"not a database").unwrap();
        assert!(Replica::open_read_only(&path).is_none());
        let replica = Replica::open(&path).unwrap();
        replica.set_meta(meta::CONNECTOR, Some("webcal")).unwrap();
        assert_eq!(
            replica.meta(meta::CONNECTOR).unwrap().as_deref(),
            Some("webcal")
        );

        Connection::open(&path)
            .unwrap()
            .execute_batch("PRAGMA user_version = 99")
            .unwrap();
        drop(replica);
        assert!(Replica::open_read_only(&path).is_none());
        let replica = Replica::open(&path).unwrap();
        assert_eq!(replica.meta(meta::CONNECTOR).unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn replicas_are_private_to_the_owner() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("team.sqlite");
        Replica::open(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_replaced_replica_continues_the_generation_and_is_a_baseline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("team.sqlite");
        let replica = Replica::open(&path).unwrap();
        assert!(!replica.is_baseline());
        assert_eq!(replica.generation().unwrap(), 0);
        replica.set_generation(7).unwrap();
        drop(replica);

        // An unsupported schema version is replaced, yet its generation is readable.
        Connection::open(&path)
            .unwrap()
            .execute_batch("PRAGMA user_version = 99")
            .unwrap();
        let replica = Replica::open(&path).unwrap();
        assert!(replica.is_baseline());
        assert_eq!(replica.generation().unwrap(), 8);

        // A corrupt file has no readable generation; the counter restarts.
        drop(replica);
        fs::write(&path, b"not a database").unwrap();
        let replica = Replica::open(&path).unwrap();
        assert!(replica.is_baseline());
        assert_eq!(replica.generation().unwrap(), 0);
    }

    #[test]
    fn missing_replicas_read_as_absent_and_remove_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("none.sqlite");
        assert!(Replica::open_read_only(&path).is_none());
        remove_replica_files(&path).unwrap();
    }
}
