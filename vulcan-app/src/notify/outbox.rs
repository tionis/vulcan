//! The device-local outbox (design §3.2): one row per notification record
//! and one per (record, channel) delivery, retried with backoff from 30
//! seconds doubling to an hour. Configuration errors are not retried.
//!
//! It lives in the device state directory (`daemon/notify.sqlite`), never in
//! the vault or the cache. Bodies are dropped 7 days after delivery; rows
//! live 30 days. Producers also keep their small state here (which
//! validation problems were told, the last digest day, the reminder
//! ledger, hub feed positions), and the action tokens of sent buttons and
//! the person's mutes live here (design §3.3, §5.1).

use super::hub::{Mute, MuteKind};
use super::{
    ActionTarget, ChannelAction, DeliveryError, Notification, NotificationAction,
    NotificationDetail, NotificationKind, NotificationLevel, PlannedDelivery, CLEARABLE_CHANNELS,
};
use crate::chat::state::{ReminderLedgerEntry, ReminderState};
use crate::AppError;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::path::{Path, PathBuf};

const OUTBOX_FILE: &str = "daemon/notify.sqlite";
const OUTBOX_VERSION: i64 = 3;
/// Clearing a sent notification is tried this often at most.
const CLEAR_ATTEMPTS: u32 = 5;
const RETRY_BASE_MS: i64 = 30_000;
const RETRY_MAX_MS: i64 = 3_600_000;
/// Bodies of delivered records are dropped after this.
pub const BODY_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
/// Rows are deleted after this.
pub const ROW_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1_000;
/// A forwarded problem's settlement is remembered this long, so a replayed
/// or reordered notice for it is dropped.
pub const FORWARD_SETTLED_RETENTION_MS: i64 = 90 * 24 * 60 * 60 * 1_000;
/// The most settled problems kept per forwarding device.
pub const MAX_FORWARD_SETTLED_PER_DEVICE: i64 = 2_000;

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
        settled_ms INTEGER,
        target TEXT,
        actions TEXT,
        plain INTEGER NOT NULL DEFAULT 0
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
        fallback INTEGER NOT NULL DEFAULT 0,
        withheld INTEGER NOT NULL DEFAULT 0,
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
    );
    CREATE TABLE IF NOT EXISTS action_tokens (
        token TEXT PRIMARY KEY,
        notification TEXT NOT NULL REFERENCES notifications (id) ON DELETE CASCADE,
        person TEXT NOT NULL,
        channel TEXT NOT NULL,
        action TEXT NOT NULL,
        created_ms INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS action_tokens_by_notification ON action_tokens (notification);
    CREATE TABLE IF NOT EXISTS reminders (
        person TEXT NOT NULL,
        vault TEXT NOT NULL,
        occurrence_id TEXT NOT NULL,
        task_key TEXT NOT NULL,
        task TEXT NOT NULL,
        path TEXT NOT NULL,
        text TEXT NOT NULL,
        notify_ms INTEGER NOT NULL,
        state TEXT NOT NULL,
        notification TEXT,
        updated_ms INTEGER NOT NULL,
        PRIMARY KEY (person, vault, occurrence_id)
    );
    CREATE TABLE IF NOT EXISTS mutes (
        person TEXT NOT NULL,
        vault TEXT NOT NULL,
        kind TEXT NOT NULL,
        value TEXT NOT NULL,
        label TEXT NOT NULL,
        until_ms INTEGER NOT NULL,
        PRIMARY KEY (person, vault, kind, value)
    );
    CREATE TABLE IF NOT EXISTS forward_devices (
        device TEXT PRIMARY KEY,
        state TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS listener_alive (
        start_ms INTEGER NOT NULL,
        end_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS forward_silences (
        start_ms INTEGER NOT NULL,
        end_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS forward_settled (
        device TEXT NOT NULL,
        problem TEXT NOT NULL,
        settled_ms INTEGER NOT NULL,
        PRIMARY KEY (device, problem)
    );";

/// Version 1 lacked actions, fallbacks, withheld buttons, tokens and the
/// reminder ledger; the tables are added by [`SCHEMA`], as is version 2's
/// missing `mutes`.
const MIGRATE_FROM_1: &str = "ALTER TABLE notifications ADD COLUMN target TEXT;
    ALTER TABLE notifications ADD COLUMN actions TEXT;
    ALTER TABLE deliveries ADD COLUMN fallback INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE deliveries ADD COLUMN withheld INTEGER NOT NULL DEFAULT 0;";

/// Adds `notifications.plain` to an outbox made before it. The column is
/// added without a version bump: an older binary names its columns and
/// ignores it, so downgrading keeps the outbox readable (plain-text records
/// then render as Markdown, which escapes raw HTML anyway).
///
/// Two daemons may open the outbox at once, so the check and the `ALTER`
/// run in one immediate transaction (the busy timeout waits for the other
/// writer), and a "duplicate column" error, should one still slip through,
/// counts as done.
fn add_plain_column(connection: &Connection) -> Result<(), AppError> {
    connection
        .execute_batch("BEGIN IMMEDIATE;")
        .map_err(AppError::operation)?;
    let result = add_plain_column_locked(connection);
    let end = if result.is_ok() {
        "COMMIT;"
    } else {
        "ROLLBACK;"
    };
    connection.execute_batch(end).map_err(AppError::operation)?;
    result
}

fn add_plain_column_locked(connection: &Connection) -> Result<(), AppError> {
    let exists = connection
        .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1")
        .and_then(|mut statement| statement.exists(["notifications"]))
        .map_err(AppError::operation)?;
    if !exists {
        // A new outbox: SCHEMA makes the table with the column.
        return Ok(());
    }
    let has_plain = connection
        .prepare("SELECT 1 FROM pragma_table_info('notifications') WHERE name = 'plain'")
        .and_then(|mut statement| statement.exists([]))
        .map_err(AppError::operation)?;
    if has_plain {
        return Ok(());
    }
    alter_plain_column(connection)
}

/// The `ALTER` itself; a column another daemon added first is no error.
fn alter_plain_column(connection: &Connection) -> Result<(), AppError> {
    match connection
        .execute_batch("ALTER TABLE notifications ADD COLUMN plain INTEGER NOT NULL DEFAULT 0;")
    {
        Err(error) if error.to_string().contains("duplicate column name") => Ok(()),
        other => other.map_err(AppError::operation),
    }
}

/// A delivery's state.
pub const PENDING: &str = "pending";
pub const DELIVERED: &str = "delivered";
/// Failed with a configuration error; not retried.
pub const FAILED: &str = "failed";
/// Its record settled before it went out; never sent.
pub const SETTLED: &str = "settled";
/// Delivered, then its record settled: to be taken back on the channel.
pub const CLEARING: &str = "clearing";
/// Taken back (or given up on taking back).
pub const CLEARED: &str = "cleared";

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
    /// Sent in place of another channel that failed.
    pub fallback: bool,
}

/// A delivered notification to take back on its channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueClear {
    pub notification: String,
    pub person: String,
    pub vault: String,
    pub channel: String,
    /// What the channel returned when it sent the notification.
    pub reference: String,
}

/// What a pressed button's token stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAction {
    pub notification: Notification,
    /// The record settled already: the press is too late.
    pub settled: bool,
    pub person: String,
    pub channel: String,
    pub action: NotificationAction,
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
        if version == 1 {
            connection
                .execute_batch(MIGRATE_FROM_1)
                .map_err(AppError::operation)?;
        }
        add_plain_column(&connection)?;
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
                     subject, summary, body, link, thread, created_ms, target, actions, plain)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                     ?16)",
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
                    notification
                        .target
                        .as_ref()
                        .and_then(|target| serde_json::to_string(target).ok()),
                    (!notification.actions.is_empty())
                        .then(|| serde_json::to_string(&notification.actions).ok())
                        .flatten(),
                    notification.plain_text,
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
            .prepare(&format!(
                "SELECT {NOTIFICATION_COLUMNS},
                        d.channel, d.detail, d.quiet, d.attempts, d.fallback,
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
                 LIMIT ?2"
            ))
            .map_err(AppError::operation)?;
        let rows = statement
            .query_map(
                params![now_ms, i64::try_from(limit).unwrap_or(i64::MAX)],
                |row| {
                    Ok((
                        RawNotification::from_row(row)?,
                        row.get::<_, String>(NOTIFICATION_COLUMN_COUNT)?,
                        row.get::<_, String>(NOTIFICATION_COLUMN_COUNT + 1)?,
                        row.get::<_, bool>(NOTIFICATION_COLUMN_COUNT + 2)?,
                        row.get::<_, u32>(NOTIFICATION_COLUMN_COUNT + 3)?,
                        row.get::<_, bool>(NOTIFICATION_COLUMN_COUNT + 4)?,
                        row.get::<_, bool>(NOTIFICATION_COLUMN_COUNT + 5)?,
                    ))
                },
            )
            .map_err(AppError::operation)?;
        let mut due = Vec::new();
        for row in rows {
            let (raw, channel, detail, quiet, attempts, fallback, follows_thread) =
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
                fallback,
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
    /// sent, its tokens expire, and where it was delivered on a channel that
    /// can take it back, it is queued to be cleared there. Returns how many
    /// records it settled.
    pub fn settle(&self, key: &str, now_ms: i64) -> Result<usize, AppError> {
        self.settle_where("settles = ?1", key, now_ms)
    }

    /// Settles the record `id` alone, as [`Self::settle`] does.
    pub fn settle_record(&self, id: &str, now_ms: i64) -> Result<usize, AppError> {
        self.settle_where("id = ?1", id, now_ms)
    }

    fn settle_where(&self, filter: &str, value: &str, now_ms: i64) -> Result<usize, AppError> {
        let records = format!("SELECT id FROM notifications WHERE {filter} AND settled_ms IS NULL");
        self.connection
            .execute(
                &format!(
                    "UPDATE deliveries SET state = 'settled'
                     WHERE state = 'pending' AND notification IN ({records})"
                ),
                params![value],
            )
            .map_err(AppError::operation)?;
        let clearable = CLEARABLE_CHANNELS
            .iter()
            .map(|channel| format!("'{channel}'"))
            .collect::<Vec<_>>()
            .join(", ");
        self.connection
            .execute(
                &format!(
                    "UPDATE deliveries SET state = 'clearing', attempts = 0, next_attempt_ms = ?2,
                         last_error = NULL
                     WHERE state = 'delivered' AND reference IS NOT NULL
                       AND channel IN ({clearable}) AND notification IN ({records})"
                ),
                params![value, now_ms],
            )
            .map_err(AppError::operation)?;
        self.connection
            .execute(
                &format!("DELETE FROM action_tokens WHERE notification IN ({records})"),
                params![value],
            )
            .map_err(AppError::operation)?;
        self.connection
            .execute(
                &format!(
                    "UPDATE notifications SET settled_ms = ?2
                     WHERE {filter} AND settled_ms IS NULL"
                ),
                params![value, now_ms],
            )
            .map_err(AppError::operation)
    }

    /// Sent notifications whose records settled, to take back now.
    pub fn due_clears(&self, now_ms: i64, limit: usize) -> Result<Vec<DueClear>, AppError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT d.notification, n.person, n.vault, d.channel, d.reference
                 FROM deliveries d JOIN notifications n ON n.id = d.notification
                 WHERE d.state = 'clearing' AND d.next_attempt_ms <= ?1
                 ORDER BY d.next_attempt_ms LIMIT ?2",
            )
            .map_err(AppError::operation)?;
        let rows = statement
            .query_map(
                params![now_ms, i64::try_from(limit).unwrap_or(i64::MAX)],
                |row| {
                    Ok(DueClear {
                        notification: row.get(0)?,
                        person: row.get(1)?,
                        vault: row.get(2)?,
                        channel: row.get(3)?,
                        reference: row.get(4)?,
                    })
                },
            )
            .map_err(AppError::operation)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(AppError::operation);
        rows
    }

    /// Records the outcome of taking back a notification: done, or failed
    /// and tried again later, up to a few times (clearing is best effort).
    pub fn mark_cleared(
        &self,
        notification: &str,
        channel: &str,
        error: Option<&DeliveryError>,
        now_ms: i64,
    ) -> Result<(), AppError> {
        let attempts: u32 = self
            .connection
            .query_row(
                "SELECT attempts FROM deliveries WHERE notification = ?1 AND channel = ?2",
                params![notification, channel],
                |row| row.get(0),
            )
            .map_err(AppError::operation)?;
        let attempts = attempts + 1;
        let retry = error.is_some_and(|error| error.is_retryable() && attempts < CLEAR_ATTEMPTS);
        self.connection
            .execute(
                "UPDATE deliveries SET state = ?3, attempts = ?4, next_attempt_ms = ?5,
                     last_error = ?6
                 WHERE notification = ?1 AND channel = ?2",
                params![
                    notification,
                    channel,
                    if retry { CLEARING } else { CLEARED },
                    attempts,
                    now_ms + retry_delay_ms(attempts),
                    error.map(DeliveryError::message),
                ],
            )
            .map(|_| ())
            .map_err(AppError::operation)
    }

    /// Adds a delivery of `notification` on `channel` in place of one that
    /// failed (design §7.2), unless the record already has one there.
    /// Returns whether it added one.
    pub fn fall_back(
        &self,
        notification: &str,
        channel: &str,
        detail: NotificationDetail,
        quiet: bool,
        now_ms: i64,
    ) -> Result<bool, AppError> {
        self.connection
            .execute(
                "INSERT OR IGNORE INTO deliveries
                     (notification, channel, detail, quiet, state, next_attempt_ms, fallback)
                 VALUES (?1, ?2, ?3, ?4, 'pending', ?5, 1)",
                params![notification, channel, detail.as_str(), quiet, now_ms],
            )
            .map(|changed| changed > 0)
            .map_err(AppError::operation)
    }

    /// Records not yet delivered on `channel` that were made before
    /// `created_before_ms` (pending, or failed for good) and have no
    /// delivery on `other`: the candidates for a fallback.
    pub fn undelivered_without(
        &self,
        channel: &str,
        other: &str,
        created_before_ms: i64,
    ) -> Result<Vec<Notification>, AppError> {
        let mut statement = self
            .connection
            .prepare(&format!(
                "SELECT {NOTIFICATION_COLUMNS}
                 FROM deliveries d JOIN notifications n ON n.id = d.notification
                 WHERE d.channel = ?1 AND d.state IN ('pending', 'failed')
                   AND n.created_ms < ?3 AND n.settled_ms IS NULL
                   AND NOT EXISTS (
                       SELECT 1 FROM deliveries o WHERE o.notification = n.id AND o.channel = ?2
                   )
                 ORDER BY n.created_ms LIMIT 100"
            ))
            .map_err(AppError::operation)?;
        let rows = statement
            .query_map(
                params![channel, other, created_before_ms],
                RawNotification::from_row,
            )
            .map_err(AppError::operation)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(AppError::operation)?;
        Ok(rows
            .into_iter()
            .filter_map(RawNotification::into_notification)
            .collect())
    }

    /// Marks a delivered notification as sent without its buttons (the
    /// channel could not take presses), so [`Self::requeue_withheld`] sends
    /// it again with them.
    pub fn mark_withheld(&self, notification: &str, channel: &str) -> Result<(), AppError> {
        self.connection
            .execute(
                "UPDATE deliveries SET withheld = 1 WHERE notification = ?1 AND channel = ?2",
                params![notification, channel],
            )
            .map(|_| ())
            .map_err(AppError::operation)
    }

    /// Sends again, now, the notifications delivered on `channel` without
    /// their buttons whose records are still open. Returns how many.
    pub fn requeue_withheld(&self, channel: &str, now_ms: i64) -> Result<usize, AppError> {
        self.connection
            .execute(
                "UPDATE deliveries SET state = 'pending', withheld = 0, next_attempt_ms = ?2
                 WHERE channel = ?1 AND withheld = 1 AND state = 'delivered'
                   AND notification IN (SELECT id FROM notifications WHERE settled_ms IS NULL)",
                params![channel, now_ms],
            )
            .map_err(AppError::operation)
    }

    /// Issues a token for each of `actions` that acts (Open needs none),
    /// bound to the person, channel and record (design §5.1).
    pub fn issue_tokens(
        &self,
        notification: &Notification,
        channel: &str,
        actions: &[NotificationAction],
        now_ms: i64,
    ) -> Result<Vec<ChannelAction>, AppError> {
        actions
            .iter()
            .map(|action| {
                let token = (*action != NotificationAction::Open).then(super::new_action_token);
                if let Some(token) = &token {
                    self.connection
                        .execute(
                            "INSERT INTO action_tokens
                                 (token, notification, person, channel, action, created_ms)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                            params![
                                token,
                                notification.id,
                                notification.person,
                                channel,
                                action.to_json(),
                                now_ms
                            ],
                        )
                        .map_err(AppError::operation)?;
                }
                Ok(ChannelAction {
                    label: action.label(),
                    token,
                    text_input: action.text_input(),
                    // Allowing a permission needs an unlocked device.
                    authentication_required: matches!(
                        action,
                        NotificationAction::Answer {
                            permission: Some(super::PermissionAnswer::Allow),
                            ..
                        }
                    ),
                })
            })
            .collect()
    }

    /// What `token` stands for, while it lives: until its record settles
    /// (when it is deleted) or for 30 days.
    pub fn resolve_token(
        &self,
        token: &str,
        now_ms: i64,
    ) -> Result<Option<ResolvedAction>, AppError> {
        let row = self
            .connection
            .query_row(
                &format!(
                    "SELECT {NOTIFICATION_COLUMNS}, n.settled_ms, t.person, t.channel, t.action
                     FROM action_tokens t JOIN notifications n ON n.id = t.notification
                     WHERE t.token = ?1 AND t.created_ms >= ?2"
                ),
                params![token, now_ms - ROW_RETENTION_MS],
                |row| {
                    Ok((
                        RawNotification::from_row(row)?,
                        row.get::<_, Option<i64>>(NOTIFICATION_COLUMN_COUNT)?,
                        row.get::<_, String>(NOTIFICATION_COLUMN_COUNT + 1)?,
                        row.get::<_, String>(NOTIFICATION_COLUMN_COUNT + 2)?,
                        row.get::<_, String>(NOTIFICATION_COLUMN_COUNT + 3)?,
                    ))
                },
            )
            .optional()
            .map_err(AppError::operation)?;
        Ok(row.and_then(|(raw, settled, person, channel, action)| {
            Some(ResolvedAction {
                notification: raw.into_notification()?,
                settled: settled.is_some(),
                person,
                channel,
                action: serde_json::from_str(&action).ok()?,
            })
        }))
    }

    /// The reminder ledger of `person` in `vault`, in the shape the chat
    /// adapters' planner compares with (`chat::reminders::reminder_steps`).
    pub fn reminder_entries(
        &self,
        person: &str,
        vault: &str,
    ) -> Result<Vec<ReminderLedgerEntry>, AppError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT occurrence_id, task_key, task, path, text, notify_ms, state, updated_ms
                 FROM reminders WHERE person = ?1 AND vault = ?2 ORDER BY notify_ms",
            )
            .map_err(AppError::operation)?;
        let rows = statement
            .query_map(params![person, vault], |row| {
                Ok(ReminderLedgerEntry {
                    chat_id: 0,
                    vault: vault.to_string(),
                    occurrence_id: row.get(0)?,
                    task_key: row.get(1)?,
                    task: row.get(2)?,
                    path: row.get(3)?,
                    text: row.get(4)?,
                    notify_ms: row.get(5)?,
                    state: ReminderState::parse(&row.get::<_, String>(6)?),
                    message_id: None,
                    updated_ms: row.get(7)?,
                    actions: Vec::new(),
                })
            })
            .map_err(AppError::operation)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(AppError::operation);
        rows
    }

    /// Records a reminder occurrence for `person`, with the record that
    /// carries it when one was made.
    pub fn put_reminder(
        &self,
        person: &str,
        entry: &ReminderLedgerEntry,
        notification: Option<&str>,
    ) -> Result<(), AppError> {
        self.connection
            .execute(
                "INSERT INTO reminders (person, vault, occurrence_id, task_key, task, path, text,
                     notify_ms, state, notification, updated_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT (person, vault, occurrence_id) DO UPDATE SET
                     task_key = excluded.task_key, task = excluded.task, path = excluded.path,
                     text = excluded.text, notify_ms = excluded.notify_ms,
                     state = excluded.state,
                     notification = COALESCE(excluded.notification, reminders.notification),
                     updated_ms = excluded.updated_ms",
                params![
                    person,
                    entry.vault,
                    entry.occurrence_id,
                    entry.task_key,
                    entry.task,
                    entry.path,
                    entry.text,
                    entry.notify_ms,
                    entry.state.as_str(),
                    notification,
                    entry.updated_ms,
                ],
            )
            .map(|_| ())
            .map_err(AppError::operation)
    }

    /// Marks the ledger entry of a reminder occurrence resolved, after a
    /// press acted on it.
    pub fn resolve_reminder(
        &self,
        person: &str,
        vault: &str,
        occurrence_id: &str,
        now_ms: i64,
    ) -> Result<(), AppError> {
        self.connection
            .execute(
                "UPDATE reminders SET state = 'resolved', updated_ms = ?4
                 WHERE person = ?1 AND vault = ?2 AND occurrence_id = ?3",
                params![person, vault, occurrence_id, now_ms],
            )
            .map(|_| ())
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
            .execute("DELETE FROM mutes WHERE until_ms <= ?1", params![now_ms])
            .map_err(AppError::operation)?;
        self.connection
            .execute(
                "DELETE FROM forward_settled WHERE settled_ms < ?1",
                params![now_ms - FORWARD_SETTLED_RETENTION_MS],
            )
            .map_err(AppError::operation)?;
        for table in ["listener_alive", "forward_silences"] {
            self.connection
                .execute(
                    &format!("DELETE FROM {table} WHERE end_ms < ?1"),
                    params![now_ms - FORWARD_SETTLED_RETENTION_MS],
                )
                .map_err(AppError::operation)?;
        }
        self.connection
            .execute(
                "DELETE FROM reminders WHERE state IN ('expired', 'resolved') AND updated_ms < ?1",
                params![now_ms - ROW_RETENTION_MS],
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

    /// Mutes `mute`'s thread or sender until its `until_ms`, replacing an
    /// earlier mute of the same.
    pub fn put_mute(&self, mute: &Mute) -> Result<(), AppError> {
        self.connection
            .execute(
                "INSERT INTO mutes (person, vault, kind, value, label, until_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (person, vault, kind, value)
                 DO UPDATE SET label = excluded.label, until_ms = excluded.until_ms",
                params![
                    mute.person,
                    mute.vault,
                    mute.kind.as_str(),
                    mute.value,
                    mute.label,
                    mute.until_ms
                ],
            )
            .map(|_| ())
            .map_err(AppError::operation)
    }

    /// The mutes in force at `now_ms`, of `person` when given, soonest to
    /// end first; ended ones are deleted.
    pub fn mutes(&self, person: Option<&str>, now_ms: i64) -> Result<Vec<Mute>, AppError> {
        self.connection
            .execute("DELETE FROM mutes WHERE until_ms <= ?1", params![now_ms])
            .map_err(AppError::operation)?;
        let mut statement = self
            .connection
            .prepare(
                "SELECT person, vault, kind, value, label, until_ms FROM mutes
                 WHERE ?1 IS NULL OR person = ?1 ORDER BY until_ms, person, vault, value",
            )
            .map_err(AppError::operation)?;
        let rows = statement
            .query_map(params![person], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            })
            .map_err(AppError::operation)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(AppError::operation)?;
        Ok(rows
            .into_iter()
            .filter_map(|(person, vault, kind, value, label, until_ms)| {
                Some(Mute {
                    person,
                    vault,
                    kind: MuteKind::parse(&kind)?,
                    value,
                    label,
                    until_ms,
                })
            })
            .collect())
    }

    /// Ends the mutes of `person` that `filter` keeps. Returns how many.
    pub fn remove_mutes(
        &self,
        person: Option<&str>,
        now_ms: i64,
        filter: impl Fn(&Mute) -> bool,
    ) -> Result<usize, AppError> {
        let mut removed = 0;
        for mute in self.mutes(person, now_ms)? {
            if filter(&mute) {
                removed += self
                    .connection
                    .execute(
                        "DELETE FROM mutes
                         WHERE person = ?1 AND vault = ?2 AND kind = ?3 AND value = ?4",
                        params![mute.person, mute.vault, mute.kind.as_str(), mute.value],
                    )
                    .map_err(AppError::operation)?;
            }
        }
        Ok(removed)
    }

    /// The `settles` keys starting with `prefix` of records not yet settled,
    /// each with its person, such as the asks whose records wait for them
    /// to settle on the hub.
    pub fn open_settle_keys(&self, prefix: &str) -> Result<Vec<(String, String)>, AppError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT DISTINCT person, settles FROM notifications
                 WHERE settled_ms IS NULL AND settles IS NOT NULL
                   AND substr(settles, 1, length(?1)) = ?1
                 ORDER BY person, settles",
            )
            .map_err(AppError::operation)?;
        let keys = statement
            .query_map(params![prefix], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(AppError::operation)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(AppError::operation);
        keys
    }

    /// How many records whose dedupe key starts with `prefix` were made
    /// after `since_ms`: an ingress source's records for its rate limit.
    /// The stored state of a forwarding device, as its module writes it.
    pub fn forward_device(&self, device: &str) -> Result<Option<String>, AppError> {
        self.connection
            .query_row(
                "SELECT state FROM forward_devices WHERE device = ?1",
                params![device],
                |row| row.get(0),
            )
            .optional()
            .map_err(AppError::operation)
    }

    /// Every forwarding device's stored state, by name.
    pub fn forward_devices(&self) -> Result<Vec<(String, String)>, AppError> {
        let mut statement = self
            .connection
            .prepare("SELECT device, state FROM forward_devices ORDER BY device")
            .map_err(AppError::operation)?;
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(AppError::operation)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(AppError::operation);
        rows
    }

    pub fn put_forward_device(&self, device: &str, state: &str) -> Result<(), AppError> {
        self.connection
            .execute(
                "INSERT INTO forward_devices (device, state) VALUES (?1, ?2)
                 ON CONFLICT (device) DO UPDATE SET state = excluded.state",
                params![device, state],
            )
            .map(|_| ())
            .map_err(AppError::operation)
    }

    /// Removes a device's state and settled problems; `Ok(false)` when it
    /// had no state.
    pub fn forget_forward_device(&self, device: &str) -> Result<bool, AppError> {
        self.connection
            .execute(
                "DELETE FROM forward_settled WHERE device = ?1",
                params![device],
            )
            .map_err(AppError::operation)?;
        self.connection
            .execute(
                "DELETE FROM forward_devices WHERE device = ?1",
                params![device],
            )
            .map(|deleted| deleted > 0)
            .map_err(AppError::operation)
    }

    /// The unsettled `settles` keys starting with `prefix`, each with the
    /// creation time of its newest open record.
    pub fn open_settles_newest(&self, prefix: &str) -> Result<Vec<(String, i64)>, AppError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT settles, MAX(created_ms) FROM notifications
                 WHERE settled_ms IS NULL AND settles IS NOT NULL
                   AND substr(settles, 1, length(?1)) = ?1
                 GROUP BY settles ORDER BY settles",
            )
            .map_err(AppError::operation)?;
        let rows = statement
            .query_map(params![prefix], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(AppError::operation)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(AppError::operation);
        rows
    }

    /// Whether a device's forwarded problem was settled by its fixed notice
    /// in the last [`FORWARD_SETTLED_RETENTION_MS`].
    pub fn forward_settled(&self, device: &str, problem: &str) -> Result<bool, AppError> {
        self.connection
            .prepare("SELECT 1 FROM forward_settled WHERE device = ?1 AND problem = ?2")
            .and_then(|mut statement| statement.exists(params![device, problem]))
            .map_err(AppError::operation)
    }

    /// Remembers that a device's fixed notice settled `problem`, keeping at
    /// most [`MAX_FORWARD_SETTLED_PER_DEVICE`] rows per device (the oldest
    /// go first).
    pub fn put_forward_settled(
        &self,
        device: &str,
        problem: &str,
        now_ms: i64,
    ) -> Result<(), AppError> {
        self.connection
            .execute(
                "INSERT INTO forward_settled (device, problem, settled_ms) VALUES (?1, ?2, ?3)
                 ON CONFLICT (device, problem) DO UPDATE SET settled_ms = excluded.settled_ms",
                params![device, problem, now_ms],
            )
            .map_err(AppError::operation)?;
        self.connection
            .execute(
                "DELETE FROM forward_settled WHERE device = ?1 AND rowid NOT IN (
                     SELECT rowid FROM forward_settled WHERE device = ?1
                     ORDER BY settled_ms DESC, rowid DESC LIMIT ?2
                 )",
                params![device, MAX_FORWARD_SETTLED_PER_DEVICE],
            )
            .map(|_| ())
            .map_err(AppError::operation)
    }

    /// How many problems a device's fixed notices settled since `since_ms`.
    pub fn forward_settled_since(&self, device: &str, since_ms: i64) -> Result<usize, AppError> {
        self.connection
            .query_row(
                "SELECT COUNT(*) FROM forward_settled WHERE device = ?1 AND settled_ms > ?2",
                params![device, since_ms],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| usize::try_from(count).unwrap_or_default())
            .map_err(AppError::operation)
    }

    pub fn count_since(&self, prefix: &str, since_ms: i64) -> Result<usize, AppError> {
        self.connection
            .query_row(
                "SELECT COUNT(*) FROM notifications
                 WHERE substr(dedupe, 1, length(?1)) = ?1 AND created_ms > ?2",
                params![prefix, since_ms],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| usize::try_from(count).unwrap_or_default())
            .map_err(AppError::operation)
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

    pub fn remove_state(&self, key: &str) -> Result<(), AppError> {
        self.connection
            .execute("DELETE FROM producer_state WHERE key = ?1", params![key])
            .map(|_| ())
            .map_err(AppError::operation)
    }

    /// Records that the ingress listener runs at `now_ms`: the latest span
    /// grows when its end is at most `gap_ms` ago, and a new one starts
    /// otherwise.
    pub fn mark_listener_alive(&self, now_ms: i64, gap_ms: i64) -> Result<(), AppError> {
        // Spans that end in the future (the clock was set back) end now,
        // so the latest one keeps growing instead of a row a minute.
        self.connection
            .execute(
                "UPDATE listener_alive SET start_ms = MIN(start_ms, ?1), end_ms = ?1
                 WHERE end_ms > ?1",
                params![now_ms],
            )
            .map_err(AppError::operation)?;
        let extended = self
            .connection
            .execute(
                "UPDATE listener_alive SET end_ms = ?1
                 WHERE rowid = (SELECT rowid FROM listener_alive ORDER BY end_ms DESC LIMIT 1)
                   AND end_ms >= ?2 AND end_ms <= ?1",
                params![now_ms, now_ms - gap_ms],
            )
            .map_err(AppError::operation)?;
        if extended == 0 {
            self.connection
                .execute(
                    "INSERT INTO listener_alive (start_ms, end_ms) VALUES (?1, ?1)",
                    params![now_ms],
                )
                .map_err(AppError::operation)?;
        }
        Ok(())
    }

    /// The spans the listener ran in that end at or after `since_ms`, and
    /// the last one that ended before it, oldest first: a gap that began
    /// before `since_ms` lies between that span and the next.
    pub fn listener_spans(&self, since_ms: i64) -> Result<Vec<(i64, i64)>, AppError> {
        self.spans_with_previous("listener_alive", since_ms, true)
    }

    /// Records a time nobody reported, counted as downtime for staleness.
    pub fn put_forward_silence(&self, start_ms: i64, end_ms: i64) -> Result<(), AppError> {
        self.connection
            .execute(
                "INSERT INTO forward_silences (start_ms, end_ms) VALUES (?1, ?2)",
                params![start_ms, end_ms],
            )
            .map(|_| ())
            .map_err(AppError::operation)
    }

    /// The silences that end at or after `since_ms`, oldest first.
    pub fn forward_silences(&self, since_ms: i64) -> Result<Vec<(i64, i64)>, AppError> {
        self.spans("forward_silences", since_ms)
    }

    fn spans(&self, table: &str, since_ms: i64) -> Result<Vec<(i64, i64)>, AppError> {
        self.spans_with_previous(table, since_ms, false)
    }

    fn spans_with_previous(
        &self,
        table: &str,
        since_ms: i64,
        previous: bool,
    ) -> Result<Vec<(i64, i64)>, AppError> {
        let before = if previous {
            format!(
                " OR rowid = (SELECT rowid FROM {table} WHERE end_ms < ?1 \
                 ORDER BY end_ms DESC LIMIT 1)"
            )
        } else {
            String::new()
        };
        let mut statement = self
            .connection
            .prepare(&format!(
                "SELECT start_ms, end_ms FROM {table} WHERE end_ms >= ?1{before} ORDER BY start_ms"
            ))
            .map_err(AppError::operation)?;
        let rows = statement
            .query_map(params![since_ms], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(AppError::operation)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(AppError::operation);
        rows
    }
}

/// The columns [`RawNotification::from_row`] reads, in order.
const NOTIFICATION_COLUMNS: &str = "n.id, n.dedupe, n.settles, n.person, n.vault, n.kind, \
    n.level, n.subject, n.summary, n.body, n.link, n.thread, n.created_ms, n.target, n.actions, \
    n.plain";
/// How many columns [`NOTIFICATION_COLUMNS`] names.
const NOTIFICATION_COLUMN_COUNT: usize = 16;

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
    target: Option<String>,
    actions: Option<String>,
    plain: bool,
}

impl RawNotification {
    /// Reads [`NOTIFICATION_COLUMNS`], the row's first
    /// [`NOTIFICATION_COLUMN_COUNT`] columns.
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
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
            target: row.get(13)?,
            actions: row.get(14)?,
            plain: row.get(15)?,
        })
    }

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
            target: self
                .target
                .and_then(|target| serde_json::from_str::<ActionTarget>(&target).ok()),
            actions: self
                .actions
                .and_then(|actions| serde_json::from_str(&actions).ok())
                .unwrap_or_default(),
            plain_text: self.plain,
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

    fn home_assistant() -> Vec<PlannedDelivery> {
        vec![PlannedDelivery {
            channel: "home_assistant".to_string(),
            detail: NotificationDetail::Title,
            quiet: false,
        }]
    }

    #[test]
    fn tokens_resolve_until_their_record_settles_and_clears_are_queued() {
        let temp = tempfile::tempdir().expect("temp");
        let mut outbox = Outbox::open(temp.path()).expect("outbox");
        let reminder = record("r", Some("reminder:v:1")).acting(
            ActionTarget::Reminder {
                occurrence: "1".to_string(),
            },
            vec![NotificationAction::Done, NotificationAction::Open],
        );
        outbox
            .enqueue(&reminder, &home_assistant(), 1_000)
            .expect("enqueue");
        let due = outbox.due(1_000, 10).expect("due");
        assert_eq!(due[0].notification.actions.len(), 2);
        assert_eq!(due[0].notification.target, reminder.target);
        let actions = outbox
            .issue_tokens(&reminder, "home_assistant", &reminder.actions, 1_000)
            .expect("tokens");
        assert_eq!(actions[0].label, "Done");
        assert_eq!(actions[1].token, None);
        let token = actions[0].token.clone().expect("token");
        let resolved = outbox
            .resolve_token(&token, 2_000)
            .expect("resolve")
            .expect("known");
        assert_eq!(resolved.action, NotificationAction::Done);
        assert_eq!(
            (resolved.person.as_str(), resolved.channel.as_str()),
            ("eric", "home_assistant")
        );
        assert!(!resolved.settled);
        assert!(outbox
            .resolve_token(&token, 1_000 + ROW_RETENTION_MS + 1)
            .expect("resolve")
            .is_none());
        outbox
            .mark_delivered(
                &reminder.id,
                "home_assistant",
                Some("mobile_app_a/x"),
                1_500,
            )
            .expect("delivered");
        assert_eq!(outbox.settle("reminder:v:1", 3_000).expect("settle"), 1);
        assert!(outbox
            .resolve_token(&token, 3_000)
            .expect("resolve")
            .is_none());
        let clears = outbox.due_clears(3_000, 10).expect("clears");
        assert_eq!(clears.len(), 1);
        assert_eq!(clears[0].reference, "mobile_app_a/x");
        outbox
            .mark_cleared(
                &reminder.id,
                "home_assistant",
                Some(&DeliveryError::Retryable("down".into())),
                3_000,
            )
            .expect("cleared");
        assert!(outbox.due_clears(3_000, 10).expect("clears").is_empty());
        assert_eq!(outbox.due_clears(33_000, 10).expect("clears").len(), 1);
        outbox
            .mark_cleared(&reminder.id, "home_assistant", None, 33_000)
            .expect("cleared");
        assert!(outbox
            .due_clears(i64::MAX / 2, 10)
            .expect("clears")
            .is_empty());
        // An email delivery is never cleared.
        let mail = record("m", Some("k"));
        outbox.enqueue(&mail, &email(), 4_000).expect("enqueue");
        outbox
            .mark_delivered(&mail.id, "email", Some("<m@x>"), 4_000)
            .expect("delivered");
        outbox.settle_record(&mail.id, 5_000).expect("settle");
        assert!(outbox
            .due_clears(i64::MAX / 2, 10)
            .expect("clears")
            .is_empty());
    }

    #[test]
    fn fallbacks_and_withheld_buttons() {
        let temp = tempfile::tempdir().expect("temp");
        let mut outbox = Outbox::open(temp.path()).expect("outbox");
        let ask = record("a", Some("ask:1"));
        outbox
            .enqueue(&ask, &home_assistant(), 1_000)
            .expect("enqueue");
        assert!(outbox
            .undelivered_without("home_assistant", "email", 1_000)
            .expect("overdue")
            .is_empty());
        let overdue = outbox
            .undelivered_without("home_assistant", "email", 1_001)
            .expect("overdue");
        assert_eq!(overdue.len(), 1);
        assert!(outbox
            .fall_back(&ask.id, "email", NotificationDetail::Full, false, 2_000)
            .expect("fall back"));
        assert!(!outbox
            .fall_back(&ask.id, "email", NotificationDetail::Full, false, 2_000)
            .expect("fall back"));
        assert!(outbox
            .undelivered_without("home_assistant", "email", 10_000)
            .expect("overdue")
            .is_empty());
        let due = outbox.due(2_000, 10).expect("due");
        assert!(due
            .iter()
            .any(|delivery| delivery.channel == "email" && delivery.fallback));
        assert!(due
            .iter()
            .any(|delivery| delivery.channel == "home_assistant" && !delivery.fallback));

        outbox
            .mark_delivered(&ask.id, "home_assistant", Some("s/a"), 2_000)
            .expect("delivered");
        outbox
            .mark_withheld(&ask.id, "home_assistant")
            .expect("withheld");
        assert_eq!(
            outbox
                .requeue_withheld("home_assistant", 3_000)
                .expect("requeue"),
            1
        );
        assert!(outbox
            .due(3_000, 10)
            .expect("due")
            .iter()
            .any(|delivery| delivery.channel == "home_assistant"));
        assert_eq!(
            outbox
                .requeue_withheld("home_assistant", 3_000)
                .expect("requeue"),
            0
        );
    }

    #[test]
    fn the_reminder_ledger_is_kept_per_person_and_vault() {
        let temp = tempfile::tempdir().expect("temp");
        let outbox = Outbox::open(temp.path()).expect("outbox");
        let entry = ReminderLedgerEntry {
            chat_id: 0,
            vault: "v".to_string(),
            occurrence_id: "occ".to_string(),
            task_key: "task".to_string(),
            task: "A.md:3".to_string(),
            path: "A.md".to_string(),
            text: "Buy milk".to_string(),
            notify_ms: 1_000,
            state: ReminderState::Open,
            message_id: None,
            updated_ms: 1_000,
            actions: Vec::new(),
        };
        outbox
            .put_reminder("eric", &entry, Some("01N"))
            .expect("put");
        assert_eq!(
            outbox.reminder_entries("eric", "v").expect("entries"),
            std::slice::from_ref(&entry)
        );
        assert!(outbox
            .reminder_entries("ada", "v")
            .expect("entries")
            .is_empty());
        outbox
            .resolve_reminder("eric", "v", "occ", 2_000)
            .expect("resolve");
        let entries = outbox.reminder_entries("eric", "v").expect("entries");
        assert_eq!(entries[0].state, ReminderState::Resolved);
        outbox.prune(2_000 + ROW_RETENTION_MS + 1).expect("prune");
        assert!(outbox
            .reminder_entries("eric", "v")
            .expect("entries")
            .is_empty());
    }

    #[test]
    fn a_version_1_outbox_is_migrated() {
        let temp = tempfile::tempdir().expect("temp");
        let path = Outbox::path(temp.path());
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        let connection = Connection::open(&path).expect("open");
        let version_1 = SCHEMA
            .replace(
                ",\n        target TEXT,\n        actions TEXT,\n        plain INTEGER NOT NULL DEFAULT 0",
                "",
            )
            .replace(
                ",\n        fallback INTEGER NOT NULL DEFAULT 0,\n        withheld INTEGER NOT NULL DEFAULT 0",
                "",
            );
        let version_1 = &version_1[..version_1
            .find("CREATE TABLE IF NOT EXISTS action_tokens")
            .expect("tokens")];
        connection.execute_batch(version_1).expect("schema");
        connection
            .execute_batch("PRAGMA user_version = 1;")
            .expect("version");
        drop(connection);
        let mut outbox = Outbox::open(temp.path()).expect("migrated");
        let record = record("a", None)
            .acting(ActionTarget::Test, vec![NotificationAction::Acknowledge])
            .plain();
        outbox
            .enqueue(&record, &home_assistant(), 1_000)
            .expect("enqueue");
        assert_eq!(outbox.due(1_000, 1).expect("due")[0].notification, record);
        let version: i64 = outbox
            .connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("version");
        assert_eq!(
            version, OUTBOX_VERSION,
            "the plain column needs no new version"
        );
    }

    /// Writes a version 3 outbox as the release before the `plain` column
    /// made it, with one pending record inserted as that release did.
    fn version_3_outbox(state_root: &Path) {
        let path = Outbox::path(state_root);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        let connection = Connection::open(&path).expect("open");
        let version_3 = SCHEMA.replace(",\n        plain INTEGER NOT NULL DEFAULT 0", "");
        assert!(!version_3.contains("plain"));
        connection.execute_batch(&version_3).expect("schema");
        connection
            .execute(
                "INSERT INTO notifications (id, dedupe, settles, person, vault, kind, level,
                     subject, summary, body, link, thread, created_ms, target, actions)
                 VALUES ('01OLD', 'old', NULL, 'eric', 'grimoire', 'sync', 'notify',
                     'Sync failed', 'Body', 'Body', NULL, NULL, 1000, NULL, NULL)",
                [],
            )
            .expect("old row");
        connection
            .execute(
                "INSERT INTO deliveries (notification, channel, detail, quiet, state,
                     next_attempt_ms)
                 VALUES ('01OLD', 'email', 'full', 0, 'pending', 1000)",
                [],
            )
            .expect("old delivery");
        connection
            .execute_batch("PRAGMA user_version = 3;")
            .expect("version");
    }

    #[test]
    fn an_outbox_from_before_the_plain_column_keeps_its_rows() {
        let temp = tempfile::tempdir().expect("temp");
        version_3_outbox(temp.path());
        let mut outbox = Outbox::open(temp.path()).expect("migrated");
        let due = outbox.due(2_000, 10).expect("due");
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].notification.id, "01OLD");
        assert_eq!(due[0].notification.subject, "Sync failed");
        assert!(!due[0].notification.plain_text, "old rows read as Markdown");
        // An older binary's INSERT, which names no `plain`, still works.
        outbox
            .connection
            .execute(
                "INSERT INTO notifications (id, dedupe, person, vault, kind, level, subject,
                     summary, created_ms)
                 VALUES ('01OLDER', 'older', 'eric', 'grimoire', 'sync', 'notify', 'x', 'x', 1)",
                [],
            )
            .expect("insert without plain");
        let record = record("new", None).plain();
        outbox
            .enqueue(&record, &home_assistant(), 2_000)
            .expect("enqueue");
        assert!(outbox
            .due(2_000, 10)
            .expect("due")
            .iter()
            .any(|due| due.notification.plain_text));
        drop(outbox);
        // Opening again is a no-op.
        Outbox::open(temp.path()).expect("reopened");
    }

    #[test]
    fn two_daemons_adding_the_plain_column_at_once_both_succeed() {
        let temp = tempfile::tempdir().expect("temp");
        version_3_outbox(temp.path());
        let root = temp.path().to_path_buf();
        let openers = (0..4)
            .map(|_| {
                let root = root.clone();
                std::thread::spawn(move || Outbox::open(&root).map(|_| ()))
            })
            .collect::<Vec<_>>();
        for opener in openers {
            opener.join().expect("thread").expect("open");
        }
        // The ALTER a racing daemon repeats after the column exists is
        // no error.
        let connection = Connection::open(Outbox::path(&root)).expect("open");
        alter_plain_column(&connection).expect("duplicate column counts as done");
    }

    #[test]
    fn mutes_hold_for_their_time_and_asks_wait_for_settlement() {
        let temp = tempfile::tempdir().expect("temp");
        let mut outbox = Outbox::open(temp.path()).expect("outbox");
        let mute = |person: &str, kind, value: &str, until_ms| Mute {
            person: person.to_string(),
            vault: "notes".to_string(),
            kind,
            value: value.to_string(),
            label: value.to_string(),
            until_ms,
        };
        outbox
            .put_mute(&mute("eric", MuteKind::Thread, "01THREAD", 5_000))
            .expect("mute");
        outbox
            .put_mute(&mute("eric", MuteKind::Sender, "agent@box", 9_000))
            .expect("mute");
        outbox
            .put_mute(&mute("ada", MuteKind::Thread, "01THREAD", 9_000))
            .expect("mute");
        // Muting again extends the mute.
        outbox
            .put_mute(&mute("eric", MuteKind::Thread, "01THREAD", 7_000))
            .expect("mute");
        let eric = outbox.mutes(Some("eric"), 1_000).expect("mutes");
        assert_eq!(
            eric.iter()
                .map(|mute| (mute.value.as_str(), mute.until_ms))
                .collect::<Vec<_>>(),
            [("01THREAD", 7_000), ("agent@box", 9_000)]
        );
        assert_eq!(outbox.mutes(None, 8_000).expect("mutes").len(), 2);
        assert_eq!(
            outbox
                .remove_mutes(Some("eric"), 8_000, |mute| mute.kind == MuteKind::Sender)
                .expect("unmute"),
            1
        );
        assert_eq!(outbox.mutes(None, 8_000).expect("mutes").len(), 1);

        for (dedupe, settles) in [
            ("hub:notes:1", Some("ask:notes:01A")),
            ("hub:notes:2", Some("ask:notes:01B")),
            ("hub:other:3", Some("ask:other:01C")),
            ("sync:1", Some("sync:problem")),
        ] {
            outbox
                .enqueue(&record(dedupe, settles), &email(), 1_000)
                .expect("enqueue");
        }
        outbox.settle("ask:notes:01B", 2_000).expect("settle");
        assert_eq!(
            outbox.open_settle_keys("ask:notes:").expect("keys"),
            [("eric".to_string(), "ask:notes:01A".to_string())]
        );
    }
}
