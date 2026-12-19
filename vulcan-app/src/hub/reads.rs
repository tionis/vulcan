//! Per-thread read positions: opening a thread marks its posts read without
//! moving the reader's stream position past unread posts of other threads
//! (`docs/specs/agent-hub.md` §5).

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::index::sql;
use super::record::{HubRecord, ThreadReadData, TYPE_THREAD_READ};
use super::{Hub, HubCaller, HubError};

/// What marking a thread read did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadRead {
    pub thread: String,
    /// The thread's posts up to this stream position are read.
    pub position: u64,
    /// The caller's unread inbox items afterwards.
    pub unread: u64,
}

impl Hub {
    /// Marks the posts of `thread_id` read for `caller`, through `through`
    /// or, without it, through the thread's newest post. The thread leaves
    /// the inbox until a newer post arrives; other threads stay unread.
    /// Like the stream position, a thread's position only moves forward.
    pub fn mark_thread_read(
        &self,
        caller: &HubCaller,
        thread_id: &str,
        through: Option<u64>,
        now: jiff::Timestamp,
    ) -> Result<ThreadRead, HubError> {
        Self::require_read(caller)?;
        let connection = self.connection(now)?;
        let thread = self.visible_thread(&connection, caller, thread_id)?;
        let position = through.map_or(thread.last_seq, |through| through.min(thread.last_seq));
        let reader = caller.reader();
        let stream = Self::position(&connection, caller)?;
        let current: Option<u64> = connection
            .query_row(
                "SELECT position FROM thread_positions WHERE reader = ?1 AND thread = ?2",
                params![reader, thread.id],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql)?;
        drop(connection);
        if position > stream && current.is_none_or(|current| position > current) {
            let record = HubRecord::new(
                TYPE_THREAD_READ,
                None,
                &ThreadReadData {
                    reader,
                    thread: thread.id.clone(),
                    position,
                },
                now,
            )?;
            self.append(&[record], now)?;
        }
        Ok(ThreadRead {
            thread: thread.id,
            position,
            unread: self.unread(caller, now)?,
        })
    }
}
