//! The push feed: a caller's inbox items as events in stream order, for
//! event streams and other deliveries that wake a reader up. Unlike the
//! inbox, it does not move any read position, and it applies loop
//! protection: a thread whose last posts are a long run of agent posts
//! with no human between them stops waking anyone (it still shows in the
//! inbox).

use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::index::sql;
use super::{Hub, HubCaller, HubError, InboxItem, MAX_PAGE};

/// One event of the feed. `position` is the stream sequence, which is also
/// the event stream's event id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedEvent {
    pub position: u64,
    /// `post.created` (data: the post with its thread's title, topic,
    /// state, project, type, audience and starter, and `for_you`: whether
    /// its thread was addressed to the reader, it carries an ask they may
    /// answer, or they posted in the thread before, which a transport may
    /// use to notify; and `addressed`: only the first, which alone may
    /// pass a mute) or
    /// `subscription.matched` (data: the matched vault changes, or a
    /// `source` change with its counts).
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
    /// The store's first retained position; absent from older hubs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<u64>,
    /// A fingerprint of the store's identity, which changes when the
    /// stream is replaced; absent from older hubs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
    /// The caller's read-position key (`session:<label>/<grant>`,
    /// `grant:<grant>` or `human:<name>`); absent from older hubs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader: Option<String>,
}

/// The `stream` a feed page reports: the first 32 hex digits of the
/// store identity's BLAKE3, so a store location is not disclosed.
#[must_use]
pub fn stream_fingerprint(identity: &str) -> String {
    blake3::hash(identity.as_bytes()).to_hex()[..32].to_string()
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
        let mut connection = self.connection(now)?;
        // Reading the feed is the channel shim's lease on its asks, renewed
        // in the stream so every index (and a rebuilt one) knows it.
        if let Some(lease) = Self::lease_record(&connection, caller, now)? {
            drop(connection);
            // A store this device may not write leaves the lease to the
            // shim's next read elsewhere.
            let _ = self.append(std::slice::from_ref(&lease), now);
            connection = self.index.connect()?;
            self.index
                .catch_up(&mut connection, self.store.as_ref(), now)?;
        }
        let bounds = self.store.bounds()?;
        let tail = bounds.next.saturating_sub(1);
        let limit = limit.clamp(1, MAX_PAGE);
        let hold = super::asks::answer_hold(&connection, now)?;
        // The feed is a delivery cursor, not read state: a thread read on
        // the web is still delivered to the reader's other transports.
        let (filter, mut values) =
            self.inbox_filter(caller, after, hold, super::ThreadReads::Ignore);
        values.push(SqlValue::Integer(
            i64::try_from(limit + 1).unwrap_or(i64::MAX),
        ));
        let mut statement = connection
            .prepare(&format!(
                "SELECT p.*, t.title AS thread_title, t.topic AS thread_topic, t.state AS thread_state,
                        t.project AS thread_project, t.type AS thread_type,
                        t.started_for AS thread_for, t.starter_json AS thread_starter,
                        t.task AS thread_task, t.task_set_at AS thread_task_at
                 FROM posts p JOIN threads t ON t.id = p.thread
                 WHERE {filter} ORDER BY p.seq LIMIT ?"
            ))
            .map_err(sql)?;
        let mut posts = statement
            .query_map(params_from_iter(values.iter()), super::inbox_item_from_row)
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        self.present_items(&connection, caller, &mut posts, now)?;
        self.show_item_tasks(caller, &mut posts, now);
        let streak = self.config.limits.agent_only_streak;
        let wakes = if caller.human.is_none() {
            Some(Self::agent_wakes(&connection, caller)?)
        } else {
            None
        };
        // (position, event, held back by loop protection or not a wake)
        let mut candidates =
            self.post_candidates(&connection, caller, posts, wakes.as_ref(), streak)?;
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
                // Changes to subscribed paths no longer wake agents (§5.4);
                // they stay in the inbox.
                wakes.is_some(),
            ));
        }
        for ask in self.settled_asks(&connection, caller, after, true, now)? {
            let position = ask.state_position;
            if hold.is_some_and(|hold| position >= hold) {
                continue;
            }
            let data = serde_json::to_value(&ask)
                .map_err(|error| HubError::Internal(error.to_string()))?;
            candidates.push((
                position,
                FeedEvent {
                    position,
                    kind: "ask.settled".to_string(),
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
            start: Some(bounds.start),
            stream: Some(stream_fingerprint(&self.store.identity())),
            reader: Some(caller.reader()),
        })
    }
}

/// What wakes an agent (§5.4): an ask to it, its grant or a role it holds;
/// a post addressed to it (a direct thread); a post in a thread it started.
struct AgentWakes {
    keys: Vec<String>,
}

impl AgentWakes {
    fn wakes(&self, connection: &Connection, item: &InboxItem) -> Result<bool, HubError> {
        if let Some(ask) = &item.post.ask {
            if ask.state == "pending" && ask.answerable {
                return Ok(true);
            }
        }
        if item.topic.is_none() {
            return Ok(true);
        }
        let first: Option<String> = connection
            .query_row(
                "SELECT sender_key FROM posts WHERE thread = ?1 AND sender_human IS NULL
                 ORDER BY seq LIMIT 1",
                [&item.post.thread],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql)?;
        Ok(first.is_some_and(|key| self.keys.contains(&key)))
    }
}

impl Hub {
    /// Feed candidates for posts: (position, event, skipped), skipped when
    /// loop protection holds the post back or it does not wake the agent.
    fn post_candidates(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        posts: Vec<InboxItem>,
        wakes: Option<&AgentWakes>,
        streak: u32,
    ) -> Result<Vec<(u64, FeedEvent, bool)>, HubError> {
        let mut candidates = Vec::new();
        for item in posts {
            let narrowed = match wakes {
                Some(wakes) => !wakes.wakes(connection, &item)?,
                None => false,
            };
            let skipped = narrowed
                || (streak > 0
                    && agent_streak(connection, &item.post.thread, item.post.position)?
                        > u64::from(streak));
            let position = item.post.position;
            // For the reader: the thread was addressed to them (their name,
            // grant or a role they hold), an ask in the post is theirs to
            // answer, or they posted in it before.
            let addressed = item
                .started_for
                .parse::<super::Address>()
                .is_ok_and(|to| self.is_own_address(connection, caller, &to));
            let for_you = addressed
                || item
                    .post
                    .ask
                    .as_ref()
                    .is_some_and(|ask| ask.state == "pending" && ask.answerable)
                || posted_before(connection, caller, &item.post.thread, position)?;
            let mut data = serde_json::to_value(&item)
                .map_err(|error| HubError::Internal(error.to_string()))?;
            data["for_you"] = Value::Bool(for_you);
            data["addressed"] = Value::Bool(addressed);
            candidates.push((
                position,
                FeedEvent {
                    position,
                    kind: "post.created".to_string(),
                    data,
                },
                skipped,
            ));
        }
        Ok(candidates)
    }

    fn agent_wakes(connection: &Connection, caller: &HubCaller) -> Result<AgentWakes, HubError> {
        let principal = super::asks::caller_principal(connection, caller)?;
        let mut keys = super::asks::principal_keys(connection, &principal)?;
        keys.push(caller.grant_key.clone());
        Ok(AgentWakes { keys })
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
