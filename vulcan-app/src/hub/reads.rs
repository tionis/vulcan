//! Per-thread read positions: opening a thread marks its posts read without
//! moving the reader's stream position past unread posts of other threads
//! (`docs/specs/agent-hub.md` §5).

use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::index::{meta, sql};
use super::record::{
    format_time, HubRecord, PositionData, ThreadReadData, TYPE_POSITION_SET, TYPE_THREAD_READ,
};
use super::{ask_position, Hub, HubCaller, HubError};

/// Threads a reader (with all its sessions) may mark read in an hour. Each
/// mark needs a post unread for that reader, so this bounds what a grant
/// writes under self-declared session labels.
pub const MAX_THREAD_READS_PER_HOUR: u64 = 600;

/// Whether the inbox filter leaves out posts of threads the reader marked
/// read. The inbox and the unread count do; the feed, a delivery cursor,
/// does not, so a thread read on the web still reaches the reader's other
/// transports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ThreadReads {
    Apply,
    Ignore,
}

/// What marking a thread read did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadRead {
    pub thread: String,
    /// The thread's posts up to this stream position are read: the
    /// position in force, which never moves back.
    pub position: u64,
    /// The caller's unread inbox items afterwards.
    pub unread: u64,
}

impl Hub {
    /// Marks the posts of `thread_id` read for `caller`, through `through`
    /// (the newest post the caller was shown) or, without it, through the
    /// thread's newest post, but never into the window in which an answer
    /// may still be taken back. The thread leaves the inbox until a newer
    /// post arrives; other threads stay unread. A record is written only
    /// when a post in the range is unread for the caller. Afterwards the
    /// stream position moves up to just below the oldest unread item left,
    /// so thread positions do not pile up.
    pub fn mark_thread_read(
        &self,
        caller: &HubCaller,
        thread_id: &str,
        through: Option<u64>,
        now: jiff::Timestamp,
    ) -> Result<ThreadRead, HubError> {
        Self::require_read(caller)?;
        let connection = self.connection(now)?;
        // A thread read through the operator view is in no inbox of the
        // caller's: there is nothing to mark.
        if self.read_only(&connection, caller, thread_id)? {
            let thread = self.readable_thread(&connection, caller, thread_id)?;
            drop(connection);
            return Ok(ThreadRead {
                thread: thread.id,
                position: 0,
                unread: self.unread(caller, now)?,
            });
        }
        let thread = self.visible_thread(&connection, caller, thread_id)?;
        let hold = super::asks::answer_hold(&connection, now)?;
        let mut position = through.map_or(thread.last_seq, |through| through.min(thread.last_seq));
        if let Some(hold) = hold {
            position = position.min(hold.saturating_sub(1));
        }
        let reader = caller.reader();
        let stream = Self::position(&connection, caller)?;
        let current: u64 = connection
            .query_row(
                "SELECT position FROM thread_positions WHERE reader = ?1 AND thread = ?2",
                params![reader, thread.id],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql)?
            .unwrap_or(0);
        let read_from = stream.max(current);
        let unread_in_range = position > read_from
            && self.unread_posts_in(&connection, caller, &thread.id, read_from, position, hold)?;
        if unread_in_range {
            Self::check_thread_read_rate(&connection, caller, now)?;
            let mut records = vec![HubRecord::new(
                TYPE_THREAD_READ,
                None,
                &ThreadReadData {
                    reader: reader.clone(),
                    thread: thread.id.clone(),
                    position,
                },
                now,
            )?];
            let target =
                self.compacted_position(&connection, caller, (&thread.id, position), hold, now)?;
            if target > stream {
                records.push(HubRecord::new(
                    TYPE_POSITION_SET,
                    None,
                    &PositionData {
                        reader,
                        position: target,
                    },
                    now,
                )?);
            }
            drop(connection);
            self.append(&records, now)?;
        } else {
            drop(connection);
        }
        Ok(ThreadRead {
            thread: thread.id,
            position: read_from.max(position),
            unread: self.unread(caller, now)?,
        })
    }

    /// Whether `thread` has a post in `(after, through]` in the caller's
    /// inbox.
    fn unread_posts_in(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        thread: &str,
        after: u64,
        through: u64,
        hold: Option<u64>,
    ) -> Result<bool, HubError> {
        let (filter, mut values) = self.inbox_filter(caller, after, hold, ThreadReads::Apply);
        values.push(SqlValue::Text(thread.to_string()));
        values.push(SqlValue::Integer(
            i64::try_from(through).unwrap_or(i64::MAX),
        ));
        connection
            .query_row(
                &format!(
                    "SELECT EXISTS (SELECT 1 FROM posts p JOIN threads t ON t.id = p.thread
                     WHERE {filter} AND p.thread = ? AND p.seq <= ?)"
                ),
                params_from_iter(values.iter()),
                |row| row.get(0),
            )
            .map_err(sql)
    }

    /// Refuses a mark past [`MAX_THREAD_READS_PER_HOUR`] for the caller's
    /// reader (a grant counts with all its sessions).
    fn check_thread_read_rate(
        connection: &Connection,
        caller: &HubCaller,
        now: jiff::Timestamp,
    ) -> Result<(), HubError> {
        let since = format_time(
            now.checked_sub(jiff::SignedDuration::from_hours(1))
                .unwrap_or(jiff::Timestamp::UNIX_EPOCH),
        );
        let (exact, sessions) = if caller.human.is_some() {
            (caller.reader(), String::new())
        } else {
            (
                format!("grant:{}", caller.grant_key),
                format!("session:%/{}", caller.grant_key),
            )
        };
        let marked: u64 = connection
            .query_row(
                "SELECT COUNT(*) FROM thread_positions
                 WHERE (reader = ?1 OR (?2 <> '' AND reader LIKE ?2)) AND updated_at >= ?3",
                params![exact, sessions, since],
                |row| row.get(0),
            )
            .map_err(sql)?;
        if marked >= MAX_THREAD_READS_PER_HOUR {
            return Err(HubError::RateLimited {
                message: format!(
                    "`{}` marked {MAX_THREAD_READS_PER_HOUR} threads read in the last hour; mark the inbox read instead or wait",
                    caller.grant_name
                ),
                retry_after: format_time(
                    now.checked_add(jiff::SignedDuration::from_hours(1))
                        .unwrap_or(now),
                ),
            });
        }
        Ok(())
    }

    /// The stream position the caller may move to once `marked` (a thread
    /// and its new position) is read: just below the oldest unread item
    /// left (post, subscribed change or settled ask), else the newest
    /// record the index folded; never into the answer hold.
    fn compacted_position(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        marked: (&str, u64),
        hold: Option<u64>,
        now: jiff::Timestamp,
    ) -> Result<u64, HubError> {
        let stream = Self::position(connection, caller)?;
        let (filter, mut values) = self.inbox_filter(caller, stream, hold, ThreadReads::Apply);
        values.push(SqlValue::Text(marked.0.to_string()));
        values.push(SqlValue::Integer(
            i64::try_from(marked.1).unwrap_or(i64::MAX),
        ));
        let post: Option<u64> = connection
            .query_row(
                &format!(
                    "SELECT MIN(p.seq) FROM posts p JOIN threads t ON t.id = p.thread
                     WHERE {filter} AND NOT (p.thread = ? AND p.seq <= ?)"
                ),
                params_from_iter(values.iter()),
                |row| row.get(0),
            )
            .map_err(sql)?;
        let event = Self::inbox_events(connection, caller, stream, None)?
            .iter()
            .map(|event| event.position)
            .min();
        let settled = self
            .settled_asks(connection, caller, stream, now)?
            .iter()
            .map(ask_position)
            .filter(|position| hold.is_none_or(|hold| *position < hold))
            .min();
        let oldest = [post, event, settled].into_iter().flatten().min();
        let folded = meta(connection, "cursor")?
            .and_then(|cursor| cursor.parse::<u64>().ok())
            .unwrap_or(0)
            .saturating_sub(1);
        let mut target = oldest.map_or(folded, |oldest| oldest.saturating_sub(1));
        if let Some(hold) = hold {
            target = target.min(hold.saturating_sub(1));
        }
        Ok(target)
    }
}
