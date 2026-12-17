//! The push feed: a caller's inbox items as events in stream order, for
//! event streams and other deliveries that wake a reader up. Unlike the
//! inbox, it does not move any read position, and it applies loop
//! protection: a thread whose last posts are a long run of agent posts
//! with no human between them stops waking anyone (it still shows in the
//! inbox).

use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::index::{post_from_row, sql};
use super::{Hub, HubCaller, HubError, InboxItem, MAX_PAGE};

/// One event of the feed. `position` is the stream sequence, which is also
/// the event stream's event id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedEvent {
    pub position: u64,
    /// `post.created` (data: the post with its thread's title, topic and
    /// state, and `for_you`: whether it is in a direct thread or one the
    /// reader has posted in, which a transport may use to notify) or
    /// `subscription.matched` (data: the matched vault changes).
    #[serde(rename = "type")]
    pub kind: String,
    pub data: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedPage {
    pub events: Vec<FeedEvent>,
    /// The position to continue after.
    pub next: u64,
    /// The hub's last position when the page was read.
    pub tail: u64,
    pub has_more: bool,
}

impl Hub {
    /// Inbox items after `after`, at most `limit`, minus posts loop
    /// protection holds back; `next` moves past those too.
    pub fn feed(
        &self,
        caller: &HubCaller,
        after: u64,
        limit: usize,
        now: jiff::Timestamp,
    ) -> Result<FeedPage, HubError> {
        Self::require_read(caller)?;
        let connection = self.connection(now)?;
        let tail = self.store.bounds()?.next.saturating_sub(1);
        let limit = limit.clamp(1, MAX_PAGE);
        let (filter, mut values) = self.inbox_filter(caller, after);
        values.push(SqlValue::Integer(
            i64::try_from(limit + 1).unwrap_or(i64::MAX),
        ));
        let mut statement = connection
            .prepare(&format!(
                "SELECT p.*, t.title AS thread_title, t.topic AS thread_topic, t.state AS thread_state
                 FROM posts p JOIN threads t ON t.id = p.thread
                 WHERE {filter} ORDER BY p.seq LIMIT ?"
            ))
            .map_err(sql)?;
        let posts = statement
            .query_map(params_from_iter(values.iter()), |row| {
                Ok(InboxItem {
                    post: post_from_row(row)?.into(),
                    thread_title: row.get("thread_title")?,
                    topic: row.get("thread_topic")?,
                    thread_state: row.get("thread_state")?,
                })
            })
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        let streak = self.config.limits.agent_only_streak;
        // (position, event, held back by loop protection)
        let mut candidates: Vec<(u64, FeedEvent, bool)> = Vec::new();
        for item in posts {
            let held = streak > 0
                && agent_streak(&connection, &item.post.thread, item.post.position)?
                    > u64::from(streak);
            let position = item.post.position;
            let for_you = item.topic.is_none()
                || posted_before(&connection, caller, &item.post.thread, position)?;
            let mut data = serde_json::to_value(&item)
                .map_err(|error| HubError::Internal(error.to_string()))?;
            data["for_you"] = Value::Bool(for_you);
            candidates.push((
                position,
                FeedEvent {
                    position,
                    kind: "post.created".to_string(),
                    data,
                },
                held,
            ));
        }
        for event in Self::inbox_events(&connection, caller, after, Some(limit + 1))? {
            let position = event.position;
            let data = serde_json::to_value(&event)
                .map_err(|error| HubError::Internal(error.to_string()))?;
            candidates.push((
                position,
                FeedEvent {
                    position,
                    kind: "subscription.matched".to_string(),
                    data,
                },
                false,
            ));
        }
        candidates.sort_by_key(|(position, _, _)| *position);
        let has_more = candidates.len() > limit;
        candidates.truncate(limit);
        let next = candidates
            .last()
            .map_or(after, |(position, _, _)| *position);
        Ok(FeedPage {
            events: candidates
                .into_iter()
                .filter(|(_, _, held)| !held)
                .map(|(_, event, _)| event)
                .collect(),
            next,
            tail,
            has_more,
        })
    }
}

/// Whether the reader posted in `thread` before `position`.
fn posted_before(
    connection: &Connection,
    caller: &HubCaller,
    thread: &str,
    position: u64,
) -> Result<bool, HubError> {
    let position = i64::try_from(position).unwrap_or(i64::MAX);
    let count: u64 = match &caller.human {
        Some(human) => connection.query_row(
            "SELECT COUNT(*) FROM posts WHERE thread = ?1 AND seq < ?2 AND sender_human = ?3",
            params![thread, position, human],
            |row| row.get(0),
        ),
        None => connection.query_row(
            "SELECT COUNT(*) FROM posts WHERE thread = ?1 AND seq < ?2
               AND sender_key = ?3 AND sender_human IS NULL",
            params![thread, position, caller.grant_key],
            |row| row.get(0),
        ),
    }
    .map_err(sql)?;
    Ok(count > 0)
}

/// How many agent posts in a row end at `position` in `thread`.
fn agent_streak(connection: &Connection, thread: &str, position: u64) -> Result<u64, HubError> {
    let position = i64::try_from(position).unwrap_or(i64::MAX);
    connection
        .query_row(
            "SELECT COUNT(*) FROM posts q WHERE q.thread = ?1 AND q.seq <= ?2 AND q.seq > IFNULL(
                (SELECT MAX(h.seq) FROM posts h
                 WHERE h.thread = ?1 AND h.seq <= ?2 AND h.sender_human IS NOT NULL), 0)",
            params![thread, position],
            |row| row.get(0),
        )
        .map_err(sql)
}
