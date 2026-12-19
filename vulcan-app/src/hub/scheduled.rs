//! Delayed posts not yet delivered (`docs/specs/agent-hub.md` §5): listing
//! them and calling one off.
//!
//! A delayed post is written at once, as a `post.scheduled` record holding
//! the records its release appends, and is released by whoever looks first
//! once it is due. Calling it off appends a `post.cancelled` record: the
//! index then never releases it, and a release another device appended at
//! the same moment, after the cancellation in the stream, is ignored. A post
//! already delivered stays delivered.

use rusqlite::{params, Connection, OptionalExtension as _};
use serde::{Deserialize, Serialize};

use super::index::sql;
use super::record::{
    CancelledPostData, HubRecord, PostData, Sender, TYPE_POST_CANCELLED, TYPE_POST_CREATED,
};
use super::{Hub, HubCaller, HubError, PostOutcome};

/// The caller's delayed posts not yet delivered, soonest first; an
/// operator sees everyone's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledList {
    pub scheduled: Vec<PostOutcome>,
}

/// The most delayed posts one list returns.
const MAX_LISTED: usize = 200;

impl Hub {
    /// The delayed posts the caller sent that are not yet delivered or
    /// called off, soonest first. Operators see every sender's.
    pub fn scheduled_posts(
        &self,
        caller: &HubCaller,
        now: jiff::Timestamp,
    ) -> Result<ScheduledList, HubError> {
        Self::require_read(caller)?;
        let operator = self.is_operator_caller(caller);
        let connection = self.connection(now)?;
        let mut statement = connection
            .prepare(
                "SELECT s.records FROM scheduled s
                 WHERE s.cancelled_at IS NULL
                   AND NOT EXISTS (SELECT 1 FROM posts p WHERE p.id = s.post_id)
                 ORDER BY s.due, s.post_id",
            )
            .map_err(sql)?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        let mut scheduled = Vec::new();
        for records in rows {
            let records = parse_records(&records)?;
            let sender = sender_of(&records)?;
            if operator || sent_by(caller, &sender) {
                scheduled.push(Self::scheduled_outcome(&connection, &records)?);
                if scheduled.len() == MAX_LISTED {
                    break;
                }
            }
        }
        Ok(ScheduledList { scheduled })
    }

    /// Calls off the delayed post `post`, which the caller sent (any delayed
    /// post, for an operator). Calling off one already called off answers
    /// with it again (`replayed`); one already delivered is a conflict.
    pub fn cancel_scheduled(
        &self,
        caller: &HubCaller,
        post: &str,
        now: jiff::Timestamp,
    ) -> Result<PostOutcome, HubError> {
        Self::require_read(caller)?;
        let connection = self.connection(now)?;
        let Some((records, cancelled)) = scheduled_row(&connection, post)? else {
            return Err(HubError::NotFound(format!("no delayed post `{post}`")));
        };
        let records = parse_records(&records)?;
        let sender = sender_of(&records)?;
        if !sent_by(caller, &sender) && !self.is_operator_caller(caller) {
            // Not saying whether it exists would be no safer: post ids are
            // ULIDs nobody guesses, and the sender may read the thread.
            return Err(HubError::PermissionDenied(
                "only its sender or an operator may call off a delayed post".to_string(),
            ));
        }
        let mut outcome = Self::scheduled_outcome(&connection, &records)?;
        if cancelled {
            outcome.replayed = true;
            return Ok(outcome);
        }
        let delivered: bool = connection
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM posts WHERE id = ?1)",
                [post],
                |row| row.get(0),
            )
            .map_err(sql)?;
        if delivered {
            return Err(HubError::Conflict(format!(
                "the delayed post `{post}` was already delivered"
            )));
        }
        drop(connection);
        let record = HubRecord::new(
            TYPE_POST_CANCELLED,
            None,
            &CancelledPostData {
                post: post.to_string(),
                by: caller.reader(),
            },
            now,
        )?;
        self.append(&[record], now)?;
        // Released by another device just before the cancellation reached
        // the stream: it stays delivered.
        let connection = self.connection(now)?;
        match scheduled_row(&connection, post)? {
            Some((_, true)) => Ok(outcome),
            _ => Err(HubError::Conflict(format!(
                "the delayed post `{post}` was already delivered"
            ))),
        }
    }

    pub(super) fn is_operator_caller(&self, caller: &HubCaller) -> bool {
        caller
            .human
            .as_deref()
            .is_some_and(|human| super::is_operator(&self.config, human))
    }
}

/// A delayed post's records and whether it was called off.
fn scheduled_row(connection: &Connection, post: &str) -> Result<Option<(String, bool)>, HubError> {
    connection
        .query_row(
            "SELECT records, cancelled_at IS NOT NULL FROM scheduled WHERE post_id = ?1",
            params![post],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(sql)
}

fn parse_records(records: &str) -> Result<Vec<HubRecord>, HubError> {
    serde_json::from_str(records).map_err(|error| HubError::Index(error.to_string()))
}

fn sender_of(records: &[HubRecord]) -> Result<Sender, HubError> {
    let record = records
        .iter()
        .find(|record| record.kind == TYPE_POST_CREATED)
        .ok_or_else(|| HubError::Index("a scheduled post without its post".to_string()))?;
    let data: PostData = serde_json::from_value(record.data.clone())
        .map_err(|error| HubError::Index(error.to_string()))?;
    Ok(data.sender)
}

/// Whether `caller` sent a post from `sender`: the same person, or, for an
/// agent, the same connection (any of its sessions).
fn sent_by(caller: &HubCaller, sender: &Sender) -> bool {
    match &caller.human {
        Some(human) => sender.human.as_deref() == Some(human.as_str()),
        None => sender.human.is_none() && sender.grant_key == caller.grant_key,
    }
}
