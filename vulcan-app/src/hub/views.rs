//! Shared, transport-neutral views over the hub: what a person may address,
//! their unread threads, the tail of one thread and a one-line summary.
//! The CLI, the web app and the chat bot all read these, so a phone and a
//! browser never disagree about what is waiting (`docs/specs/chat-interface.md`
//! §10).

use rusqlite::{params, params_from_iter, types::Value as SqlValue};
use serde::{Deserialize, Serialize};

use super::index::{post_from_row, sql};
use super::{
    Hub, HubCaller, HubError, PostView, RoleView, SenderView, ThreadView, TopicView, MAX_PAGE,
};
use vulcan_core::HubAccess;

/// Unread threads listed by default.
pub const DEFAULT_INBOX_THREADS: usize = 10;
/// Posts a thread tail shows by default.
pub const DEFAULT_TAIL: usize = 5;

/// Something the caller may post to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressView {
    /// As `post` takes it: `@dispatcher`, `topic:feedback`, `human:ana`.
    pub address: String,
    /// `role`, `topic` or `human`.
    pub kind: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// One thread with unread posts for the caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxThread {
    pub thread: ThreadView,
    /// Unread posts in the thread.
    pub unread: u64,
    /// The newest unread post's sender.
    pub last_sender: SenderView,
    /// The newest unread post's position.
    pub last_position: u64,
    /// The newest unread question the caller has not answered since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<PostView>,
}

/// Unread threads, newest activity first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxThreads {
    pub threads: Vec<InboxThread>,
    /// The caller's read position.
    pub position: u64,
    /// Pass as `mark_read_through` to mark every listed post, change and
    /// settled ask read; it never passes an unlisted unread item.
    pub read_through: u64,
    /// Unread posts in all threads, listed or not.
    pub unread: u64,
    /// Threads with unread posts, listed or not.
    pub total_threads: u64,
    /// Unread changes the caller's path subscriptions matched, oldest
    /// first, at most `limit`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<super::InboxEvent>,
    /// The caller's settled asks not yet read, oldest first, at most
    /// `limit`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asks: Vec<super::AskView>,
    /// Every unread item: posts, changes and settled asks, the count the
    /// unread badge shows.
    #[serde(default)]
    pub unread_items: u64,
}

impl InboxThreads {
    /// Whether nothing at all is unread: no post, change or settled ask.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.unread_items == 0 && self.threads.is_empty()
    }

    /// The listed items that are not threads and that mark-read
    /// (`read_through`) clears, for surfaces that show only threads:
    /// "plus 2 vault changes and 1 settled ask". `None` when there are none.
    #[must_use]
    pub fn others_line(&self) -> Option<String> {
        let plural = |count: usize, one: &str, many: &str| {
            format!("{count} {}", if count == 1 { one } else { many })
        };
        // What mark-read clears: listed items at or below `read_through`.
        let events = self
            .events
            .iter()
            .filter(|event| event.position <= self.read_through)
            .count();
        let asks = self
            .asks
            .iter()
            .filter(|ask| ask.state_position <= self.read_through)
            .count();
        let parts: Vec<String> = [
            (events, "vault change", "vault changes"),
            (asks, "settled ask", "settled asks"),
        ]
        .into_iter()
        .filter(|(count, _, _)| *count > 0)
        .map(|(count, one, many)| plural(count, one, many))
        .collect();
        (!parts.is_empty()).then(|| format!("plus {}", parts.join(" and ")))
    }
}

/// The newest posts of one thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadTail {
    pub thread: ThreadView,
    /// Oldest first.
    pub posts: Vec<PostView>,
    /// Posts before the first one shown.
    pub earlier: u64,
    /// The caller reads this thread only through the operator view: it may
    /// not post or answer in it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
}

/// One line about a hub for one caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HubSummary {
    pub unread: u64,
    /// Unread threads that end in a question the caller has not answered.
    pub questions: u64,
    /// The caller's posts waiting for their send time.
    pub scheduled: u64,
}

impl Hub {
    /// Everything `caller` may post to: roles, topics and people, each with
    /// its description. Empty for callers that may not post.
    #[must_use]
    pub fn addresses(&self, caller: &HubCaller) -> Vec<AddressView> {
        if caller.access.access < HubAccess::Post {
            return Vec::new();
        }
        let mut addresses = addresses_from(self.roles(caller), self.topics(caller));
        let humans = self
            .config
            .humans
            .keys()
            .filter(|name| caller.human.as_deref() != Some(name.as_str()))
            .filter(|name| caller.access.address.allows(name))
            .map(|name| AddressView {
                address: format!("human:{name}"),
                kind: "human".to_string(),
                name: name.clone(),
                description: None,
            });
        addresses.extend(humans);
        addresses
    }

    /// The caller's unread posts grouped by thread, newest activity first.
    /// Reading this marks nothing read.
    pub fn inbox_threads(
        &self,
        caller: &HubCaller,
        limit: usize,
        now: jiff::Timestamp,
    ) -> Result<InboxThreads, HubError> {
        Self::require_read(caller)?;
        let connection = self.connection(now)?;
        let position = Self::position(&connection, caller)?;
        let hold = super::asks::answer_hold(&connection, now)?;
        let (filter, values) = self.inbox_filter(caller, position, hold, super::ThreadReads::Apply);
        let mut statement = connection
            .prepare(&format!(
                "SELECT p.thread, COUNT(*), MAX(p.seq),
                        MAX(CASE WHEN p.expects_reply = 1 THEN p.seq END)
                 FROM posts p JOIN threads t ON t.id = p.thread
                 WHERE {filter} GROUP BY p.thread ORDER BY MAX(p.seq) DESC"
            ))
            .map_err(sql)?;
        let groups = statement
            .query_map(params_from_iter(values.iter()), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, u64>(1)?,
                    row.get::<_, u64>(2)?,
                    row.get::<_, Option<u64>>(3)?,
                ))
            })
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        let unread = groups.iter().map(|group| group.1).sum();
        let total_threads = groups.len() as u64;
        let limit = limit.clamp(1, MAX_PAGE);
        let listed: Vec<_> = groups.into_iter().take(limit).collect();
        // Mark-read must not pass an unread post of an unlisted thread.
        let first_unlisted_post = if total_threads > listed.len() as u64 {
            let listed_ids: Vec<&str> = listed.iter().map(|group| group.0.as_str()).collect();
            first_post_outside(&connection, &filter, &values, &listed_ids)?
        } else {
            None
        };
        // Subscribed changes and settled asks, oldest first, `limit` of each.
        let mut events = Self::inbox_events(&connection, caller, position, None)?;
        let mut asks = self.settled_asks(&connection, caller, position, false, now)?;
        asks.retain(|ask| hold.is_none_or(|hold| super::ask_position(ask) < hold));
        asks.sort_by_key(super::ask_position);
        let unread_items = unread + events.len() as u64 + asks.len() as u64;
        let first_unlisted_event = events.get(limit).map(|event| event.position);
        let first_unlisted_ask = asks.get(limit).map(super::ask_position);
        events.truncate(limit);
        asks.truncate(limit);
        // Read through the newest item listed, never past one not listed
        // nor into an answer's retract window.
        let newest = listed
            .iter()
            .map(|group| group.2)
            .chain(events.iter().map(|event| event.position))
            .chain(asks.iter().map(super::ask_position))
            .max()
            .unwrap_or(position);
        let mut read_through = [
            first_unlisted_post,
            first_unlisted_event,
            first_unlisted_ask,
        ]
        .into_iter()
        .flatten()
        .map(|first| first.saturating_sub(1))
        .fold(newest, u64::min);
        if let Some(hold) = hold {
            read_through = read_through.min(hold.saturating_sub(1));
        }
        let read_through = read_through.max(position);
        let mut threads = Vec::with_capacity(listed.len());
        for (thread_id, count, last_seq, question_seq) in listed {
            let thread = self.shown_thread(&connection, caller, &thread_id, now)?;
            let last = post_at(&connection, last_seq)?;
            let question = match question_seq {
                Some(seq) if !answered_since(&connection, caller, &thread_id, seq)? => {
                    // Shown as every read shows a post: redacted where it
                    // carries a permission ask the caller may not read.
                    let mut posts = vec![post_at(&connection, seq)?];
                    self.present(&connection, caller, &mut posts, now)?;
                    posts.pop()
                }
                _ => None,
            };
            threads.push(InboxThread {
                thread,
                unread: count,
                last_sender: last.sender,
                last_position: last_seq,
                question,
            });
        }
        Ok(InboxThreads {
            threads,
            position,
            read_through,
            unread,
            total_threads,
            events,
            asks,
            unread_items,
        })
    }

    /// The newest `limit` posts of a thread the caller can see.
    pub fn thread_tail(
        &self,
        caller: &HubCaller,
        thread_id: &str,
        limit: usize,
        now: jiff::Timestamp,
    ) -> Result<ThreadTail, HubError> {
        Self::require_read(caller)?;
        let connection = self.connection(now)?;
        let thread = self.readable_thread(&connection, caller, thread_id)?;
        let limit = limit.clamp(1, MAX_PAGE);
        let mut statement = connection
            .prepare("SELECT * FROM posts WHERE thread = ?1 ORDER BY seq DESC LIMIT ?2")
            .map_err(sql)?;
        let mut posts = statement
            .query_map(
                params![thread.id, i64::try_from(limit).unwrap_or(i64::MAX)],
                post_from_row,
            )
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        posts.reverse();
        let total: u64 = connection
            .query_row(
                "SELECT COUNT(*) FROM posts WHERE thread = ?1",
                [&thread.id],
                |row| row.get(0),
            )
            .map_err(sql)?;
        let earlier = total.saturating_sub(posts.len() as u64);
        let read_only = self.read_only(&connection, caller, &thread.id)?;
        // Redacted and held back as `thread` shows them.
        let mut posts: Vec<PostView> = posts.into_iter().map(PostView::from).collect();
        self.present(&connection, caller, &mut posts, now)?;
        let mut thread = super::thread_view(thread);
        self.show_tasks(&connection, caller, std::iter::once(&mut thread), now);
        Ok(ThreadTail {
            thread,
            posts,
            earlier,
            read_only,
        })
    }

    /// Unread posts, open questions and scheduled posts for `caller`.
    pub fn summary(
        &self,
        caller: &HubCaller,
        now: jiff::Timestamp,
    ) -> Result<HubSummary, HubError> {
        Self::require_read(caller)?;
        let threads = self.inbox_threads(caller, MAX_PAGE, now)?;
        let questions = threads
            .threads
            .iter()
            .filter(|thread| thread.question.is_some())
            .count() as u64;
        let scheduled = self.scheduled_posts(caller, now)?.scheduled.len() as u64;
        Ok(HubSummary {
            unread: self.unread(caller, now)?,
            questions,
            scheduled,
        })
    }
}

/// Roles then topics, as addresses.
pub(super) fn addresses_from(roles: Vec<RoleView>, topics: Vec<TopicView>) -> Vec<AddressView> {
    let roles = roles.into_iter().map(|role| AddressView {
        address: format!("@{}", role.name),
        kind: "role".to_string(),
        name: role.name,
        description: role.description,
    });
    let topics = topics.into_iter().map(|topic| AddressView {
        address: format!("topic:{}", topic.name),
        kind: "topic".to_string(),
        name: topic.name,
        description: Some(topic.description).filter(|text| !text.trim().is_empty()),
    });
    roles.chain(topics).collect()
}

fn post_at(connection: &rusqlite::Connection, seq: u64) -> Result<PostView, HubError> {
    connection
        .query_row(
            "SELECT * FROM posts WHERE seq = ?1",
            [i64::try_from(seq).unwrap_or(i64::MAX)],
            post_from_row,
        )
        .map(PostView::from)
        .map_err(sql)
}

/// Whether the caller posted in the thread after position `seq`.
fn answered_since(
    connection: &rusqlite::Connection,
    caller: &HubCaller,
    thread: &str,
    seq: u64,
) -> Result<bool, HubError> {
    let seq = i64::try_from(seq).unwrap_or(i64::MAX);
    let count: u64 = match &caller.human {
        Some(human) => connection.query_row(
            "SELECT COUNT(*) FROM posts WHERE thread = ?1 AND seq > ?2 AND sender_human = ?3",
            params![thread, seq, human],
            |row| row.get(0),
        ),
        None => connection.query_row(
            "SELECT COUNT(*) FROM posts WHERE thread = ?1 AND seq > ?2
               AND sender_key = ?3 AND sender_human IS NULL",
            params![thread, seq, caller.grant_key],
            |row| row.get(0),
        ),
    }
    .map_err(sql)?;
    Ok(count > 0)
}

/// The oldest post matching `filter` (with `values`) outside the threads
/// `listed`.
fn first_post_outside(
    connection: &rusqlite::Connection,
    filter: &str,
    values: &[SqlValue],
    listed: &[&str],
) -> Result<Option<u64>, HubError> {
    let mut values = values.to_vec();
    let marks = vec!["?"; listed.len()].join(", ");
    values.extend(listed.iter().map(|id| SqlValue::Text((*id).to_string())));
    connection
        .query_row(
            &format!(
                "SELECT MIN(p.seq) FROM posts p JOIN threads t ON t.id = p.thread
                 WHERE {filter} AND p.thread NOT IN ({marks})"
            ),
            params_from_iter(values.iter()),
            |row| row.get(0),
        )
        .map_err(sql)
}
