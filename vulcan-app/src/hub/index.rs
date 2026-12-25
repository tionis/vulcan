//! The hub's local index: a rebuildable `SQLite` fold of the stream.
//!
//! It holds the stream identity and cursor, the ids of records already
//! folded (so retried appends count once), threads, participants, posts,
//! read positions (in the stream and per thread) and grant names. Deleting
//! it is always safe: the next call replays the stream.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension, Transaction};

use super::record::{
    HubEvent, HubRecord, PositionData, PostData, Priority, Sender, SourceChangedData,
    SubscriptionData, ThreadReadData, WikiChange, WikiChangedData,
};
use super::store::HubStreamStore;
use super::HubError;

pub(crate) const SCHEMA_VERSION: i64 = 19;
const CATCH_UP_BATCH: usize = 500;
/// A session's read position is forgotten after this long without a move.
pub const SESSION_POSITION_RETENTION: jiff::SignedDuration =
    jiff::SignedDuration::from_hours(90 * 24);

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS seen (id TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS threads (
    id TEXT PRIMARY KEY,
    topic TEXT,
    title TEXT NOT NULL,
    started_for TEXT NOT NULL,
    state TEXT NOT NULL,
    created_seq INTEGER NOT NULL,
    last_seq INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    posts INTEGER NOT NULL DEFAULT 0,
    task TEXT,
    task_set_at TEXT,
    task_note TEXT,
    project TEXT,
    type TEXT,
    pinned INTEGER NOT NULL DEFAULT 0,
    archived_seq INTEGER,
    archived_by TEXT,
    starter_json TEXT NOT NULL DEFAULT '{}',
    title_start TEXT
);
CREATE INDEX IF NOT EXISTS threads_topic ON threads (topic, state, last_seq);
CREATE INDEX IF NOT EXISTS threads_task ON threads (task, last_seq);
CREATE INDEX IF NOT EXISTS threads_project ON threads (project, last_seq);
CREATE INDEX IF NOT EXISTS threads_pinned ON threads (pinned);
CREATE TABLE IF NOT EXISTS participants (
    thread TEXT NOT NULL,
    address TEXT NOT NULL,
    since INTEGER NOT NULL,
    PRIMARY KEY (thread, address)
);
CREATE INDEX IF NOT EXISTS participants_address ON participants (address);
CREATE TABLE IF NOT EXISTS posts (
    seq INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE,
    thread TEXT NOT NULL,
    sender_key TEXT NOT NULL,
    sender_session TEXT,
    sender_human TEXT,
    sender_json TEXT NOT NULL,
    kind TEXT NOT NULL,
    body TEXT NOT NULL,
    expects_reply INTEGER NOT NULL,
    priority TEXT NOT NULL,
    reply_to TEXT,
    resolve INTEGER,
    refs TEXT NOT NULL,
    attachments TEXT NOT NULL DEFAULT '[]',
    choices TEXT NOT NULL DEFAULT '[]',
    answer_post TEXT,
    answer_choice TEXT,
    ask_answer TEXT,
    answer_retracted INTEGER NOT NULL DEFAULT 0,
    reaches_human INTEGER NOT NULL,
    time TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS posts_thread ON posts (thread, seq);
CREATE INDEX IF NOT EXISTS posts_sender_time ON posts (sender_key, time);
CREATE TABLE IF NOT EXISTS idempotency (
    sender_key TEXT NOT NULL,
    key TEXT NOT NULL,
    post_id TEXT NOT NULL,
    digest TEXT NOT NULL,
    PRIMARY KEY (sender_key, key)
);
CREATE TABLE IF NOT EXISTS positions (
    reader TEXT PRIMARY KEY,
    position INTEGER NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS thread_positions (
    reader TEXT NOT NULL,
    thread TEXT NOT NULL,
    position INTEGER NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (reader, thread)
);
CREATE TABLE IF NOT EXISTS thread_read_counts (
    principal TEXT NOT NULL,
    hour TEXT NOT NULL,
    count INTEGER NOT NULL,
    PRIMARY KEY (principal, hour)
);
CREATE TABLE IF NOT EXISTS meta_counts (
    grant_key TEXT NOT NULL,
    hour TEXT NOT NULL,
    count INTEGER NOT NULL,
    PRIMARY KEY (grant_key, hour)
);
CREATE TABLE IF NOT EXISTS grant_names (
    grant_key TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    revoked INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS grant_names_name ON grant_names (name);
CREATE TABLE IF NOT EXISTS subscriptions (
    id TEXT PRIMARY KEY,
    owner TEXT NOT NULL,
    since INTEGER NOT NULL,
    data TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS subscriptions_owner ON subscriptions (owner);
CREATE TABLE IF NOT EXISTS subscription_terms (
    subscription TEXT NOT NULL,
    kind TEXT NOT NULL,
    value TEXT NOT NULL,
    PRIMARY KEY (subscription, kind, value)
);
CREATE INDEX IF NOT EXISTS subscription_terms_value ON subscription_terms (kind, value);
CREATE TABLE IF NOT EXISTS events (
    seq INTEGER PRIMARY KEY,
    id TEXT NOT NULL,
    kind TEXT NOT NULL,
    data TEXT NOT NULL,
    time TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS event_matches (
    seq INTEGER NOT NULL,
    subscription TEXT NOT NULL,
    owner TEXT NOT NULL,
    changes TEXT NOT NULL,
    PRIMARY KEY (seq, subscription)
);
CREATE INDEX IF NOT EXISTS event_matches_owner ON event_matches (owner, seq);
CREATE TABLE IF NOT EXISTS webhooks (
    id TEXT PRIMARY KEY,
    owner TEXT NOT NULL,
    since INTEGER NOT NULL,
    data TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS webhooks_owner ON webhooks (owner);
CREATE TABLE IF NOT EXISTS scheduled (
    post_id TEXT PRIMARY KEY,
    due TEXT NOT NULL,
    sender_key TEXT NOT NULL,
    idempotency_key TEXT,
    digest TEXT,
    records TEXT NOT NULL,
    cancelled_at TEXT
);
CREATE INDEX IF NOT EXISTS scheduled_due ON scheduled (due);
";

const TABLES: &[&str] = &[
    "meta",
    "seen",
    "threads",
    "participants",
    "posts",
    "idempotency",
    "positions",
    "thread_positions",
    "thread_read_counts",
    "meta_counts",
    "grant_names",
    "subscriptions",
    "subscription_terms",
    "events",
    "webhooks",
    "scheduled",
    "event_matches",
    "asks",
    "ask_transitions",
    "principals",
    "leases",
];

/// A post as the index holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedPost {
    pub seq: u64,
    pub id: String,
    pub thread: String,
    pub sender: Sender,
    pub kind: String,
    pub body: String,
    pub expects_reply: bool,
    pub priority: Priority,
    pub reply_to: Option<String>,
    pub resolve: Option<bool>,
    pub refs: Vec<String>,
    pub attachments: Vec<super::blobs::BlobDescriptor>,
    pub choices: Vec<String>,
    pub answer: Option<super::record::ChoiceAnswer>,
    pub ask_answer: Option<super::asks::AskAnswerRef>,
    pub answer_retracted: bool,
    pub time: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedThread {
    pub id: String,
    pub topic: Option<String>,
    pub title: String,
    pub started_for: String,
    pub state: String,
    pub created_seq: u64,
    pub last_seq: u64,
    pub created_at: String,
    pub updated_at: String,
    pub posts: u64,
    pub participants: Vec<String>,
    /// The task note's slug, and when the reference was set.
    pub task: Option<(String, String)>,
    /// The fingerprint of the note whoever set the reference could read
    /// then ([`super::tasks::note_fingerprint`]); `None` when not vetted.
    pub task_note: Option<String>,
    /// The thread's own project (`docs/specs/hub-rethink.md` §4).
    pub project: Option<String>,
    /// The stored type; `None` is `chat`.
    pub thread_type: Option<String>,
    pub pinned: bool,
    /// Who archived the thread (a participant key or `human:<name>`), while
    /// it is archived.
    pub archived_by: Option<String>,
    /// Who started the thread; `None` for an index row without one.
    pub starter: Option<Sender>,
    /// The title the thread started with, which a `null` title restores.
    pub title_start: Option<String>,
}

pub struct HubIndex {
    path: PathBuf,
}

impl HubIndex {
    #[must_use]
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn connect(&self) -> Result<Connection, HubError> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| sql_io(&self.path, &error))?;
        }
        let mut connection = Connection::open(&self.path).map_err(sql)?;
        connection
            .busy_timeout(Duration::from_secs(10))
            .map_err(sql)?;
        connection
            .execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")
            .map_err(sql)?;
        vulcan_core::keep_wal_files(&connection).map_err(sql)?;
        // An index from another schema version is dropped whole: its tables
        // may lack columns that `CREATE TABLE IF NOT EXISTS` would never add.
        // The next catch-up replays the stream into fresh tables. One
        // transaction checks, drops, creates and stamps the version, so a
        // process opening the index at the same time never takes a fresh
        // index (tables created, no version yet) for an old one and drops
        // the tables under the process that made them.
        let transaction = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql)?;
        let has_meta: bool = transaction
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta')",
                [],
                |row| row.get(0),
            )
            .map_err(sql)?;
        let version = SCHEMA_VERSION.to_string();
        if has_meta && meta(&transaction, "schema")?.as_deref() != Some(&version) {
            drop_tables(&transaction)?;
        }
        transaction.execute_batch(SCHEMA).map_err(sql)?;
        transaction
            .execute_batch(super::asks::ASK_SCHEMA)
            .map_err(sql)?;
        if meta(&transaction, "schema")?.is_none() {
            set_meta(&transaction, "schema", &version)?;
        }
        transaction.commit().map_err(sql)?;
        Ok(connection)
    }

    /// Folds every record the store has that the index has not, rebuilding
    /// from scratch when the stream is not the one the index was built from.
    pub fn catch_up(
        &self,
        connection: &mut Connection,
        store: &dyn HubStreamStore,
        now: jiff::Timestamp,
    ) -> Result<(), HubError> {
        let identity = store.identity();
        loop {
            let transaction = connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(sql)?;
            let stored_identity = meta(&transaction, "identity")?;
            let version = meta(&transaction, "schema")?;
            let mut cursor: u64 = meta(&transaction, "cursor")?
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            if stored_identity.as_deref() != Some(identity.as_str())
                || version.as_deref() != Some(&SCHEMA_VERSION.to_string())
            {
                clear(&transaction)?;
                set_meta(&transaction, "identity", &identity)?;
                set_meta(&transaction, "schema", &SCHEMA_VERSION.to_string())?;
                cursor = 0;
            }
            let bounds = store.bounds()?;
            if bounds.next < cursor {
                // The stream is shorter than what was folded: it is not the
                // same stream any more.
                clear(&transaction)?;
                set_meta(&transaction, "identity", &identity)?;
                set_meta(&transaction, "schema", &SCHEMA_VERSION.to_string())?;
                cursor = 0;
            }
            if cursor < bounds.start {
                cursor = bounds.start;
            }
            refuse_newer_format(&transaction)?;
            let batch = match store.read(cursor, CATCH_UP_BATCH) {
                Ok(batch) => batch,
                Err(HubError::Trimmed) => {
                    clear(&transaction)?;
                    set_meta(&transaction, "identity", &identity)?;
                    set_meta(&transaction, "schema", &SCHEMA_VERSION.to_string())?;
                    set_meta(&transaction, "cursor", &bounds.start.to_string())?;
                    transaction.commit().map_err(sql)?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let mut folded = batch.next;
            for (sequence, record) in &batch.records {
                fold(&transaction, *sequence, record)?;
                if record.kind == super::record::TYPE_HUB_FORMAT
                    && refuse_newer_format(&transaction).is_err()
                {
                    // Nothing after a format this version cannot read is
                    // folded: it would be misread or skipped.
                    folded = sequence + 1;
                    break;
                }
            }
            set_meta(&transaction, "cursor", &folded.to_string())?;
            prune_positions(&transaction, now)?;
            transaction.commit().map_err(sql)?;
            refuse_newer_format(connection)?;
            if batch.up_to_date || batch.records.is_empty() {
                return Ok(());
            }
        }
    }

    /// Drops the index; the next catch-up replays the stream.
    pub fn reset(&self, connection: &Connection) -> Result<(), HubError> {
        clear(connection)
    }
}

/// The newest stream format a `hub.format` record announced, or 0 when the
/// stream has none yet.
pub(crate) fn stream_format(connection: &Connection) -> Result<u32, HubError> {
    Ok(meta(connection, "format")?
        .and_then(|value| value.parse().ok())
        .unwrap_or(0))
}

/// The highest `min_reader` a `hub.format` record announced, or 0.
pub(crate) fn stream_min_reader(connection: &Connection) -> Result<u32, HubError> {
    Ok(meta(connection, "min_reader")?
        .and_then(|value| value.parse().ok())
        .unwrap_or(0))
}

/// Whether this version's format is announced by a record the store still
/// holds: none was folded yet, or trimming passed the last one
/// (`first_retained` is the store's first sequence). A writer re-announces
/// then, so an index rebuilt from what is left still learns the format.
pub(crate) fn format_announced(
    connection: &Connection,
    first_retained: u64,
) -> Result<bool, HubError> {
    let last: Option<u64> = meta(connection, "format_seq")?.and_then(|value| value.parse().ok());
    Ok(stream_format(connection)? >= super::record::HUB_FORMAT
        && last.is_some_and(|last| last >= first_retained))
}

/// Refuses a stream whose `hub.format` names a `min_reader` above the format
/// this version reads (`docs/specs/hub-attention.md` §9.1).
fn refuse_newer_format(connection: &Connection) -> Result<(), HubError> {
    if let Some(id) = meta(connection, "format_unreadable")? {
        return Err(HubError::Store(format!(
            "hub stream has a hub.format record ({id}) that Vulcan {} cannot read, so a newer Vulcan wrote it; upgrade Vulcan on this device to serve this hub",
            env!("CARGO_PKG_VERSION")
        )));
    }
    let min_reader: u32 = meta(connection, "min_reader")?
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    if min_reader <= super::record::HUB_FORMAT {
        return Ok(());
    }
    let writer = meta(connection, "min_reader_writer")?.filter(|writer| !writer.is_empty());
    let needs = writer.map_or_else(
        || "a newer Vulcan".to_string(),
        |writer| format!("Vulcan ≥ {writer}"),
    );
    Err(HubError::Store(format!(
        "hub stream needs {needs}: it uses hub format {min_reader}, and Vulcan {} reads format {}; upgrade Vulcan on this device to serve this hub",
        env!("CARGO_PKG_VERSION"),
        super::record::HUB_FORMAT
    )))
}

/// The records of scheduled posts that are due and not yet released.
pub(crate) fn due_scheduled(
    connection: &Connection,
    now: jiff::Timestamp,
) -> Result<Vec<HubRecord>, HubError> {
    let mut statement = connection
        .prepare(
            "SELECT s.records FROM scheduled s
             WHERE s.due <= ?1 AND s.cancelled_at IS NULL
               AND NOT EXISTS (SELECT 1 FROM posts p WHERE p.id = s.post_id)
             ORDER BY s.due, s.post_id LIMIT 100",
        )
        .map_err(sql)?;
    let rows = statement
        .query_map([super::record::format_time(now)], |row| {
            row.get::<_, String>(0)
        })
        .map_err(sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql)?;
    Ok(rows
        .iter()
        .filter_map(|records| serde_json::from_str::<Vec<HubRecord>>(records).ok())
        .flatten()
        .collect())
}

/// Empties the index by recreating its tables, so a rebuild also repairs a
/// table whose shape is out of date.
fn clear(connection: &Connection) -> Result<(), HubError> {
    drop_tables(connection)?;
    connection.execute_batch(SCHEMA).map_err(sql)?;
    connection
        .execute_batch(super::asks::ASK_SCHEMA)
        .map_err(sql)
}

fn drop_tables(connection: &Connection) -> Result<(), HubError> {
    for table in TABLES {
        connection
            .execute(&format!("DROP TABLE IF EXISTS {table}"), [])
            .map_err(sql)?;
    }
    Ok(())
}

pub(crate) fn meta(connection: &Connection, key: &str) -> Result<Option<String>, HubError> {
    connection
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
            row.get(0)
        })
        .optional()
        .map_err(sql)
}

pub(crate) fn set_meta(connection: &Connection, key: &str, value: &str) -> Result<(), HubError> {
    connection
        .execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )
        .map_err(sql)?;
    Ok(())
}

fn prune_positions(connection: &Connection, now: jiff::Timestamp) -> Result<(), HubError> {
    let cutoff = super::record::format_time(
        now.checked_sub(SESSION_POSITION_RETENTION)
            .unwrap_or(jiff::Timestamp::UNIX_EPOCH),
    );
    connection
        .execute(
            "DELETE FROM positions WHERE reader LIKE 'session:%' AND updated_at < ?1",
            [&cutoff],
        )
        .map_err(sql)?;
    connection
        .execute(
            "DELETE FROM thread_positions WHERE reader LIKE 'session:%' AND updated_at < ?1",
            [&cutoff],
        )
        .map_err(sql)?;
    // The rate limit reads the current and the previous hour only.
    let counted_from = read_hour(
        now.checked_sub(jiff::SignedDuration::from_hours(1))
            .unwrap_or(jiff::Timestamp::UNIX_EPOCH),
    );
    connection
        .execute(
            "DELETE FROM thread_read_counts WHERE hour < ?1",
            [&counted_from],
        )
        .map_err(sql)?;
    connection
        .execute("DELETE FROM meta_counts WHERE hour < ?1", [&counted_from])
        .map_err(sql)?;
    Ok(())
}

/// The clock hour a thread read counts in: `YYYY-MM-DDTHH`, in UTC.
pub(crate) fn read_hour(time: jiff::Timestamp) -> String {
    let mut hour = super::record::format_time(time);
    hour.truncate(13);
    hour
}

/// Who a thread read is counted against: a person, or a grant together
/// with all its sessions (`session:<label>/<key>` counts as `grant:<key>`).
pub(crate) fn read_principal(reader: &str) -> String {
    match reader.strip_prefix("session:") {
        Some(session) => match session.rsplit_once('/') {
            Some((_, key)) => format!("grant:{key}"),
            None => reader.to_string(),
        },
        None => reader.to_string(),
    }
}

fn fold(transaction: &Transaction<'_>, sequence: u64, record: &HubRecord) -> Result<(), HubError> {
    let fresh = transaction
        .execute("INSERT OR IGNORE INTO seen (id) VALUES (?1)", [&record.id])
        .map_err(sql)?;
    if fresh == 0 {
        return Ok(());
    }
    if record.kind == super::record::TYPE_HUB_FORMAT {
        return note_format(transaction, sequence, record);
    }
    match record.event()? {
        Some(HubEvent::PostCreated(post)) => fold_post(transaction, sequence, record, &post),
        Some(HubEvent::PositionSet(position)) => fold_position(transaction, record, &position),
        Some(HubEvent::ThreadRead(read)) => fold_thread_read(transaction, record, &read),
        Some(HubEvent::GrantNamed(named)) => {
            transaction
                .execute(
                    "INSERT INTO grant_names (grant_key, name) VALUES (?1, ?2)
                     ON CONFLICT (grant_key) DO UPDATE SET name = excluded.name",
                    params![named.grant_key, named.name],
                )
                .map_err(sql)?;
            Ok(())
        }
        Some(HubEvent::GrantRevoked(revoked)) => {
            fold_grant_revoked(transaction, &revoked.grant_key)
        }
        Some(HubEvent::SubscriptionSet(subscription)) => {
            fold_subscription(transaction, sequence, record, &subscription)
        }
        Some(HubEvent::SubscriptionRemoved(removed)) => {
            fold_subscription_removed(transaction, &removed.id, &removed.owner)
        }
        Some(HubEvent::WikiChanged(changed)) => {
            fold_wiki_changed(transaction, sequence, record, &changed)
        }
        Some(HubEvent::SourceChanged(changed)) => {
            fold_source_changed(transaction, sequence, record, &changed)
        }
        Some(HubEvent::WebhookSet(webhook)) => {
            fold_webhook(transaction, sequence, record, &webhook)
        }
        Some(HubEvent::PostScheduled(scheduled)) => fold_scheduled(transaction, &scheduled),
        Some(HubEvent::PostCancelled(cancelled)) => {
            // Only a post not yet delivered can be called off.
            transaction
                .execute(
                    "UPDATE scheduled SET cancelled_at = ?2
                     WHERE post_id = ?1 AND cancelled_at IS NULL
                       AND NOT EXISTS (SELECT 1 FROM posts p WHERE p.id = ?1)",
                    params![cancelled.post, record.time],
                )
                .map_err(sql)?;
            Ok(())
        }
        Some(HubEvent::WebhookRemoved(removed)) => {
            transaction
                .execute(
                    "DELETE FROM webhooks WHERE id = ?1 AND owner = ?2",
                    params![removed.id, removed.owner],
                )
                .map_err(sql)?;
            Ok(())
        }
        Some(HubEvent::PrincipalBound(bound)) => {
            super::asks::fold_principal(transaction, &bound.grant_key, Some(&bound.principal))
        }
        Some(HubEvent::PrincipalUnbound(unbound)) => {
            super::asks::fold_principal(transaction, &unbound.grant_key, None)
        }
        Some(HubEvent::AskTransition(data)) => {
            super::asks::fold_transition(transaction, sequence, record, &data)
        }
        Some(HubEvent::AskAttached(attached)) => {
            super::asks::fold_attached(transaction, sequence, &record.time, &attached)
        }
        Some(HubEvent::AskLease(lease)) => {
            super::asks::fold_lease(transaction, &record.time, &lease)
        }
        Some(HubEvent::ThreadTaskSet(data)) => {
            fold_thread_task(transaction, sequence, record, &data)
        }
        Some(HubEvent::ThreadMetaSet(data)) => {
            fold_thread_meta(transaction, sequence, record, &data)
        }
        Some(HubEvent::Migration(data)) => {
            let key = format!("{}_migration_seq", data.migration);
            if meta(transaction, &key)?.is_none() {
                set_meta(transaction, &key, &sequence.to_string())?;
            }
            Ok(())
        }
        // Folded by `note_format` before this match.
        Some(HubEvent::Format(_)) | None => Ok(()),
    }
}

/// Drops a subscription its owner removed, with its terms and matches.
fn fold_subscription_removed(
    transaction: &Transaction<'_>,
    id: &str,
    owner: &str,
) -> Result<(), HubError> {
    for table in ["subscription_terms", "event_matches"] {
        transaction
            .execute(
                &format!("DELETE FROM {table} WHERE subscription = ?1"),
                [id],
            )
            .map_err(sql)?;
    }
    transaction
        .execute(
            "DELETE FROM subscriptions WHERE id = ?1 AND owner = ?2",
            params![id, owner],
        )
        .map_err(sql)?;
    Ok(())
}

/// Moves a reader's stream position forward; thread positions it passes
/// say nothing more.
fn fold_position(
    transaction: &Transaction<'_>,
    record: &HubRecord,
    position: &PositionData,
) -> Result<(), HubError> {
    transaction
        .execute(
            "INSERT INTO positions (reader, position, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT (reader) DO UPDATE SET
                position = MAX(position, excluded.position),
                updated_at = excluded.updated_at",
            params![position.reader, position.position, record.time],
        )
        .map_err(sql)?;
    transaction
        .execute(
            "DELETE FROM thread_positions WHERE reader = ?1 AND position <= ?2",
            params![position.reader, position.position],
        )
        .map_err(sql)?;
    Ok(())
}

/// Moves a reader's position in one thread forward.
fn fold_thread_read(
    transaction: &Transaction<'_>,
    record: &HubRecord,
    read: &ThreadReadData,
) -> Result<(), HubError> {
    transaction
        .execute(
            "INSERT INTO thread_positions (reader, thread, position, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (reader, thread) DO UPDATE SET
                position = MAX(position, excluded.position),
                updated_at = excluded.updated_at",
            params![read.reader, read.thread, read.position, record.time],
        )
        .map_err(sql)?;
    // Counted apart from the positions, which compaction deletes: the rate
    // limit must see every mark of the hour. A carried mark was counted as
    // the old grant's, which the limit sums with the new one's.
    if read.carried {
        return Ok(());
    }
    let hour = record
        .time
        .parse::<jiff::Timestamp>()
        .map_or_else(|_| record.time.chars().take(13).collect(), read_hour);
    transaction
        .execute(
            "INSERT INTO thread_read_counts (principal, hour, count) VALUES (?1, ?2, 1)
             ON CONFLICT (principal, hour) DO UPDATE SET count = count + 1",
            params![read_principal(&read.reader), hour],
        )
        .map_err(sql)?;
    Ok(())
}

/// Marks a grant revoked and drops its read positions.
fn fold_grant_revoked(transaction: &Transaction<'_>, grant_key: &str) -> Result<(), HubError> {
    transaction
        .execute(
            "UPDATE grant_names SET revoked = 1 WHERE grant_key = ?1",
            [grant_key],
        )
        .map_err(sql)?;
    transaction
        .execute(
            "DELETE FROM positions WHERE reader = ?1 OR reader LIKE ?2",
            params![
                format!("grant:{grant_key}"),
                format!("session:%/{grant_key}")
            ],
        )
        .map_err(sql)?;
    transaction
        .execute(
            "DELETE FROM thread_positions WHERE reader = ?1 OR reader LIKE ?2",
            params![
                format!("grant:{grant_key}"),
                format!("session:%/{grant_key}")
            ],
        )
        .map_err(sql)?;
    Ok(())
}

/// Keeps the highest format and `min_reader` any `hub.format` announced.
/// Folds a `hub.format` record at `sequence`, remembering where the last
/// one is. One this version cannot parse comes from a newer writer: the
/// stream is refused rather than catch-up stopping on it for good.
fn note_format(
    transaction: &Transaction<'_>,
    sequence: u64,
    record: &HubRecord,
) -> Result<(), HubError> {
    set_meta(transaction, "format_seq", &sequence.to_string())?;
    match record.event() {
        Ok(Some(HubEvent::Format(format))) => fold_format(transaction, &format),
        _ => set_meta(transaction, "format_unreadable", &record.id),
    }
}

fn fold_format(
    transaction: &Transaction<'_>,
    format: &super::record::HubFormatData,
) -> Result<(), HubError> {
    let number = |key: &str| -> Result<u32, HubError> {
        Ok(meta(transaction, key)?
            .and_then(|value| value.parse().ok())
            .unwrap_or(0))
    };
    if format.format > number("format")? {
        set_meta(transaction, "format", &format.format.to_string())?;
    }
    if format.min_reader > number("min_reader")? {
        set_meta(transaction, "min_reader", &format.min_reader.to_string())?;
        set_meta(transaction, "min_reader_writer", &format.writer)?;
    }
    Ok(())
}

fn fold_scheduled(
    transaction: &Transaction<'_>,
    scheduled: &super::record::ScheduledPostData,
) -> Result<(), HubError> {
    let records = serde_json::to_string(&scheduled.records)
        .map_err(|error| HubError::Internal(error.to_string()))?;
    let digest = scheduled
        .records
        .iter()
        .find(|inner| inner.id == scheduled.post)
        .and_then(|inner| inner.data["request_digest"].as_str().map(str::to_string));
    transaction
        .execute(
            "INSERT OR IGNORE INTO scheduled
                (post_id, due, sender_key, idempotency_key, digest, records)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                scheduled.post,
                scheduled.due,
                scheduled.sender_key,
                scheduled.idempotency_key,
                digest,
                records
            ],
        )
        .map_err(sql)?;
    Ok(())
}

fn fold_webhook(
    transaction: &Transaction<'_>,
    sequence: u64,
    record: &HubRecord,
    webhook: &super::record::WebhookData,
) -> Result<(), HubError> {
    // An id is its owner's, as with subscriptions.
    let existing: Option<String> = transaction
        .query_row(
            "SELECT owner FROM webhooks WHERE id = ?1",
            [&webhook.id],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql)?;
    if existing.is_some_and(|owner| owner != webhook.owner) {
        return Ok(());
    }
    let data =
        serde_json::to_string(webhook).map_err(|error| HubError::Internal(error.to_string()))?;
    transaction
        .execute(
            "INSERT INTO webhooks (id, owner, since, data, expires_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (id) DO UPDATE SET data = excluded.data,
                expires_at = excluded.expires_at, updated_at = excluded.updated_at",
            params![
                webhook.id,
                webhook.owner,
                sequence,
                data,
                webhook.expires_at,
                record.time
            ],
        )
        .map_err(sql)?;
    Ok(())
}

fn fold_subscription(
    transaction: &Transaction<'_>,
    sequence: u64,
    record: &HubRecord,
    subscription: &SubscriptionData,
) -> Result<(), HubError> {
    // An id is its owner's: a record that would take over another owner's
    // subscription is ignored.
    let existing: Option<String> = transaction
        .query_row(
            "SELECT owner FROM subscriptions WHERE id = ?1",
            [&subscription.id],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql)?;
    if existing.is_some_and(|owner| owner != subscription.owner) {
        return Ok(());
    }
    let data = serde_json::to_string(subscription)
        .map_err(|error| HubError::Internal(error.to_string()))?;
    transaction
        .execute(
            "INSERT INTO subscriptions (id, owner, since, data, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (id) DO UPDATE SET since = excluded.since, data = excluded.data,
                updated_at = excluded.updated_at",
            params![subscription.id, subscription.owner, sequence, data, record.time],
        )
        .map_err(sql)?;
    transaction
        .execute(
            "DELETE FROM subscription_terms WHERE subscription = ?1",
            [&subscription.id],
        )
        .map_err(sql)?;
    for (kind, values) in [
        ("path", &subscription.paths),
        ("topic", &subscription.topics),
        ("thread", &subscription.threads),
        ("principal", &subscription.principals),
    ] {
        for value in values {
            // `source:<name>` among the paths subscribes to a source.
            let (kind, value) = match (kind, source_term(value)) {
                ("path", Some(source)) => ("source", source),
                _ => (kind, value.as_str()),
            };
            transaction
                .execute(
                    "INSERT OR IGNORE INTO subscription_terms (subscription, kind, value)
                     VALUES (?1, ?2, ?3)",
                    params![subscription.id, kind, value],
                )
                .map_err(sql)?;
        }
    }
    Ok(())
}

fn fold_wiki_changed(
    transaction: &Transaction<'_>,
    sequence: u64,
    record: &HubRecord,
    changed: &WikiChangedData,
) -> Result<(), HubError> {
    transaction
        .execute(
            "INSERT OR IGNORE INTO events (seq, id, kind, data, time) VALUES (?1, ?2, 'wiki.changed', ?3, ?4)",
            params![sequence, record.id, record.data.to_string(), record.time],
        )
        .map_err(sql)?;
    for (subscription, owner, globs) in path_subscriptions(transaction)? {
        let matched: Vec<&WikiChange> = changed
            .changes
            .iter()
            .filter(|change| change_matches(&globs, change))
            .collect();
        if matched.is_empty() {
            continue;
        }
        let matched_json = serde_json::to_string(&matched)
            .map_err(|error| HubError::Internal(error.to_string()))?;
        transaction
            .execute(
                "INSERT OR IGNORE INTO event_matches (seq, subscription, owner, changes)
                 VALUES (?1, ?2, ?3, ?4)",
                params![sequence, subscription, owner, matched_json],
            )
            .map_err(sql)?;
    }
    Ok(())
}

/// The source a subscription path term `source:<name>` names.
pub(super) fn source_term(term: &str) -> Option<&str> {
    term.strip_prefix(SOURCE_TERM_PREFIX)
}

/// The prefix of subscription path terms that name a source.
pub(super) const SOURCE_TERM_PREFIX: &str = "source:";

fn fold_source_changed(
    transaction: &Transaction<'_>,
    sequence: u64,
    record: &HubRecord,
    changed: &SourceChangedData,
) -> Result<(), HubError> {
    transaction
        .execute(
            "INSERT OR IGNORE INTO events (seq, id, kind, data, time) VALUES (?1, ?2, 'source.changed', ?3, ?4)",
            params![sequence, record.id, record.data.to_string(), record.time],
        )
        .map_err(sql)?;
    for (subscription, owner) in source_subscriptions(transaction, &changed.source)? {
        transaction
            .execute(
                "INSERT OR IGNORE INTO event_matches (seq, subscription, owner, changes)
                 VALUES (?1, ?2, ?3, '[]')",
                params![sequence, subscription, owner],
            )
            .map_err(sql)?;
    }
    Ok(())
}

/// The subscriptions (`(id, owner)`) whose `source:` terms name `source`
/// or every source (`source:*`).
pub(super) fn source_subscriptions(
    connection: &Connection,
    source: &str,
) -> Result<Vec<(String, String)>, HubError> {
    let mut statement = connection
        .prepare(
            "SELECT DISTINCT s.id, s.owner FROM subscriptions s
             JOIN subscription_terms t ON t.subscription = s.id AND t.kind = 'source'
             WHERE t.value = ?1 OR t.value = '*'
             ORDER BY s.id",
        )
        .map_err(sql)?;
    let rows = statement
        .query_map([source], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql)?;
    Ok(rows)
}

/// Every subscription with path globs: `(id, owner, compiled globs)`.
pub(super) fn path_subscriptions(
    connection: &Connection,
) -> Result<Vec<(String, String, globset::GlobSet)>, HubError> {
    let mut statement = connection
        .prepare(
            "SELECT s.id, s.owner, t.value FROM subscriptions s
             JOIN subscription_terms t ON t.subscription = s.id AND t.kind = 'path'
             ORDER BY s.id",
        )
        .map_err(sql)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql)?;
    let mut grouped: Vec<(String, String, globset::GlobSetBuilder)> = Vec::new();
    for (id, owner, glob) in rows {
        // Globs were validated when the subscription was made; one that no
        // longer compiles matches nothing.
        let Ok(glob) = path_glob(&glob) else {
            continue;
        };
        match grouped.last_mut() {
            Some((last, _, builder)) if *last == id => {
                builder.add(glob);
            }
            _ => {
                let mut builder = globset::GlobSetBuilder::new();
                builder.add(glob);
                grouped.push((id, owner, builder));
            }
        }
    }
    Ok(grouped
        .into_iter()
        .filter_map(|(id, owner, builder)| Some((id, owner, builder.build().ok()?)))
        .collect())
}

/// A subscription path glob: `*` stays within one path segment, `**`
/// crosses them.
pub(super) fn path_glob(glob: &str) -> Result<globset::Glob, globset::Error> {
    globset::GlobBuilder::new(glob)
        .literal_separator(true)
        .build()
}

pub(super) fn change_matches(globs: &globset::GlobSet, change: &WikiChange) -> bool {
    globs.is_match(&change.path)
        || change
            .from
            .as_deref()
            .is_some_and(|from| globs.is_match(from))
}

fn fold_post(
    transaction: &Transaction<'_>,
    sequence: u64,
    record: &HubRecord,
    post: &PostData,
) -> Result<(), HubError> {
    // A release of a delayed post that was called off first is ignored.
    let cancelled: bool = transaction
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM scheduled WHERE post_id = ?1 AND cancelled_at IS NOT NULL)",
            [&record.id],
            |row| row.get(0),
        )
        .map_err(sql)?;
    if cancelled {
        return Ok(());
    }
    // An answer whose `ask.answered` lost to an earlier one is not a post.
    if let Some(answer) = &post.ask_answer {
        if !super::asks::transition_applied(transaction, &answer.transition)? {
            return Ok(());
        }
    }
    if let Some(start) = &post.start {
        let starter = serde_json::to_string(&post.sender)
            .map_err(|error| HubError::Internal(error.to_string()))?;
        transaction
            .execute(
                "INSERT OR IGNORE INTO threads
                    (id, topic, title, started_for, state, created_seq, last_seq, created_at,
                     updated_at, task, task_set_at, task_note, project, type, starter_json,
                     title_start)
                 VALUES (?1, ?2, ?3, ?4, 'open', ?5, ?5, ?6, ?6, ?7,
                         CASE WHEN ?7 IS NULL THEN NULL ELSE ?6 END, ?8, ?9, ?10, ?11, ?3)",
                params![
                    post.thread,
                    start.topic,
                    start.title,
                    start.to.to_string(),
                    sequence,
                    record.time,
                    start
                        .task
                        .as_deref()
                        .filter(|slug| vulcan_core::tasknotes::valid_task_slug(slug)),
                    start.task.as_ref().and(start.task_note.as_ref()),
                    start
                        .project
                        .as_deref()
                        .and_then(super::meta::clean_project),
                    start
                        .thread_type
                        .as_deref()
                        .and_then(super::meta::clean_thread_type),
                    starter
                ],
            )
            .map_err(sql)?;
    }
    let state = match post.resolve {
        Some(true) => "resolved",
        Some(false) | None => "open",
    };
    // A hub-composed answer post (a tap) leaves the state as it is
    // (`docs/specs/hub-rethink.md` §4.4); a person's typed reply that
    // answers an ask reopens a resolved thread like any post.
    let keeps_state = post.composed && post.ask_answer.is_some() && post.resolve.is_none();
    let updated = transaction
        .execute(
            "UPDATE threads SET last_seq = ?2, updated_at = ?3,
                    state = CASE WHEN ?5 THEN state ELSE ?4 END, posts = posts + 1
             WHERE id = ?1",
            params![post.thread, sequence, record.time, state, keeps_state],
        )
        .map_err(sql)?;
    if updated == 0 {
        // A reply to a thread this stream never started: skip it rather
        // than invent a thread.
        return Ok(());
    }
    unarchive_on_post(transaction, &post.thread, &post.sender)?;
    for address in &post.participants {
        transaction
            .execute(
                "INSERT OR IGNORE INTO participants (thread, address, since) VALUES (?1, ?2, ?3)",
                params![post.thread, address, sequence],
            )
            .map_err(sql)?;
    }
    insert_post(transaction, sequence, record, post)?;
    if let Some(spec) = &post.ask {
        super::asks::fold_ask(transaction, sequence, &record.id, &record.time, post, spec)?;
    }
    if let (Some(key), Some(digest)) = (&post.idempotency_key, &post.request_digest) {
        transaction
            .execute(
                "INSERT OR IGNORE INTO idempotency (sender_key, key, post_id, digest)
                 VALUES (?1, ?2, ?3, ?4)",
                params![post.sender.grant_key, key, record.id, digest],
            )
            .map_err(sql)?;
    }
    Ok(())
}

/// Inserts the row of a post [`fold_post`] accepted.
fn insert_post(
    transaction: &Transaction<'_>,
    sequence: u64,
    record: &HubRecord,
    post: &PostData,
) -> Result<(), HubError> {
    let sender_json = serde_json::to_string(&post.sender)
        .map_err(|error| HubError::Internal(error.to_string()))?;
    let refs =
        serde_json::to_string(&post.refs).map_err(|error| HubError::Internal(error.to_string()))?;
    let attachments = serde_json::to_string(&post.attachments)
        .map_err(|error| HubError::Internal(error.to_string()))?;
    let choices = serde_json::to_string(&post.choices)
        .map_err(|error| HubError::Internal(error.to_string()))?;
    let ask_answer = post
        .ask_answer
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|error| HubError::Internal(error.to_string()))?;
    transaction
        .execute(
            "INSERT OR IGNORE INTO posts
                (seq, id, thread, sender_key, sender_session, sender_human, sender_json, kind,
                 body, expects_reply, priority, reply_to, resolve, refs, attachments,
                 reaches_human, time, choices, answer_post, answer_choice, ask_answer)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                     ?18, ?19, ?20, ?21)",
            params![
                sequence,
                record.id,
                post.thread,
                post.sender.grant_key,
                post.sender.session,
                post.sender.human,
                sender_json,
                post.kind,
                post.body,
                post.expects_reply,
                post.priority.as_str(),
                post.reply_to,
                post.resolve,
                refs,
                attachments,
                post.reaches_human,
                record.time,
                choices,
                post.answer.as_ref().map(|answer| answer.post.as_str()),
                post.answer.as_ref().map(|answer| answer.choice.as_str()),
                ask_answer
            ],
        )
        .map_err(sql)?;
    Ok(())
}

pub(super) fn post_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<IndexedPost> {
    let sender_json: String = row.get("sender_json")?;
    let refs: String = row.get("refs")?;
    let attachments: String = row.get("attachments")?;
    let priority: String = row.get("priority")?;
    Ok(IndexedPost {
        seq: row.get("seq")?,
        id: row.get("id")?,
        thread: row.get("thread")?,
        sender: serde_json::from_str(&sender_json).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, error.into())
        })?,
        kind: row.get("kind")?,
        body: row.get("body")?,
        expects_reply: row.get("expects_reply")?,
        priority: serde_json::from_value(serde_json::Value::String(priority)).unwrap_or_default(),
        reply_to: row.get("reply_to")?,
        resolve: row.get("resolve")?,
        refs: serde_json::from_str(&refs).unwrap_or_default(),
        attachments: serde_json::from_str(&attachments).unwrap_or_default(),
        choices: serde_json::from_str(&row.get::<_, String>("choices")?).unwrap_or_default(),
        answer: match (
            row.get::<_, Option<String>>("answer_post")?,
            row.get::<_, Option<String>>("answer_choice")?,
        ) {
            (Some(post), Some(choice)) => Some(super::record::ChoiceAnswer { post, choice }),
            _ => None,
        },
        ask_answer: row
            .get::<_, Option<String>>("ask_answer")?
            .and_then(|answer| serde_json::from_str(&answer).ok()),
        answer_retracted: row.get("answer_retracted")?,
        time: row.get("time")?,
    })
}

pub(super) fn thread_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<IndexedThread> {
    Ok(IndexedThread {
        id: row.get("id")?,
        topic: row.get("topic")?,
        title: row.get("title")?,
        started_for: row.get("started_for")?,
        state: row.get("state")?,
        created_seq: row.get("created_seq")?,
        last_seq: row.get("last_seq")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        posts: row.get("posts")?,
        participants: Vec::new(),
        task: match (
            row.get::<_, Option<String>>("task")?,
            row.get::<_, Option<String>>("task_set_at")?,
        ) {
            (Some(slug), at) => Some((slug, at.unwrap_or_default())),
            (None, _) => None,
        },
        task_note: row.get("task_note")?,
        project: row.get("project")?,
        thread_type: row.get("type")?,
        pinned: row.get("pinned")?,
        archived_by: row
            .get::<_, Option<i64>>("archived_seq")?
            .and(row.get::<_, Option<String>>("archived_by")?),
        starter: serde_json::from_str(&row.get::<_, String>("starter_json")?).ok(),
        title_start: row.get("title_start")?,
    })
}

/// Whether participant key `key` (`human:<name>`, `grant:<key>`,
/// `session:<label>/<key>`) has a post in `thread` before sequence
/// `before`: its starter or a poster, never someone only addressed.
pub(crate) fn posted_as(
    connection: &Connection,
    thread: &str,
    key: &str,
    before: u64,
) -> Result<bool, HubError> {
    let before = i64::try_from(before).unwrap_or(i64::MAX);
    let (filter, first, second) = if let Some(human) = key.strip_prefix("human:") {
        ("sender_human = ?3", human, None)
    } else if let Some(grant) = key.strip_prefix("grant:") {
        ("sender_human IS NULL AND sender_key = ?3", grant, None)
    } else if let Some((session, grant)) = key
        .strip_prefix("session:")
        .and_then(|rest| rest.rsplit_once('/'))
    {
        (
            "sender_human IS NULL AND sender_key = ?3 AND sender_session = ?4",
            grant,
            Some(session),
        )
    } else {
        return Ok(false);
    };
    connection
        .query_row(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM posts WHERE thread = ?1 AND seq < ?2 AND {filter})"
            ),
            rusqlite::params_from_iter(
                [
                    rusqlite::types::Value::Text(thread.to_string()),
                    rusqlite::types::Value::Integer(before),
                    rusqlite::types::Value::Text(first.to_string()),
                ]
                .into_iter()
                .chain(second.map(|session| rusqlite::types::Value::Text(session.to_string()))),
            ),
            |row| row.get(0),
        )
        .map_err(sql)
}

/// Folds a `thread.task_set` record. The hub writes one only after its
/// checks (§6.2), and the fold repeats what it can from the stream alone:
///
/// - a participant key (`grant:<key>`, `session:<label>/<key>`,
///   `human:<name>`) applies when that key has a post in the thread before
///   this record ([`posted_as`]; being addressed is not enough); a reply's record precedes its post, so a sender's first
///   post does not admit its own reference;
/// - `operator:human:<name>` applies as written: which people are operators
///   is device configuration the fold does not read, so it trusts the hub
///   that wrote the record, as it trusts every record in the stream (anyone
///   who may append to the stream directly is trusted with all of it);
/// - `hub`, the migration (§9.2), applies only to its own record id
///   (`<thread>.task`), to a thread started before the stream's
///   `thread_tasks` migration marker, and while the thread has no reference.
///
/// `note` counts only from a participant or operator: a migration's
/// reference is never vetted.
fn fold_thread_task(
    transaction: &Transaction<'_>,
    sequence: u64,
    record: &HubRecord,
    data: &super::tasks::ThreadTaskSetData,
) -> Result<(), HubError> {
    if let Some(slug) = &data.task {
        if !vulcan_core::tasknotes::valid_task_slug(slug) {
            return Ok(());
        }
    }
    let allowed: bool = if data.by == "hub" {
        let cutoff = meta(transaction, "thread_tasks_migration_seq")?
            .and_then(|value| value.parse::<u64>().ok());
        match cutoff {
            Some(cutoff) if record.id == format!("{}.task", data.thread) => transaction
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM threads
                       WHERE id = ?1 AND task IS NULL AND created_seq < ?2)",
                    params![data.thread, cutoff],
                    |row| row.get(0),
                )
                .map_err(sql)?,
            _ => false,
        }
    } else if data.by.starts_with("operator:human:") {
        true
    } else {
        posted_as(transaction, &data.thread, &data.by, sequence)?
    };
    if !allowed {
        return Ok(());
    }
    let note = data
        .task
        .as_ref()
        .and(data.note.as_ref())
        .filter(|_| data.by != "hub");
    transaction
        .execute(
            "UPDATE threads SET task = ?2, task_set_at = CASE WHEN ?2 IS NULL THEN NULL ELSE ?3 END,
                    task_note = ?4
             WHERE id = ?1",
            params![data.thread, data.task, record.time, note],
        )
        .map_err(sql)?;
    Ok(())
}

/// The participant key a sender is compared by for archive and starter
/// checks: `human:<name>`, or `grant:<key>` for a grant and every session
/// of it.
fn sender_principal(sender: &Sender) -> String {
    match &sender.human {
        Some(human) => format!("human:{human}"),
        None => format!("grant:{}", sender.grant_key),
    }
}

/// A post by anyone but the archiver brings an archived thread back
/// (`docs/specs/hub-rethink.md` §4.1): derived in stream order, so no
/// record un-archives and a rebuild agrees.
fn unarchive_on_post(
    transaction: &Transaction<'_>,
    thread: &str,
    sender: &Sender,
) -> Result<(), HubError> {
    let archived_by: Option<String> = transaction
        .query_row(
            "SELECT archived_by FROM threads WHERE id = ?1 AND archived_seq IS NOT NULL",
            [thread],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql)?
        .flatten();
    let Some(archived_by) = archived_by else {
        return Ok(());
    };
    if super::meta::principal_key(&archived_by) != sender_principal(sender) {
        transaction
            .execute(
                "UPDATE threads SET archived_seq = NULL, archived_by = NULL WHERE id = ?1",
                [thread],
            )
            .map_err(sql)?;
        unpin_past_cap(transaction, thread)?;
    }
    Ok(())
}

/// A pinned thread that comes back from the archive into a project whose
/// pins are full loses its pin, so the cap holds without a record and a
/// rebuild agrees (stream order decides).
fn unpin_past_cap(transaction: &Transaction<'_>, thread: &str) -> Result<(), HubError> {
    let row: Option<(bool, Option<String>)> = transaction
        .query_row(
            "SELECT pinned, project FROM threads WHERE id = ?1 AND archived_seq IS NULL",
            [thread],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(sql)?;
    if let Some((true, project)) = row {
        if super::meta::pinned_in(transaction, thread, project.as_deref())?
            >= super::meta::MAX_PINNED_PER_PROJECT
        {
            transaction
                .execute("UPDATE threads SET pinned = 0 WHERE id = ?1", [thread])
                .map_err(sql)?;
        }
    }
    Ok(())
}

/// Counts a `thread.meta_set` record against its grant's hourly limit,
/// which the writer reads; a person's records are not counted.
fn count_meta(transaction: &Transaction<'_>, record: &HubRecord, by: &str) -> Result<(), HubError> {
    let principal = super::meta::principal_key(by);
    let Some(grant) = principal.strip_prefix("grant:") else {
        return Ok(());
    };
    let hour = record
        .time
        .parse::<jiff::Timestamp>()
        .map_or_else(|_| record.time.chars().take(13).collect(), read_hour);
    transaction
        .execute(
            "INSERT INTO meta_counts (grant_key, hour, count) VALUES (?1, ?2, 1)
             ON CONFLICT (grant_key, hour) DO UPDATE SET count = count + 1",
            params![grant, hour],
        )
        .map_err(sql)?;
    Ok(())
}

/// Folds a `thread.meta_set` record latest-per-key (§4.1). Each key is
/// checked on its own, from the stream alone; a key that fails is skipped
/// and the record's other keys still apply:
///
/// - `project` and `type`: a person (`human:<name>`), `as_triage`, or a
///   participant key with a post in the thread before this record
///   ([`posted_as`]);
/// - `title`: a person, `as_triage`, or the thread's starter (any session
///   of the starting grant);
/// - `archived` and `pinned`: a person or `as_triage`.
///
/// `human:` and `as_triage` apply as written: which people are declared and
/// who holds a triage role is configuration the fold does not read, so it
/// trusts the hub that wrote the record, as for `operator:` task references.
/// Values are cleaned again so a foreign stream cannot inject a line break
/// or a reserved type (`main`).
#[allow(clippy::too_many_lines)] // one key after another, each checked on its own
fn fold_thread_meta(
    transaction: &Transaction<'_>,
    sequence: u64,
    record: &HubRecord,
    data: &super::meta::ThreadMetaSetData,
) -> Result<(), HubError> {
    use super::meta::{meta_right, MetaRight};
    let Some(thread) = transaction
        .query_row(
            "SELECT starter_json FROM threads WHERE id = ?1",
            [&data.thread],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(sql)?
    else {
        return Ok(());
    };
    count_meta(transaction, record, &data.by)?;
    let trusted = data.by.starts_with("human:") || data.as_triage;
    let by = super::meta::principal_key(&data.by);
    let starter = serde_json::from_str::<Sender>(&thread)
        .is_ok_and(|starter| sender_principal(&starter) == by);
    let mut poster = None;
    let mut allowed = |key: &str| -> Result<bool, HubError> {
        if trusted {
            return Ok(true);
        }
        Ok(match meta_right(key) {
            MetaRight::Triage => false,
            MetaRight::Starter => starter,
            MetaRight::Poster => {
                if poster.is_none() {
                    poster = Some(posted_as(transaction, &data.thread, &data.by, sequence)?);
                }
                poster == Some(true)
            }
        })
    };
    let fields = &data.fields;
    for (key, column, value, clean) in [
        (
            "project",
            "project",
            &fields.project,
            super::meta::clean_project as fn(&str) -> Option<String>,
        ),
        (
            "type",
            "type",
            &fields.thread_type,
            super::meta::clean_thread_type,
        ),
    ] {
        let Some(value) = value else {
            continue;
        };
        if !allowed(key)? {
            continue;
        }
        // `null` clears; a value that cleans to nothing is skipped.
        let value = match value.as_deref() {
            None => Some(None),
            Some(text) => clean(text).map(Some),
        };
        if let Some(value) = value {
            transaction
                .execute(
                    &format!("UPDATE threads SET {column} = ?2 WHERE id = ?1"),
                    params![data.thread, value],
                )
                .map_err(sql)?;
        }
    }
    if let Some(title) = &fields.title {
        if allowed("title")? {
            match title.as_deref() {
                None => transaction.execute(
                    "UPDATE threads SET title = COALESCE(title_start, title) WHERE id = ?1",
                    params![data.thread],
                ),
                Some(text) => match super::meta::clean_title(text) {
                    Some(text) => transaction.execute(
                        "UPDATE threads SET title = ?2 WHERE id = ?1",
                        params![data.thread, text],
                    ),
                    None => Ok(0),
                },
            }
            .map_err(sql)?;
        }
    }
    if let Some(archived) = fields.archived {
        if allowed("archived")? {
            transaction
                .execute(
                    "UPDATE threads SET
                        archived_seq = CASE WHEN ?2 THEN ?3 ELSE NULL END,
                        archived_by = CASE WHEN ?2 THEN ?4 ELSE NULL END
                     WHERE id = ?1",
                    params![data.thread, archived, sequence, data.by],
                )
                .map_err(sql)?;
            if !archived {
                unpin_past_cap(transaction, &data.thread)?;
            }
        }
    }
    if let Some(pinned) = fields.pinned {
        if allowed("pinned")? {
            transaction
                .execute(
                    "UPDATE threads SET pinned = ?2 WHERE id = ?1",
                    params![data.thread, pinned],
                )
                .map_err(sql)?;
        }
    }
    Ok(())
}

#[allow(clippy::needless_pass_by_value)] // shaped for `map_err(sql)`
pub(super) fn sql(error: rusqlite::Error) -> HubError {
    HubError::Index(error.to_string())
}

fn sql_io(path: &Path, error: &std::io::Error) -> HubError {
    HubError::Index(format!("{}: {error}", path.display()))
}
