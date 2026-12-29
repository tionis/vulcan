//! The device-local outbox (design §3.2): one row per notification record
//! and one per (record, channel) delivery, retried with backoff from 30
//! seconds doubling to an hour. Configuration errors are not retried.
//!
//! It lives in the device state directory (`daemon/notify.sqlite`), never in
//! the vault or the cache. Bodies are dropped 7 days after delivery; rows
//! live 30 days. Producers also keep their small state here (which
//! validation problems were told, the last digest day, route cursors).

use super::{
    DeliveryError, Notification, NotificationDetail, NotificationKind, NotificationLevel,
    PlannedDelivery,
};
use crate::AppError;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::path::{Path, PathBuf};

const OUTBOX_FILE: &str = "daemon/notify.sqlite";
const OUTBOX_VERSION: i64 = 1;
const RETRY_BASE_MS: i64 = 30_000;
const RETRY_MAX_MS: i64 = 3_600_000;
/// Bodies of delivered records are dropped after this.
pub const BODY_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
/// Rows are deleted after this.
pub const ROW_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1_000;

const SCHEMA: &str = "PRAGMA journal_mode = WAL;
    PRAGMA foreign_keys = ON;
    CREATE TABLE IF NOT EXISTS notifications (
        id TEXT PRIMARY KEY,
        dedupe TEXT NOT NULL,
        settles TEXT,
        person TEXT NOT NULL,
        vault TEXT NOT NULL,
        kind TEXT NOT NULL,
        level TEXT NOT NULL,
        subject TEXT NOT NULL,
        summary TEXT NOT NULL,
        body TEXT,
        link TEXT,
        thread TEXT,
        created_ms INTEGER NOT NULL,
        settled_ms INTEGER
    );
    CREATE INDEX IF NOT EXISTS notifications_by_dedupe ON notifications (person, dedupe);
    CREATE INDEX IF NOT EXISTS notifications_by_settles ON notifications (settles);
    CREATE INDEX IF NOT EXISTS notifications_by_age ON notifications (created_ms);
    CREATE TABLE IF NOT EXISTS deliveries (
        notification TEXT NOT NULL REFERENCES notifications (id) ON DELETE CASCADE,
        channel TEXT NOT NULL,
        detail TEXT NOT NULL,
        quiet INTEGER NOT NULL,
        state TEXT NOT NULL,
        attempts INTEGER NOT NULL DEFAULT 0,
        next_attempt_ms INTEGER NOT NULL,
        last_error TEXT,
        reference TEXT,
        delivered_ms INTEGER,
        PRIMARY KEY (notification, channel)
    );
    CREATE INDEX IF NOT EXISTS deliveries_due ON deliveries (state, next_attempt_ms);
    CREATE TABLE IF NOT EXISTS channels (
        channel TEXT PRIMARY KEY,
        last_success_ms INTEGER,
        last_error TEXT,
        last_error_ms INTEGER
    );
    CREATE TABLE IF NOT EXISTS producer_state (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );";

/// A delivery's state.
pub const PENDING: &str = "pending";
pub const DELIVERED: &str = "delivered";
/// Failed with a configuration error; not retried.
pub const FAILED: &str = "failed";
/// Its record settled before it went out; never sent.
pub const SETTLED: &str = "settled";

/// A delivery whose time has come.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueDelivery {
    pub notification: Notification,
    pub channel: String,
    pub detail: NotificationDetail,
    pub quiet: bool,
    pub attempts: u32,
    /// Whether a record of the same person, vault and thread already went
    /// out on this channel.
    pub follows_thread: bool,
}

/// What `vulcan notify status` shows of the outbox.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct OutboxStatus {
    pub pending: usize,
    pub failed: usize,
    /// When the oldest undelivered record was made.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_pending_ms: Option<i64>,
    pub channels: Vec<ChannelHealth>,
    /// The latest deliveries that are pending or failed, newest first.
    pub undelivered: Vec<DeliveryRow>,
    /// The latest deliveries, newest first.
    pub recent: Vec<DeliveryRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChannelHealth {
    pub channel: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_success_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeliveryRow {
    pub notification: String,
    pub person: String,
    pub vault: String,
    pub kind: String,
    pub level: String,
    pub subject: String,
    pub channel: String,
    pub state: String,
    pub attempts: u32,
    pub created_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_attempt_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivered_ms: Option<i64>,
}

pub struct Outbox {
    connection: Connection,
}

impl Outbox {
    #[must_use]
    pub fn path(state_root: &Path) -> PathBuf {
        state_root.join(OUTBOX_FILE)
    }

    /// Opens (creating) the outbox under `state_root`.
    pub fn open(state_root: &Path) -> Result<Self, AppError> {
        let path = Self::path(state_root);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(AppError::operation)?;
        }
        let connection = Connection::open(&path).map_err(AppError::operation)?;
        connection
            .busy_timeout(std::time::Duration::from_secs(10))
            .map_err(AppError::operation)?;
        let version: i64 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(AppError::operation)?;
        if version > OUTBOX_VERSION {
            return Err(AppError::operation(format!(
                "the notification outbox is version {version}; this Vulcan reads version {OUTBOX_VERSION}"
            )));
        }
        connection
            .execute_batch(SCHEMA)
            .map_err(AppError::operation)?;
        vulcan_core::keep_wal_files(&connection).map_err(AppError::operation)?;
        connection
            .execute_batch(&format!("PRAGMA user_version = {OUTBOX_VERSION};"))
            .map_err(AppError::operation)?;
        Ok(Self { connection })
    }

    /// Opens the outbox only if it exists, for read-only reports.
    pub fn open_existing(state_root: &Path) -> Result<Option<Self>, AppError> {
        if Self::path(state_root).is_file() {
            Self::open(state_root).map(Some)
        } else {
            Ok(None)
        }
    }

    /// Stores `notification` with its planned deliveries. `Ok(false)` when
    /// it duplicates a record of the same person not yet settled (records
    /// that never settle dedupe for their row's lifetime).
    pub fn enqueue(
        &mut self,
        notification: &Notification,
        deliveries: &[PlannedDelivery],
        now_ms: i64,
    ) -> Result<bool, AppError> {
        let transaction = self.connection.transaction().map_err(AppError::operation)?;
        let duplicate = transaction
            .query_row(
                "SELECT 1 FROM notifications
                 WHERE person = ?1 AND dedupe = ?2 AND settled_ms IS NULL LIMIT 1",
                params![notification.person, notification.dedupe],
                |_| Ok(()),
            )
            .optional()
            .map_err(AppError::operation)?
            .is_some();
        if duplicate {
            return Ok(false);
        }
        transaction
            .execute(
                "INSERT INTO notifications (id, dedupe, settles, person, vault, kind, level,
                     subject, summary, body, link, thread, created_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    notification.id,
                    notification.dedupe,
                    notification.settles,
                    notification.person,
                    notification.vault,
                    notification.kind.as_str(),
                    notification.level.as_str(),
                    notification.subject,
                    notification.summary,
                    notification.body,
                    notification.link,
                    notification.thread,
                    notification.created_ms,
                ],
            )
            .map_err(AppError::operation)?;
        for delivery in deliveries {
            transaction
                .execute(
                    "INSERT OR IGNORE INTO deliveries
                         (notification, channel, detail, quiet, state, next_attempt_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        notification.id,
                        delivery.channel,
                        delivery.detail.as_str(),
                        delivery.quiet,
                        PENDING,
                        now_ms,
                    ],
                )
                .map_err(AppError::operation)?;
        }
        transaction.commit().map_err(AppError::operation)?;
        Ok(true)
    }

    /// Pending deliveries whose time has come, oldest first.
    pub fn due(&self, now_ms: i64, limit: usize) -> Result<Vec<DueDelivery>, AppError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT n.id, n.dedupe, n.settles, n.person, n.vault, n.kind, n.level,
                        n.subject, n.summary, n.body, n.link, n.thread, n.created_ms,
                        d.channel, d.detail, d.quiet, d.attempts,
                        EXISTS (
                            SELECT 1 FROM deliveries d2
                            JOIN notifications n2 ON n2.id = d2.notification
                            WHERE d2.channel = d.channel AND d2.state = 'delivered'
                              AND n2.person = n.person AND n2.vault = n.vault
                              AND COALESCE(n2.thread, n2.settles) = COALESCE(n.thread, n.settles)
                              AND n2.id != n.id
                        )
                 FROM deliveries d JOIN notifications n ON n.id = d.notification
                 WHERE d.state = 'pending' AND d.next_attempt_ms <= ?1
                 ORDER BY n.created_ms, n.id
                 LIMIT ?2",
            )
            .map_err(AppError::operation)?;
        let rows = statement
            .query_map(
                params![now_ms, i64::try_from(limit).unwrap_or(i64::MAX)],
                |row| {
                    Ok((
                        RawNotification {
                            id: row.get(0)?,
                            dedupe: row.get(1)?,
                            settles: row.get(2)?,
                            person: row.get(3)?,
                            vault: row.get(4)?,
                            kind: row.get(5)?,
                            level: row.get(6)?,
                            subject: row.get(7)?,
                            summary: row.get(8)?,
                            body: row.get(9)?,
                            link: row.get(10)?,
                            thread: row.get(11)?,
                            created_ms: row.get(12)?,
                        },
                        row.get::<_, String>(13)?,
                        row.get::<_, String>(14)?,
                        row.get::<_, bool>(15)?,
                        row.get::<_, u32>(16)?,
                        row.get::<_, bool>(17)?,
                    ))
                },
            )
            .map_err(AppError::operation)?;
        let mut due = Vec::new();
        for row in rows {
            let (raw, channel, detail, quiet, attempts, follows_thread) =
                row.map_err(AppError::operation)?;
            let Some(notification) = raw.into_notification() else {
                continue;
            };
            let detail = match detail.as_str() {
                "title" => NotificationDetail::Title,
                "minimal" => NotificationDetail::Minimal,
                _ => NotificationDetail::Full,
            };
            due.push(DueDelivery {
                notification,
                channel,
                detail,
                quiet,
                attempts,
                // SQL compares a missing thread with nothing, so an
                // unthreaded record never follows one.
                follows_thread,
            });
        }
        Ok(due)
    }

    pub fn mark_delivered(
        &self,
        notification: &str,
        channel: &str,
        reference: Option<&str>,
        now_ms: i64,
    ) -> Result<(), AppError> {
        self.connection
            .execute(
                "UPDATE deliveries SET state = 'delivered', attempts = attempts + 1,
                     reference = ?3, delivered_ms = ?4, last_error = NULL
                 WHERE notification = ?1 AND channel = ?2",
                params![notification, channel, reference, now_ms],
            )
            .map_err(AppError::operation)?;
        self.record_channel_success(channel, now_ms)
    }

    /// Records a failed attempt: a retryable error waits its backoff, a
    /// configuration error is final. Returns the attempts so far.
    pub fn mark_failed(
        &self,
        notification: &str,
        channel: &str,
        error: &DeliveryError,
        now_ms: i64,
    ) -> Result<u32, AppError> {
        let attempts: u32 = self
            .connection
            .query_row(
                "SELECT attempts FROM deliveries WHERE notification = ?1 AND channel = ?2",
                params![notification, channel],
                |row| row.get(0),
            )
            .map_err(AppError::operation)?;
        let attempts = attempts + 1;
        let state = if error.is_retryable() {
            PENDING
        } else {
            FAILED
        };
        self.connection
            .execute(
                "UPDATE deliveries SET state = ?3, attempts = ?4, next_attempt_ms = ?5,
                     last_error = ?6
                 WHERE notification = ?1 AND channel = ?2",
                params![
                    notification,
                    channel,
                    state,
                    attempts,
                    now_ms + retry_delay_ms(attempts),
                    error.message(),
                ],
            )
            .map_err(AppError::operation)?;
        self.record_channel_failure(channel, error, now_ms)?;
        Ok(attempts)
    }

    pub fn record_channel_success(&self, channel: &str, now_ms: i64) -> Result<(), AppError> {
        self.connection
            .execute(
                "INSERT INTO channels (channel, last_success_ms) VALUES (?1, ?2)
                 ON CONFLICT (channel) DO UPDATE SET last_success_ms = excluded.last_success_ms",
                params![channel, now_ms],
            )
            .map(|_| ())
            .map_err(AppError::operation)
    }

    pub fn record_channel_failure(
        &self,
        channel: &str,
        error: &DeliveryError,
        now_ms: i64,
    ) -> Result<(), AppError> {
        self.connection
            .execute(
                "INSERT INTO channels (channel, last_error, last_error_ms) VALUES (?1, ?2, ?3)
                 ON CONFLICT (channel) DO UPDATE SET last_error = excluded.last_error,
                     last_error_ms = excluded.last_error_ms",
                params![channel, error.to_string(), now_ms],
            )
            .map(|_| ())
            .map_err(AppError::operation)
    }

    /// Settles every record carrying `key`: its pending deliveries are never
    /// sent. Returns how many records it settled.
    pub fn settle(&self, key: &str, now_ms: i64) -> Result<usize, AppError> {
        self.connection
            .execute(
                "UPDATE deliveries SET state = 'settled'
                 WHERE state = 'pending' AND notification IN (
                     SELECT id FROM notifications WHERE settles = ?1 AND settled_ms IS NULL
                 )",
                params![key],
            )
            .map_err(AppError::operation)?;
        self.connection
            .execute(
                "UPDATE notifications SET settled_ms = ?2 WHERE settles = ?1 AND settled_ms IS NULL",
                params![key, now_ms],
            )
            .map_err(AppError::operation)
    }

    /// Drops the bodies of records delivered more than 7 days ago and the
    /// rows of records older than 30 days.
    pub fn prune(&self, now_ms: i64) -> Result<(), AppError> {
        self.connection
            .execute(
                "UPDATE notifications SET body = NULL
                 WHERE body IS NOT NULL AND created_ms < ?1
                   AND NOT EXISTS (
                       SELECT 1 FROM deliveries d
                       WHERE d.notification = notifications.id AND d.state = 'pending'
                   )",
                params![now_ms - BODY_RETENTION_MS],
            )
            .map_err(AppError::operation)?;
        self.connection
            .execute(
                "DELETE FROM notifications WHERE created_ms < ?1",
                params![now_ms - ROW_RETENTION_MS],
            )
            .map(|_| ())
            .map_err(AppError::operation)
    }

    pub fn status(&self, limit: usize) -> Result<OutboxStatus, AppError> {
        let count = |state: &str| -> Result<usize, AppError> {
            self.connection
                .query_row(
                    "SELECT COUNT(*) FROM deliveries WHERE state = ?1",
                    params![state],
                    |row| row.get::<_, i64>(0),
                )
                .map(|count| usize::try_from(count).unwrap_or_default())
                .map_err(AppError::operation)
        };
        let oldest_pending_ms = self
            .connection
            .query_row(
                "SELECT MIN(n.created_ms) FROM deliveries d
                 JOIN notifications n ON n.id = d.notification WHERE d.state = 'pending'",
                [],
                |row| row.get::<_, Option<i64>>(0),
            )
            .map_err(AppError::operation)?;
        let mut statement = self
            .connection
            .prepare(
                "SELECT channel, last_success_ms, last_error, last_error_ms FROM channels
                 ORDER BY channel",
            )
            .map_err(AppError::operation)?;
        let channels = statement
            .query_map([], |row| {
                Ok(ChannelHealth {
                    channel: row.get(0)?,
                    last_success_ms: row.get(1)?,
                    last_error: row.get(2)?,
                    last_error_ms: row.get(3)?,
                })
            })
            .map_err(AppError::operation)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(AppError::operation)?;
        Ok(OutboxStatus {
            pending: count(PENDING)?,
            failed: count(FAILED)?,
            oldest_pending_ms,
            channels,
            undelivered: self.rows("WHERE d.state IN ('pending', 'failed')", limit)?,
            recent: self.rows("", limit)?,
        })
    }

    fn rows(&self, filter: &str, limit: usize) -> Result<Vec<DeliveryRow>, AppError> {
        let mut statement = self
            .connection
            .prepare(&format!(
                "SELECT n.id, n.person, n.vault, n.kind, n.level, n.subject, d.channel, d.state,
                        d.attempts, n.created_ms, d.next_attempt_ms, d.last_error, d.delivered_ms
                 FROM deliveries d JOIN notifications n ON n.id = d.notification
                 {filter}
                 ORDER BY n.created_ms DESC, n.id DESC LIMIT ?1"
            ))
            .map_err(AppError::operation)?;
        let rows = statement
            .query_map(params![i64::try_from(limit).unwrap_or(i64::MAX)], |row| {
                let state: String = row.get(7)?;
                Ok(DeliveryRow {
                    notification: row.get(0)?,
                    person: row.get(1)?,
                    vault: row.get(2)?,
                    kind: row.get(3)?,
                    level: row.get(4)?,
                    subject: row.get(5)?,
                    channel: row.get(6)?,
                    attempts: row.get(8)?,
                    created_ms: row.get(9)?,
                    next_attempt_ms: (state == PENDING).then(|| row.get(10)).transpose()?,
                    last_error: row.get(11)?,
                    delivered_ms: row.get(12)?,
                    state,
                })
            })
            .map_err(AppError::operation)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(AppError::operation);
        rows
    }

    /// A value a producer keeps under `key`.
    pub fn state(&self, key: &str) -> Result<Option<String>, AppError> {
        self.connection
            .query_row(
                "SELECT value FROM producer_state WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()
            .map_err(AppError::operation)
    }

    pub fn set_state(&self, key: &str, value: &str) -> Result<(), AppError> {
        self.connection
            .execute(
                "INSERT INTO producer_state (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map(|_| ())
            .map_err(AppError::operation)
    }
}

struct RawNotification {
    id: String,
    dedupe: String,
    settles: Option<String>,
    person: String,
    vault: String,
    kind: String,
    level: String,
    subject: String,
    summary: String,
    body: Option<String>,
    link: Option<String>,
    thread: Option<String>,
    created_ms: i64,
}

impl RawNotification {
    fn into_notification(self) -> Option<Notification> {
        Some(Notification {
            id: self.id,
            dedupe: self.dedupe,
            settles: self.settles,
            person: self.person,
            vault: self.vault,
            kind: NotificationKind::parse(&self.kind)?,
            level: NotificationLevel::parse(&self.level)?,
            subject: self.subject,
            summary: self.summary,
            body: self.body.unwrap_or_default(),
            link: self.link,
            thread: self.thread,
            created_ms: self.created_ms,
        })
    }
}

fn retry_delay_ms(attempts: u32) -> i64 {
    let exponent = attempts.saturating_sub(1).min(16);
    (RETRY_BASE_MS << exponent).min(RETRY_MAX_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(dedupe: &str, settles: Option<&str>) -> Notification {
        let mut record = Notification::new(
            NotificationKind::Sync,
            NotificationLevel::Notify,
            "eric",
            "grimoire",
            dedupe,
            "Sync failed",
            "Body",
        );
        record.settles = settles.map(str::to_string);
        record.created_ms = 1_000;
        record
    }

    fn email() -> Vec<PlannedDelivery> {
        vec![PlannedDelivery {
            channel: "email".to_string(),
            detail: NotificationDetail::Full,
            quiet: false,
        }]
    }

    #[test]
    fn duplicates_of_unsettled_records_are_dropped() {
        let temp = tempfile::tempdir().expect("temp");
        let mut outbox = Outbox::open(temp.path()).expect("outbox");
        assert!(outbox
            .enqueue(&record("a", Some("p")), &email(), 1_000)
            .expect("enqueue"));
        assert!(!outbox
            .enqueue(&record("a", Some("p")), &email(), 1_000)
            .expect("enqueue"));
        assert_eq!(outbox.settle("p", 2_000).expect("settle"), 1);
        assert!(outbox
            .enqueue(&record("a", Some("p")), &email(), 3_000)
            .expect("enqueue"));
        // Records that never settle dedupe for their row's lifetime.
        assert!(outbox.enqueue(&record("b", None), &email(), 1_000).unwrap());
        assert!(!outbox.enqueue(&record("b", None), &email(), 1_000).unwrap());
    }

    #[test]
    fn failures_back_off_and_configuration_errors_are_final() {
        let temp = tempfile::tempdir().expect("temp");
        let mut outbox = Outbox::open(temp.path()).expect("outbox");
        let first = record("a", None);
        outbox.enqueue(&first, &email(), 1_000).expect("enqueue");
        let due = outbox.due(1_000, 10).expect("due");
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].notification, first);
        assert_eq!(
            outbox
                .mark_failed(
                    &first.id,
                    "email",
                    &DeliveryError::Retryable("timeout".into()),
                    1_000
                )
                .expect("failed"),
            1
        );
        assert!(outbox.due(30_999, 10).expect("due").is_empty());
        assert_eq!(outbox.due(31_000, 10).expect("due").len(), 1);
        outbox
            .mark_failed(
                &first.id,
                "email",
                &DeliveryError::Retryable("timeout".into()),
                31_000,
            )
            .expect("failed");
        assert!(outbox.due(90_999, 10).expect("due").is_empty());
        outbox
            .mark_failed(
                &first.id,
                "email",
                &DeliveryError::Configuration("535 authentication failed".into()),
                91_000,
            )
            .expect("failed");
        assert!(outbox.due(i64::MAX / 2, 10).expect("due").is_empty());
        let status = outbox.status(10).expect("status");
        assert_eq!((status.pending, status.failed), (0, 1));
        assert_eq!(status.undelivered[0].state, FAILED);
        assert!(status.channels[0]
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("535")));
        assert_eq!(retry_delay_ms(20), RETRY_MAX_MS);
    }

    #[test]
    fn settled_records_are_not_sent_and_threads_are_followed() {
        let temp = tempfile::tempdir().expect("temp");
        let mut outbox = Outbox::open(temp.path()).expect("outbox");
        let opening = record("open", Some("problem"));
        outbox.enqueue(&opening, &email(), 1_000).expect("enqueue");
        outbox
            .mark_delivered(&opening.id, "email", Some("<m@x>"), 1_500)
            .expect("delivered");
        let reminder = record("reminder", Some("problem"));
        outbox.enqueue(&reminder, &email(), 2_000).expect("enqueue");
        let due = outbox.due(2_000, 10).expect("due");
        assert!(due[0].follows_thread);
        outbox.settle("problem", 2_500).expect("settle");
        assert!(outbox.due(3_000, 10).expect("due").is_empty());
        let unthreaded = record("digest", None);
        outbox
            .enqueue(&unthreaded, &email(), 3_000)
            .expect("enqueue");
        let due = outbox.due(3_000, 10).expect("due");
        assert!(!due[0].follows_thread);
        let status = outbox.status(10).expect("status");
        assert_eq!(status.channels[0].last_success_ms, Some(1_500));
    }

    #[test]
    fn pruning_drops_old_bodies_then_rows() {
        let temp = tempfile::tempdir().expect("temp");
        let mut outbox = Outbox::open(temp.path()).expect("outbox");
        let old = record("a", None);
        outbox.enqueue(&old, &email(), 1_000).expect("enqueue");
        outbox
            .mark_delivered(&old.id, "email", None, 1_000)
            .expect("delivered");
        outbox.prune(1_000 + BODY_RETENTION_MS + 1).expect("prune");
        let body: Option<String> = outbox
            .connection
            .query_row("SELECT body FROM notifications", [], |row| row.get(0))
            .expect("row");
        assert_eq!(body, None);
        outbox.prune(1_000 + ROW_RETENTION_MS + 1).expect("prune");
        assert_eq!(outbox.status(10).expect("status").recent.len(), 0);
        outbox
            .set_state("digest:eric:v", "2026-12-29")
            .expect("state");
        assert_eq!(
            outbox.state("digest:eric:v").expect("state").as_deref(),
            Some("2026-12-29")
        );
    }
}
