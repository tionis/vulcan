//! Asks: something a principal must answer, carried by a post
//! (`docs/specs/hub-attention.md` §4).
//!
//! An ask's state changes only through stream records that name the state
//! they leave; the index applies such a record only when the ask is in that
//! state, so of two concurrent answers the first in stream order wins.
//! Deadlines, the lapse of an unused Allow and withdrawals for revoked
//! askers are applied by the device that hosts the store, lazily on the next
//! hub call or by its daemon; the liveness of channel asks only by the
//! hosting daemon. Their records carry ids derived from the ask and the
//! state they leave, so two hosts applying the same transition write one
//! record as far as any reader is concerned.
//!
//! The store is the trust boundary: whoever may append to it may write any
//! record. The fold still refuses transitions no hub writes (an answer by
//! the asker or by someone the ask is not for, an expiry before the
//! deadline, an outcome inside the retract window), so a confused or buggy
//! writer cannot settle an ask.

use std::collections::BTreeSet;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use vulcan_core::HubAccess;

use super::address::Address;
use super::index::sql;
use super::record::{
    self, format_time, HubRecord, PostData, Priority, Sender, TYPE_ASK_ANSWERED, TYPE_ASK_EXPIRED,
    TYPE_ASK_FORWARDED, TYPE_ASK_LEASE, TYPE_ASK_OUTCOME, TYPE_ASK_RETRACTED, TYPE_ASK_WITHDRAWN,
};
use super::{
    sanitize_title, Hub, HubCaller, HubError, PostOutcome, PostRequest, PostView, SenderView,
};

/// How long the person who answered may take the answer back.
pub const RETRACT_WINDOW: jiff::SignedDuration = jiff::SignedDuration::from_secs(5);
/// How long an Allow stays valid without an outcome (§4.2).
pub const ALLOW_VALID_FOR: jiff::SignedDuration = jiff::SignedDuration::from_mins(15);
/// An ask's deadline when the asker names none.
pub const DEFAULT_DEADLINE: jiff::SignedDuration = jiff::SignedDuration::from_hours(7 * 24);
/// The latest deadline an ask may have.
pub const MAX_DEADLINE: jiff::SignedDuration = jiff::SignedDuration::from_hours(30 * 24);
/// How long a channel shim may go without polling before its pending asks
/// are withdrawn: three of its longest polling intervals (60 s).
pub const CHANNEL_LEASE: jiff::SignedDuration = jiff::SignedDuration::from_secs(180);
/// How often a polling channel shim with pending asks renews its lease in
/// the stream.
pub const LEASE_RENEWAL: jiff::SignedDuration = jiff::SignedDuration::from_secs(60);
/// The latest deadline of a channel ask, whose lease is renewed in the
/// stream while it waits.
pub const MAX_CHANNEL_DEADLINE: jiff::SignedDuration = jiff::SignedDuration::from_hours(1);
/// How old an `expects_reply` post may be for the migration to make it an
/// ask (§9.2).
pub const MIGRATION_HORIZON: jiff::SignedDuration = jiff::SignedDuration::from_hours(30 * 24);
/// The most choices a decision offers, and the fewest.
pub const MAX_ASK_CHOICES: usize = 4;
pub const MIN_ASK_CHOICES: usize = 2;
const MAX_ACTION_CHARS: usize = 500;
const MAX_TARGET_CHARS: usize = 200;
const MAX_COST_CHARS: usize = 80;
/// The longest a text answer may be.
pub const MAX_ANSWER_TEXT: usize = 4_000;
/// Surfaces whose people may answer a permission ask. A shell on a device
/// that serves the hub can post as a person through `cli@`, the asking
/// agent included, so the CLI never answers one; mail carries only an Open
/// link (`docs/design/notifications.md` §5.4), so email never does either.
/// Home Assistant presses count only from the person's own HA users.
const PERMISSION_VIAS: &[&str] = &["web", "telegram", "home_assistant"];

/// What kind of answer an ask wants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AskType {
    Permission,
    Decision,
    Question,
    Review,
    Ack,
}

impl AskType {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Decision => "decision",
            Self::Question => "question",
            Self::Review => "review",
            Self::Ack => "ack",
        }
    }

    /// The buttons a person answers with; empty when the answer is text.
    #[must_use]
    pub fn buttons(self, choices: &[String]) -> Vec<String> {
        match self {
            Self::Permission => vec!["Allow".to_string(), "Deny".to_string()],
            Self::Decision => choices.to_vec(),
            Self::Question => Vec::new(),
            Self::Review => vec!["Approve".to_string(), "Changes requested".to_string()],
            Self::Ack => vec!["Seen".to_string()],
        }
    }
}

impl std::str::FromStr for AskType {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "permission" => Ok(Self::Permission),
            "decision" => Ok(Self::Decision),
            "question" => Ok(Self::Question),
            "review" => Ok(Self::Review),
            "ack" => Ok(Self::Ack),
            other => Err(format!(
                "unknown ask type `{other}`; use permission, decision, question, review or ack"
            )),
        }
    }
}

/// Where an ask was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AskOrigin {
    #[default]
    Mcp,
    Cli,
    /// The Claude Code channel shim, whose asks end with its session.
    Channel,
    Web,
    Telegram,
}

impl AskOrigin {
    /// The origin of a call by `caller`, from the surface its grant names.
    #[must_use]
    pub fn of(caller: &HubCaller) -> Self {
        match caller.grant_name.split_once('@').map(|(via, _)| via) {
            Some("cli") => Self::Cli,
            Some("web") => Self::Web,
            Some("telegram") => Self::Telegram,
            _ => Self::Mcp,
        }
    }
}

/// What a permission ask asks to do.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskScope {
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<String>,
}

/// The ask a post carries, as stored. The asker is the post's sender, its
/// body the post's body and its urgency the post's priority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskSpec {
    /// `human:<name>`, `role:<name>` or `grant:<key>`, resolved by the
    /// writer.
    pub to: String,
    #[serde(rename = "type")]
    pub kind: AskType,
    pub title: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<AskScope>,
    /// RFC 3339 UTC.
    pub deadline: String,
    /// A participant key (`human:`, `role:`, `grant:`, `session:`) woken
    /// when the ask settles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<String>,
    #[serde(default)]
    pub origin: AskOrigin,
    /// Made from an `expects_reply` post (§9.2): any later post in the
    /// thread by the addressee answers it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compat: bool,
}

/// An ask as a caller makes it, before the hub resolves and checks it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AskRequest {
    pub to: Option<Address>,
    #[serde(rename = "type")]
    pub kind: Option<AskType>,
    pub title: String,
    pub body: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<AskScope>,
    /// RFC 3339 or a duration such as `2d`; default 7 days.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deadline: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify: Option<Address>,
    /// Ask in this thread instead of starting a direct one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    pub priority: Priority,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<AskOrigin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// The project of the thread the ask starts (`docs/specs/hub-rethink.md`
    /// §4.2); not with `thread`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// The type of the thread the ask starts; not with `thread`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_type: Option<String>,
}

/// What a post answering an ask says, written with its `ask.answered`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskAnswerRef {
    pub ask: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The id of the `ask.answered` record; the post is shown only when it
    /// applied.
    pub transition: String,
}

/// Data of every `ask.*` transition record; the record type says which.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskTransitionData {
    pub ask: String,
    /// The state the record leaves: applied only when the ask is in it.
    pub from: String,
    /// Who acted; absent for transitions the host applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Sender>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The surface an answer came through (`web`, `telegram`, `cli`,
    /// `mcp`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    /// The answer's post.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post: Option<String>,
    /// The new addressee of a forward.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// `applied`, `not_applied`, `failed` or `lapsed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl AskTransitionData {
    fn new(ask: &str, from: &str) -> Self {
        Self {
            ask: ask.to_string(),
            from: from.to_string(),
            by: None,
            choice: None,
            text: None,
            via: None,
            post: None,
            to: None,
            outcome: None,
            reason: None,
        }
    }
}

/// Data of an `ask.attached` record: the migration's ask for an
/// `expects_reply` post written before asks (§9.2). Its id is the post's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskAttachedData {
    pub post: String,
    pub ask: AskSpec,
}

/// Data of an `ask.lease` record: the channel shim of `by` (its grant and
/// session) was polling at the record's time, so its pending asks stay
/// (§4.1 rule 7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskLeaseData {
    pub by: Sender,
}

/// The answer a person or agent gives.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// An ask's answer as surfaces show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskAnswerView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    pub by: SenderView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    pub at: String,
    /// Until when the person who answered may take it back.
    pub retract_until: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post: Option<String>,
}

/// What the asker recorded about acting on an answer, or `lapsed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskOutcomeView {
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub at: String,
}

/// An ask as surfaces show it. Body, scope and answer of a permission ask
/// are left out for readers who are neither its asker, its addressee nor an
/// operator (§3.2), unless the hub has `open_reading`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)] // independent facts about one ask
pub struct AskView {
    pub id: String,
    pub thread: String,
    pub thread_title: String,
    /// The thread's own project (`docs/specs/hub-rethink.md` §4.3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_project: Option<String>,
    /// The thread's type; `chat` when it has none.
    #[serde(default = "chat_type")]
    pub thread_type: String,
    /// Whom the thread is for.
    #[serde(default)]
    pub audience: String,
    /// Who started the thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter: Option<SenderView>,
    /// The carrying post's position.
    pub position: u64,
    /// The position of the record that gave the ask its state.
    pub state_position: u64,
    pub asker: SenderView,
    /// `human:<name>`, `@<role>` or `grant:<name>`.
    pub to: String,
    #[serde(rename = "type")]
    pub kind: AskType,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    /// The buttons that answer it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buttons: Vec<String>,
    /// Whether a text answer is taken.
    pub text: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<AskScope>,
    pub deadline: String,
    pub urgency: Priority,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<String>,
    pub origin: AskOrigin,
    /// `pending`, `answered`, `expired` or `withdrawn`.
    pub state: String,
    /// Answered after its retract window, expired or withdrawn.
    pub settled: bool,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<AskAnswerView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<AskOutcomeView>,
    /// Earlier addressees, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forwarded_from: Vec<String>,
    /// Only the asker, the addressee and operators see the whole of a
    /// permission ask, unless the hub has `open_reading`: then every reader
    /// of its thread does.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub redacted: bool,
    /// Whether the reader may answer it now.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub answerable: bool,
    /// Whether the ask is the reader's own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mine: bool,
}

/// Which asks a list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AskFilter {
    /// Pending asks the caller may answer, by deadline, urgency and age.
    #[default]
    NeedsMe,
    /// The caller's own asks, newest first.
    Mine,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskList {
    pub asks: Vec<AskView>,
}

/// What an ask call did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskOutcome {
    pub ask: AskView,
    /// The post the call wrote: the ask's carrying post, an answer or a
    /// forward.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post: Option<PostView>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replayed: bool,
    /// Advice for the caller, such as an unknown project's valid names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<String>,
}

/// What the hub supports (`GET /hub/capabilities`, §9.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)] // independent feature flags
pub struct HubCapabilities {
    pub format: u32,
    pub asks: bool,
    pub defaults: bool,
    pub incidents: bool,
    /// Thread metadata: `thread_set`, and `project` and `thread_type` on
    /// posts and asks (`docs/specs/hub-rethink.md` §4). Absent from hubs
    /// before it.
    #[serde(default)]
    pub meta: bool,
}

impl HubCapabilities {
    /// What this version supports.
    #[must_use]
    pub fn current() -> Self {
        Self {
            format: record::HUB_FORMAT,
            asks: true,
            defaults: false,
            incidents: false,
            meta: true,
        }
    }
}

/// A recorded answer: what, by whom, via which surface, when, and the post
/// that carries it.
pub(crate) type StoredAnswer = (AnswerInput, Sender, Option<String>, String, Option<String>);

/// An ask's row in the index.
#[derive(Debug, Clone)]
pub(crate) struct AskRow {
    pub id: String,
    pub thread: String,
    pub seq: u64,
    pub asker: Sender,
    pub spec: AskSpec,
    pub urgency: Priority,
    pub created_at: String,
    pub state: String,
    pub state_seq: u64,
    pub answer: Option<StoredAnswer>,
    pub window_ends: Option<String>,
    pub settled_at: Option<String>,
    pub reason: Option<String>,
    pub outcome: Option<AskOutcomeView>,
    pub forwarded_from: Vec<String>,
    pub body: String,
    pub thread_title: String,
    pub answer_transition: Option<String>,
}

impl AskRow {
    /// Answered after the retract window, expired or withdrawn.
    pub fn settled(&self, now: jiff::Timestamp) -> bool {
        match self.state.as_str() {
            "expired" | "withdrawn" => true,
            "answered" => self.window_open(now).is_none(),
            _ => false,
        }
    }

    /// The end of an open retract window.
    fn window_open(&self, now: jiff::Timestamp) -> Option<jiff::Timestamp> {
        let ends: jiff::Timestamp = self.window_ends.as_deref()?.parse().ok()?;
        (self.state == "answered" && now < ends).then_some(ends)
    }

    fn deadline(&self) -> Option<jiff::Timestamp> {
        self.spec.deadline.parse().ok()
    }
}

pub(crate) const ASK_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS asks (
    id TEXT PRIMARY KEY,
    thread TEXT NOT NULL,
    seq INTEGER NOT NULL,
    asker_key TEXT NOT NULL,
    asker_human TEXT,
    asker_session TEXT,
    asker_json TEXT NOT NULL,
    spec TEXT NOT NULL,
    to_addr TEXT NOT NULL,
    type TEXT NOT NULL,
    deadline TEXT NOT NULL,
    urgency TEXT NOT NULL,
    notify TEXT,
    origin TEXT NOT NULL,
    created_at TEXT NOT NULL,
    state TEXT NOT NULL,
    state_seq INTEGER NOT NULL,
    prior_state TEXT,
    answer_json TEXT,
    answer_by TEXT,
    answer_via TEXT,
    answer_at TEXT,
    answer_post TEXT,
    answer_transition TEXT,
    window_ends TEXT,
    settled_at TEXT,
    reason TEXT,
    outcome TEXT,
    outcome_reason TEXT,
    outcome_at TEXT,
    forwarded_from TEXT NOT NULL DEFAULT '[]',
    settled_by TEXT
);
CREATE INDEX IF NOT EXISTS asks_state_to ON asks (state, to_addr);
CREATE INDEX IF NOT EXISTS asks_asker ON asks (asker_key, state);
CREATE INDEX IF NOT EXISTS asks_thread ON asks (thread);
CREATE TABLE IF NOT EXISTS ask_transitions (
    id TEXT PRIMARY KEY,
    ask TEXT NOT NULL,
    kind TEXT NOT NULL,
    applied INTEGER NOT NULL,
    seq INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS principals (
    grant_key TEXT PRIMARY KEY,
    principal TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS principals_principal ON principals (principal);
CREATE TABLE IF NOT EXISTS leases (
    grant_key TEXT NOT NULL,
    session TEXT NOT NULL,
    seen_at TEXT NOT NULL,
    PRIMARY KEY (grant_key, session)
);
";

/// The outcome of an Allow not acted on within 15 minutes: it lapses.
fn lapse_record(row: &AskRow, now: jiff::Timestamp) -> Result<Option<HubRecord>, HubError> {
    if !lapse_due(row, now) {
        return Ok(None);
    }
    let mut data = AskTransitionData::new(&row.id, "answered");
    data.outcome = Some("lapsed".to_string());
    data.reason = Some("not acted on within 15 minutes".to_string());
    let mut record = HubRecord::new(TYPE_ASK_OUTCOME, Some(row.thread.clone()), &data, now)?;
    record.id = format!(
        "{}.lapsed",
        row.answer_transition.as_deref().unwrap_or(&row.id)
    );
    Ok(Some(record))
}

/// The asker's withdrawal of an ask in a thread it resolved (§4.1 rule 8),
/// whichever way the resolve came (a post, a delayed post, a reply that
/// answers), and again for an ask an answer taken back left pending in the
/// resolved thread. `by` is the resolving post's sender, who acts as the
/// asker's principal. Written by whichever hub sees it first; the id names
/// the pending spell it ends, so a second spell gets its own.
fn resolve_withdrawal(
    row: &AskRow,
    resolver: Sender,
    now: jiff::Timestamp,
) -> Result<HubRecord, HubError> {
    let mut data = AskTransitionData::new(&row.id, "pending");
    data.by = Some(resolver);
    data.reason = Some("thread resolved".to_string());
    let mut record = HubRecord::new(TYPE_ASK_WITHDRAWN, Some(row.thread.clone()), &data, now)?;
    record.id = format!("{}.withdrawn.resolved.{}", row.id, row.state_seq);
    Ok(record)
}

/// SQL for the sender (`sender_json`) of the post that resolved the
/// thread of a pending ask `a` after it was asked, when the asker sent it:
/// the thread is resolved, so the latest post that set its state resolved
/// it (a hub-composed answer post after it leaves the state alone, §4.4);
/// that post came after the ask; and its sender acts as the asker's
/// principal (a person by name, a grant by its principal, so a rotated
/// token counts), for a channel ask from the same session, so one
/// session's resolve leaves another session's prompt alone. `NULL`
/// otherwise.
fn resolving_sender_sql() -> String {
    format!(
        "(SELECT r.sender_json FROM posts r JOIN threads rt ON rt.id = r.thread
          WHERE a.state = 'pending' AND r.thread = a.thread AND rt.state = 'resolved'
            AND r.seq = (SELECT MAX(q.seq) FROM posts q
                         WHERE q.thread = a.thread AND q.resolve IS NOT NULL)
            AND r.resolve = 1 AND r.seq > a.seq
            AND CASE WHEN a.asker_human IS NOT NULL THEN r.sender_human = a.asker_human
                ELSE r.sender_human IS NULL
                     AND IFNULL((SELECT b.principal FROM principals b
                                 WHERE b.grant_key = r.sender_key),
                                'grant:' || r.sender_key) = {ASKER_PRINCIPAL}
                     AND (a.origin <> 'channel'
                          OR IFNULL(r.sender_session, '') = IFNULL(a.asker_session, ''))
                END)"
    )
}

fn chat_type() -> String {
    "chat".to_string()
}

/// A thread's project, type, audience and starter, as asks show them.
struct ThreadLabels {
    project: Option<String>,
    thread_type: String,
    audience: String,
    starter: Option<SenderView>,
}

fn thread_labels(connection: &Connection, thread: &str) -> Result<ThreadLabels, HubError> {
    connection
        .query_row(
            "SELECT project, type, started_for, topic, starter_json FROM threads WHERE id = ?1",
            [thread],
            |row| {
                let started_for: String = row.get(2)?;
                let topic: Option<String> = row.get(3)?;
                let starter: Option<String> = row.get(4)?;
                Ok(ThreadLabels {
                    project: row.get(0)?,
                    thread_type: row.get::<_, Option<String>>(1)?.unwrap_or_else(chat_type),
                    audience: super::audience_of(&started_for, topic.as_deref()),
                    starter: starter
                        .and_then(|json| serde_json::from_str::<Sender>(&json).ok())
                        .as_ref()
                        .map(SenderView::from),
                })
            },
        )
        .optional()
        .map_err(sql)
        .map(|labels| {
            labels.unwrap_or(ThreadLabels {
                project: None,
                thread_type: chat_type(),
                audience: String::new(),
                starter: None,
            })
        })
}

/// The caller's pending asks in `thread` that a resolve by them would
/// withdraw: asked as their principal and, for a channel ask, from the same
/// session ([`resolving_sender_sql`]).
pub(crate) fn own_pending_asks(
    connection: &Connection,
    caller: &HubCaller,
    thread: &str,
) -> Result<u64, HubError> {
    let principal = caller_principal(connection, caller)?;
    connection
        .query_row(
            &format!(
                "SELECT COUNT(*) FROM asks a WHERE a.thread = ?1 AND a.state = 'pending'
                   AND {ASKER_PRINCIPAL} = ?2
                   AND (?3 IS NOT NULL OR a.origin <> 'channel'
                        OR IFNULL(a.asker_session, '') = ?4)"
            ),
            params![
                thread,
                principal,
                caller.human,
                caller.session.clone().unwrap_or_default()
            ],
            |row| row.get(0),
        )
        .map_err(sql)
}

/// The SQL principal of a row's asker (`a.asker_key`, `a.asker_human`).
pub(crate) const ASKER_PRINCIPAL: &str = "CASE WHEN a.asker_human IS NOT NULL
    THEN 'human:' || a.asker_human
    ELSE IFNULL((SELECT b.principal FROM principals b WHERE b.grant_key = a.asker_key),
                'grant:' || a.asker_key) END";

/// The principal of grant `key`: its binding, else itself.
pub(crate) fn principal_of(connection: &Connection, key: &str) -> Result<String, HubError> {
    Ok(connection
        .query_row(
            "SELECT principal FROM principals WHERE grant_key = ?1",
            [key],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(sql)?
        .unwrap_or_else(|| format!("grant:{key}")))
}

/// The caller's principal: their person, else their grant's principal.
pub(crate) fn caller_principal(
    connection: &Connection,
    caller: &HubCaller,
) -> Result<String, HubError> {
    match &caller.human {
        Some(human) => Ok(format!("human:{human}")),
        None => principal_of(connection, &caller.grant_key),
    }
}

/// The principal of a sender.
fn sender_principal(connection: &Connection, sender: &Sender) -> Result<String, HubError> {
    match &sender.human {
        Some(human) => Ok(format!("human:{human}")),
        None => principal_of(connection, &sender.grant_key),
    }
}

/// Grant keys acting as `principal`: those bound to it, and the grant whose
/// implicit principal it is.
pub(crate) fn principal_keys(
    connection: &Connection,
    principal: &str,
) -> Result<Vec<String>, HubError> {
    let mut statement = connection
        .prepare("SELECT grant_key FROM principals WHERE principal = ?1")
        .map_err(sql)?;
    let mut keys = statement
        .query_map([principal], |row| row.get::<_, String>(0))
        .map_err(sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql)?;
    if let Some(key) = principal.strip_prefix("grant:") {
        let bound_elsewhere: bool = connection
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM principals WHERE grant_key = ?1 AND principal <> ?2)",
                params![key, principal],
                |row| row.get(0),
            )
            .map_err(sql)?;
        if !bound_elsewhere {
            keys.push(key.to_string());
        }
    }
    keys.sort();
    keys.dedup();
    Ok(keys)
}

/// Folds a post's ask into the index.
pub(crate) fn fold_ask(
    connection: &Connection,
    sequence: u64,
    id: &str,
    time: &str,
    post: &PostData,
    spec: &AskSpec,
) -> Result<(), HubError> {
    let asker = serde_json::to_string(&post.sender)
        .map_err(|error| HubError::Internal(error.to_string()))?;
    let spec_json =
        serde_json::to_string(spec).map_err(|error| HubError::Internal(error.to_string()))?;
    connection
        .execute(
            "INSERT OR IGNORE INTO asks
                (id, thread, seq, asker_key, asker_human, asker_session, asker_json, spec, to_addr,
                 type, deadline, urgency, notify, origin, created_at, state, state_seq)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 'pending', ?3)",
            params![
                id,
                post.thread,
                sequence,
                post.sender.grant_key,
                post.sender.human,
                post.sender.session,
                asker,
                spec_json,
                spec.to,
                spec.kind.as_str(),
                spec.deadline,
                post.priority.as_str(),
                spec.notify,
                serde_json::to_value(spec.origin)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_string))
                    .unwrap_or_default(),
                time,
            ],
        )
        .map_err(sql)?;
    Ok(())
}

/// Folds an `ask.attached` record: an ask for a post written before asks.
pub(crate) fn fold_attached(
    connection: &Connection,
    sequence: u64,
    time: &str,
    attached: &AskAttachedData,
) -> Result<(), HubError> {
    let post: Option<(String, String, String, String)> = connection
        .query_row(
            "SELECT thread, sender_json, priority, body FROM posts WHERE id = ?1",
            [&attached.post],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(sql)?;
    let Some((thread, sender_json, priority, body)) = post else {
        return Ok(());
    };
    let sender: Sender =
        serde_json::from_str(&sender_json).map_err(|error| HubError::Index(error.to_string()))?;
    let data = PostData {
        thread,
        start: None,
        sender,
        kind: String::new(),
        body,
        expects_reply: true,
        priority: serde_json::from_value(serde_json::Value::String(priority)).unwrap_or_default(),
        reply_to: None,
        resolve: None,
        participants: Vec::new(),
        refs: Vec::new(),
        attachments: Vec::new(),
        choices: Vec::new(),
        answer: None,
        ask: None,
        ask_answer: None,
        composed: false,
        idempotency_key: None,
        request_digest: None,
        reaches_human: false,
    };
    fold_ask(
        connection,
        sequence,
        &attached.post,
        time,
        &data,
        &attached.ask,
    )
}

/// Binds a grant to a principal, or (`None`) unbinds it (§3.1).
pub(crate) fn fold_principal(
    connection: &Connection,
    grant_key: &str,
    principal: Option<&str>,
) -> Result<(), HubError> {
    match principal {
        Some(principal) => connection.execute(
            "INSERT INTO principals (grant_key, principal) VALUES (?1, ?2)
             ON CONFLICT (grant_key) DO UPDATE SET principal = excluded.principal",
            params![grant_key, principal],
        ),
        None => connection.execute("DELETE FROM principals WHERE grant_key = ?1", [grant_key]),
    }
    .map(|_| ())
    .map_err(sql)
}

/// Folds an ask transition. It applies only when the ask is in the state
/// the record leaves; whether it did is kept, so the answer post written
/// with an `ask.answered` is shown only for the answer that won.
pub(crate) fn fold_transition(
    connection: &Connection,
    sequence: u64,
    record: &HubRecord,
    data: &AskTransitionData,
) -> Result<(), HubError> {
    let applies = transition_applies(connection, record, data)?;
    connection
        .execute(
            "INSERT OR IGNORE INTO ask_transitions (id, ask, kind, applied, seq)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![record.id, data.ask, record.kind, applies, sequence],
        )
        .map_err(sql)?;
    if applies {
        apply_transition(connection, sequence, record, data)?;
    }
    Ok(())
}

/// Whether a transition record applies: the ask is in the state it names,
/// and the transition's own rule holds. The rules are those the hub's own
/// calls check, so a record no hub writes (an answer by the asker, an
/// expiry before the deadline) changes nothing.
fn transition_applies(
    connection: &Connection,
    record: &HubRecord,
    data: &AskTransitionData,
) -> Result<bool, HubError> {
    let Some(row) = ask_by_id(connection, &data.ask)? else {
        return Ok(false);
    };
    let Some(time) = record.timestamp() else {
        return Ok(false);
    };
    if row.state != data.from {
        return Ok(false);
    }
    let window_over = row
        .window_ends
        .as_deref()
        .and_then(|end| end.parse::<jiff::Timestamp>().ok())
        .is_none_or(|end| time >= end);
    let asker = sender_principal(connection, &row.asker)?;
    let by_asker = match &data.by {
        Some(by) => sender_principal(connection, by)? == asker,
        None => false,
    };
    Ok(match record.kind.as_str() {
        TYPE_ASK_ANSWERED => {
            data.from == "pending"
                && match &data.by {
                    Some(by) => !by_asker && acts_for_addressee(connection, &row, by)?,
                    None => false,
                }
        }
        TYPE_ASK_FORWARDED => {
            data.from == "pending"
                && match (&data.by, &data.to) {
                    (Some(by), Some(to)) => {
                        !by_asker
                            && acts_for_addressee(connection, &row, by)?
                            && *to != row.spec.to
                            && !row.forwarded_from.contains(to)
                            && address_principal(connection, to)? != asker
                    }
                    _ => false,
                }
        }
        TYPE_ASK_RETRACTED => {
            data.from == "answered"
                && same_actor(
                    row.answer
                        .as_ref()
                        .and_then(|(_, by, ..)| serde_json::to_string(by).ok())
                        .as_deref(),
                    data.by.as_ref(),
                )
                && within(row.window_ends.as_deref(), &record.time)
                && (row.spec.kind != AskType::Permission
                    || data.by.as_ref().is_some_and(approving_surface))
        }
        TYPE_ASK_WITHDRAWN => {
            data.from == "pending"
                && match &data.by {
                    Some(_) => by_asker,
                    None => host_withdrawal(connection, &row, data.reason.as_deref(), time)?,
                }
        }
        TYPE_ASK_EXPIRED => {
            data.from == "pending"
                && window_over
                && row.deadline().is_some_and(|deadline| time >= deadline)
        }
        TYPE_ASK_OUTCOME => {
            data.from == "answered"
                && row.outcome.is_none()
                && window_over
                && match data.outcome.as_deref() {
                    Some("lapsed") => data.by.is_none() && lapse_due(&row, time),
                    Some("applied" | "not_applied" | "failed") => by_asker,
                    _ => false,
                }
        }
        _ => false,
    })
}

/// Whether `by` may act for an ask's addressee: the person it names (for a
/// permission ask only through the web app, Telegram or Home Assistant), the grant it names
/// or one bound to the same principal, or for a role anyone but the asker
/// (who holds a role is configuration, not stream state).
fn acts_for_addressee(
    connection: &Connection,
    row: &AskRow,
    by: &Sender,
) -> Result<bool, HubError> {
    let to = row.spec.to.as_str();
    if let Some(human) = to.strip_prefix("human:") {
        return Ok(by.human.as_deref() == Some(human)
            && (row.spec.kind != AskType::Permission || approving_surface(by)));
    }
    if row.spec.kind == AskType::Permission {
        return Ok(false);
    }
    if let Some(key) = to.strip_prefix("grant:") {
        return Ok(by.human.is_none()
            && (by.grant_key == key
                || principal_of(connection, &by.grant_key)? == principal_of(connection, key)?));
    }
    Ok(to.starts_with("role:"))
}

/// Whether `by` came through a surface that answers permission asks.
fn approving_surface(by: &Sender) -> bool {
    by.human.is_some()
        && by
            .grant
            .split_once('@')
            .is_some_and(|(via, _)| PERMISSION_VIAS.contains(&via))
}

/// The principal an ask address stands for: a grant's principal, else the
/// address itself.
fn address_principal(connection: &Connection, address: &str) -> Result<String, HubError> {
    match address.strip_prefix("grant:") {
        Some(key) => principal_of(connection, key),
        None => Ok(address.to_string()),
    }
}

/// SQL: grant `key` (an expression) is revoked and no active grant acts
/// as its principal, so its asks have nobody left to settle them. A token
/// rotated with `--replace`, or rebound, keeps its asks.
fn asker_gone(key: &str) -> String {
    format!(
        "(EXISTS (SELECT 1 FROM grant_names g WHERE g.grant_key = {key} AND g.revoked = 1)
          AND NOT EXISTS (SELECT 1 FROM grant_names o WHERE o.revoked = 0 AND o.grant_key <> {key}
            AND IFNULL((SELECT po.principal FROM principals po WHERE po.grant_key = o.grant_key), 'grant:' || o.grant_key)
              = IFNULL((SELECT pa.principal FROM principals pa WHERE pa.grant_key = {key}), 'grant:' || {key})))"
    )
}

/// Whether a host withdrawal holds at `time`: the asker's grant is revoked,
/// or a channel ask's shim has not renewed its lease for [`CHANNEL_LEASE`].
fn host_withdrawal(
    connection: &Connection,
    row: &AskRow,
    reason: Option<&str>,
    time: jiff::Timestamp,
) -> Result<bool, HubError> {
    match reason {
        Some("asker revoked") => {
            if row.asker.human.is_some() {
                return Ok(false);
            }
            connection
                .query_row(
                    &format!("SELECT {}", asker_gone("?1")),
                    [&row.asker.grant_key],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(sql)
        }
        Some("session ended") => {
            if row.spec.origin != AskOrigin::Channel {
                return Ok(false);
            }
            Ok(lease_ends(connection, row)?.is_some_and(|ends| time >= ends))
        }
        _ => Ok(false),
    }
}

/// When a channel ask's lease runs out: [`CHANNEL_LEASE`] after its shim
/// last renewed it, or after the ask was made.
fn lease_ends(connection: &Connection, row: &AskRow) -> Result<Option<jiff::Timestamp>, HubError> {
    let seen: Option<String> = connection
        .query_row(
            "SELECT seen_at FROM leases WHERE grant_key = ?1 AND session = ?2",
            params![
                row.asker.grant_key,
                row.asker.session.clone().unwrap_or_default()
            ],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql)?;
    let created = row.created_at.parse::<jiff::Timestamp>().ok();
    let seen = seen.and_then(|seen| seen.parse::<jiff::Timestamp>().ok());
    let last = match (created, seen) {
        (Some(created), Some(seen)) => Some(created.max(seen)),
        (created, seen) => created.or(seen),
    };
    Ok(last.and_then(|last| last.checked_add(CHANNEL_LEASE).ok()))
}

/// Whether an answered permission ask's Allow has lapsed at `time`.
fn lapse_due(row: &AskRow, time: jiff::Timestamp) -> bool {
    row.spec.kind == AskType::Permission
        && row.answer.as_ref().is_some_and(|(input, _, _, at, _)| {
            input.choice.as_deref() == Some("Allow")
                && at
                    .parse::<jiff::Timestamp>()
                    .ok()
                    .and_then(|at| at.checked_add(ALLOW_VALID_FOR).ok())
                    .is_some_and(|due| time >= due)
        })
}

/// Folds a channel shim's lease: the latest renewal counts.
pub(crate) fn fold_lease(
    connection: &Connection,
    time: &str,
    lease: &AskLeaseData,
) -> Result<(), HubError> {
    if lease.by.human.is_some() {
        return Ok(());
    }
    connection
        .execute(
            "INSERT INTO leases (grant_key, session, seen_at) VALUES (?1, ?2, ?3)
             ON CONFLICT (grant_key, session) DO UPDATE
                SET seen_at = MAX(seen_at, excluded.seen_at)",
            params![
                lease.by.grant_key,
                lease.by.session.clone().unwrap_or_default(),
                time
            ],
        )
        .map_err(sql)?;
    Ok(())
}

/// Who acted, as `settled_by` stores it: a person by name, an agent by its
/// grant key and session, so a sibling session is someone else.
pub(crate) fn actor(sender: &Sender) -> String {
    match &sender.human {
        Some(human) => format!("human:{human}"),
        None => format!(
            "{}/{}",
            sender.grant_key,
            sender.session.as_deref().unwrap_or("")
        ),
    }
}

/// Folds an expiry or a withdrawal into the ask's row.
fn settle(
    connection: &Connection,
    sequence: u64,
    record: &HubRecord,
    data: &AskTransitionData,
    state: &str,
) -> Result<(), HubError> {
    // Who withdrew, so that actor is not woken by it (§4.1 rule 9); the
    // asker's other sessions and grants are.
    let by = data.by.as_ref().map(actor);
    connection
        .execute(
            "UPDATE asks SET state = ?2, state_seq = ?3, settled_at = ?4, reason = ?5,
                settled_by = ?6
             WHERE id = ?1",
            params![data.ask, state, sequence, record.time, data.reason, by],
        )
        .map_err(sql)?;
    Ok(())
}

/// Applies a transition that [`transition_applies`] accepted.
fn apply_transition(
    connection: &Connection,
    sequence: u64,
    record: &HubRecord,
    data: &AskTransitionData,
) -> Result<(), HubError> {
    let by = data
        .by
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|error| HubError::Internal(error.to_string()))?;
    match record.kind.as_str() {
        TYPE_ASK_ANSWERED => {
            let answer = serde_json::to_string(&AnswerInput {
                choice: data.choice.clone(),
                text: data.text.clone(),
            })
            .map_err(|error| HubError::Internal(error.to_string()))?;
            let window = record
                .timestamp()
                .and_then(|time| time.checked_add(RETRACT_WINDOW).ok())
                .map_or_else(|| record.time.clone(), format_time);
            connection
                .execute(
                    "UPDATE asks SET state = 'answered', prior_state = ?2, state_seq = ?3,
                        answer_json = ?4, answer_by = ?5, answer_via = ?6, answer_at = ?7,
                        answer_post = ?8, answer_transition = ?9, window_ends = ?10,
                        settled_at = ?10
                     WHERE id = ?1",
                    params![
                        data.ask,
                        data.from,
                        sequence,
                        answer,
                        by,
                        data.via,
                        record.time,
                        data.post,
                        record.id,
                        window
                    ],
                )
                .map_err(sql)?;
        }
        TYPE_ASK_RETRACTED => {
            connection
                .execute(
                    "UPDATE posts SET answer_retracted = 1
                     WHERE id = (SELECT answer_post FROM asks WHERE id = ?1)",
                    [&data.ask],
                )
                .map_err(sql)?;
            // The window's end stays: a deadline inside it waits for it.
            connection
                .execute(
                    "UPDATE asks SET state = IFNULL(prior_state, 'pending'), prior_state = NULL,
                        state_seq = ?2, answer_json = NULL, answer_by = NULL, answer_via = NULL,
                        answer_at = NULL, answer_post = NULL, answer_transition = NULL,
                        settled_at = NULL, outcome = NULL, outcome_reason = NULL,
                        outcome_at = NULL
                     WHERE id = ?1",
                    params![data.ask, sequence],
                )
                .map_err(sql)?;
        }
        TYPE_ASK_WITHDRAWN | TYPE_ASK_EXPIRED => {
            let state = if record.kind == TYPE_ASK_EXPIRED {
                "expired"
            } else {
                "withdrawn"
            };
            settle(connection, sequence, record, data, state)?;
        }
        TYPE_ASK_FORWARDED => {
            connection
                .execute(
                    "UPDATE asks SET
                        forwarded_from = json_insert(forwarded_from, '$[#]', to_addr),
                        to_addr = ?2,
                        spec = json_set(spec, '$.to', ?2),
                        state_seq = ?3
                     WHERE id = ?1",
                    params![data.ask, data.to, sequence],
                )
                .map_err(sql)?;
        }
        TYPE_ASK_OUTCOME => {
            connection
                .execute(
                    "UPDATE asks SET outcome = ?2, outcome_reason = ?3, outcome_at = ?4
                     WHERE id = ?1",
                    params![data.ask, data.outcome, data.reason, record.time],
                )
                .map_err(sql)?;
        }
        _ => {}
    }
    Ok(())
}

/// Whether the actor of a retract is who answered.
fn same_actor(answer_by: Option<&str>, by: Option<&Sender>) -> bool {
    let (Some(answer_by), Some(by)) = (answer_by, by) else {
        return false;
    };
    let Ok(answered) = serde_json::from_str::<Sender>(answer_by) else {
        return false;
    };
    match (&answered.human, &by.human) {
        (Some(left), Some(right)) => left == right,
        (None, None) => answered.grant_key == by.grant_key,
        _ => false,
    }
}

fn within(window_ends: Option<&str>, time: &str) -> bool {
    match (
        window_ends.and_then(|end| end.parse::<jiff::Timestamp>().ok()),
        time.parse::<jiff::Timestamp>().ok(),
    ) {
        (Some(end), Some(time)) => time <= end,
        _ => false,
    }
}

/// Whether an ask transition record with this id applied.
pub(crate) fn transition_applied(connection: &Connection, id: &str) -> Result<bool, HubError> {
    Ok(connection
        .query_row(
            "SELECT applied FROM ask_transitions WHERE id = ?1",
            [id],
            |row| row.get::<_, bool>(0),
        )
        .optional()
        .map_err(sql)?
        .unwrap_or(false))
}

/// The stream position below which inboxes and feeds stay: the first answer
/// still inside its retract window, so nobody is woken by an answer that may
/// be taken back.
pub(crate) fn answer_hold(
    connection: &Connection,
    now: jiff::Timestamp,
) -> Result<Option<u64>, HubError> {
    connection
        .query_row(
            "SELECT MIN(state_seq) FROM asks WHERE state = 'answered' AND window_ends > ?1",
            [format_time(now)],
            |row| row.get::<_, Option<u64>>(0),
        )
        .map_err(sql)
}

pub(crate) fn ask_by_id(connection: &Connection, id: &str) -> Result<Option<AskRow>, HubError> {
    connection
        .query_row(
            "SELECT a.*, p.body AS post_body, t.title AS thread_title FROM asks a
             LEFT JOIN posts p ON p.id = a.id
             LEFT JOIN threads t ON t.id = a.thread
             WHERE a.id = ?1",
            [id],
            ask_from_row,
        )
        .optional()
        .map_err(sql)
}

pub(crate) fn ask_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AskRow> {
    let decode = |error: serde_json::Error| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, error.into())
    };
    let asker: Sender =
        serde_json::from_str(&row.get::<_, String>("asker_json")?).map_err(decode)?;
    let mut spec: AskSpec = serde_json::from_str(&row.get::<_, String>("spec")?).map_err(decode)?;
    spec.to = row.get("to_addr")?;
    let answer = match row.get::<_, Option<String>>("answer_json")? {
        Some(answer) => {
            let input: AnswerInput = serde_json::from_str(&answer).map_err(decode)?;
            let by: Sender = row
                .get::<_, Option<String>>("answer_by")?
                .and_then(|by| serde_json::from_str(&by).ok())
                .unwrap_or_else(|| Sender {
                    grant_key: String::new(),
                    grant: String::new(),
                    session: None,
                    human: None,
                });
            Some((
                input,
                by,
                row.get::<_, Option<String>>("answer_via")?,
                row.get::<_, Option<String>>("answer_at")?
                    .unwrap_or_default(),
                row.get::<_, Option<String>>("answer_post")?,
            ))
        }
        None => None,
    };
    let outcome = match row.get::<_, Option<String>>("outcome")? {
        Some(outcome) => Some(AskOutcomeView {
            outcome,
            reason: row.get("outcome_reason")?,
            at: row
                .get::<_, Option<String>>("outcome_at")?
                .unwrap_or_default(),
        }),
        None => None,
    };
    Ok(AskRow {
        id: row.get("id")?,
        thread: row.get("thread")?,
        seq: row.get("seq")?,
        asker,
        spec,
        urgency: serde_json::from_value(serde_json::Value::String(row.get("urgency")?))
            .unwrap_or_default(),
        created_at: row.get("created_at")?,
        state: row.get("state")?,
        state_seq: row.get("state_seq")?,
        answer,
        window_ends: row.get("window_ends")?,
        settled_at: row.get("settled_at")?,
        reason: row.get("reason")?,
        outcome,
        forwarded_from: serde_json::from_str(&row.get::<_, String>("forwarded_from")?)
            .unwrap_or_default(),
        body: row
            .get::<_, Option<String>>("post_body")?
            .unwrap_or_default(),
        thread_title: row
            .get::<_, Option<String>>("thread_title")?
            .unwrap_or_default(),
        answer_transition: row.get("answer_transition")?,
    })
}

/// An address as an ask's `to` shows it: grants by name, roles as `@role`.
fn display_address(connection: &Connection, address: &str) -> String {
    if let Some(key) = address.strip_prefix("grant:") {
        let name: Option<String> = connection
            .query_row(
                "SELECT name FROM grant_names WHERE grant_key = ?1",
                [key],
                |row| row.get(0),
            )
            .optional()
            .ok()
            .flatten();
        return format!("grant:{}", name.unwrap_or_else(|| key.to_string()));
    }
    if let Some(rest) = address.strip_prefix("session:") {
        if let Some((label, key)) = rest.split_once('/') {
            if let Some(grant) = display_address(connection, &format!("grant:{key}"))
                .strip_prefix("grant:")
                .map(str::to_string)
            {
                return format!("session:{label}/{grant}");
            }
        }
    }
    if let Some(role) = address.strip_prefix("role:") {
        return format!("@{role}");
    }
    address.to_string()
}

/// A text answer cleaned of control and bidirectional formatting
/// characters, newlines kept.
fn clean_text(text: &str) -> String {
    text.chars()
        .filter(|character| {
            *character == '\n'
                || !(character.is_control()
                    || matches!(
                        character,
                        '\u{061C}'
                            | '\u{200E}'
                            | '\u{200F}'
                            | '\u{202A}'..='\u{202E}'
                            | '\u{2066}'..='\u{2069}'
                    ))
        })
        .collect::<String>()
        .trim()
        .to_string()
}

fn validate_scope(kind: AskType, scope: Option<&AskScope>) -> Result<Option<AskScope>, HubError> {
    let Some(scope) = scope else {
        return if kind == AskType::Permission {
            Err(HubError::argument(
                "scope",
                "a permission ask states its action: give `scope.action`",
            ))
        } else {
            Ok(None)
        };
    };
    if kind != AskType::Permission {
        return Err(HubError::argument(
            "scope",
            "only permission asks have a scope",
        ));
    }
    let action = clean_text(&scope.action);
    if action.is_empty() || action.chars().count() > MAX_ACTION_CHARS {
        return Err(HubError::argument(
            "scope",
            format!("`scope.action` takes 1–{MAX_ACTION_CHARS} characters"),
        ));
    }
    let line =
        |value: Option<&String>, max: usize, name: &str| -> Result<Option<String>, HubError> {
            match value.map(|value| sanitize_title(value)) {
                Some(value) if value.chars().count() > max => Err(HubError::argument(
                    "scope",
                    format!("`scope.{name}` takes at most {max} characters"),
                )),
                Some(value) if value.is_empty() => Ok(None),
                other => Ok(other),
            }
        };
    Ok(Some(AskScope {
        action,
        target: line(scope.target.as_ref(), MAX_TARGET_CHARS, "target")?,
        cost: line(scope.cost.as_ref(), MAX_COST_CHARS, "cost")?,
    }))
}

fn validate_ask_choices(kind: AskType, choices: &[String]) -> Result<Vec<String>, HubError> {
    if kind != AskType::Decision {
        if choices.is_empty() {
            return Ok(Vec::new());
        }
        return Err(HubError::argument(
            "choices",
            "only decisions offer choices",
        ));
    }
    if choices.len() < MIN_ASK_CHOICES || choices.len() > MAX_ASK_CHOICES {
        return Err(HubError::argument(
            "choices",
            format!("a decision offers {MIN_ASK_CHOICES}–{MAX_ASK_CHOICES} choices"),
        ));
    }
    let mut seen = BTreeSet::new();
    let mut labels = Vec::new();
    for choice in choices {
        let label = choice.trim();
        if label.is_empty()
            || label.chars().count() > super::MAX_CHOICE_CHARS
            || sanitize_title(label) != label
        {
            return Err(HubError::argument(
                "choices",
                format!(
                    "`{label}` is not a choice: use 1–{} characters on one line",
                    super::MAX_CHOICE_CHARS
                ),
            ));
        }
        if super::reserved_choice(label) {
            return Err(HubError::argument(
                "choices",
                format!("`{label}` reads as a permission verdict or a button; a decision never approves anything, so name the option (use a permission ask to ask for consent)"),
            ));
        }
        if !seen.insert(label.to_lowercase()) {
            return Err(HubError::argument(
                "choices",
                format!("`{label}` is offered twice"),
            ));
        }
        labels.push(label.to_string());
    }
    Ok(labels)
}

/// When an ask is due: an RFC 3339 time or a duration from now; 7 days by
/// default, at most 30.
fn deadline(text: Option<&str>, now: jiff::Timestamp) -> Result<jiff::Timestamp, HubError> {
    let due = match text.map(str::trim).filter(|text| !text.is_empty()) {
        None => now
            .checked_add(DEFAULT_DEADLINE)
            .map_err(|error| HubError::Internal(error.to_string()))?,
        Some(text) => {
            if let Ok(time) = text.parse::<jiff::Timestamp>() {
                time
            } else {
                let millis = vulcan_core::expression::functions::parse_duration_string(text)
                    .filter(|millis| *millis > 0)
                    .ok_or_else(|| {
                        HubError::argument(
                            "deadline",
                            format!(
                                "`{text}` is neither an RFC 3339 time nor a duration such as 2d"
                            ),
                        )
                    })?;
                now.saturating_add(jiff::SignedDuration::from_millis(millis))
                    .map_err(|error| HubError::argument("deadline", error.to_string()))?
            }
        }
    };
    if due <= now {
        return Err(HubError::argument("deadline", "the deadline has passed"));
    }
    let latest = now
        .checked_add(MAX_DEADLINE)
        .map_err(|error| HubError::Internal(error.to_string()))?;
    if due > latest {
        return Err(HubError::argument(
            "deadline",
            "an ask's deadline is at most 30 days ahead",
        ));
    }
    Ok(due)
}

impl Hub {
    /// Resolves and checks a new ask (§4): who may ask, whom, what, and the
    /// cap per asker and addressee. Compat asks from `expects_reply` posts
    /// skip the capability and the cap.
    pub(crate) fn resolve_ask(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        request: &AskRequest,
        thread_to: Option<&Address>,
        now: jiff::Timestamp,
    ) -> Result<AskSpec, HubError> {
        let kind = request.kind.ok_or_else(|| {
            HubError::argument(
                "type",
                "say what kind of ask this is: permission, decision, question, review or ack",
            )
        })?;
        if caller.human.is_none() {
            if !caller.access.asks {
                return Err(HubError::PermissionDenied(format!(
                    "grant `{}` may not ask: its profile has `hub = {{ asks = false, ... }}`",
                    caller.grant_name
                )));
            }
            if kind == AskType::Permission && !caller.access.ask_permission {
                return Err(HubError::PermissionDenied(format!(
                    "grant `{}` may not ask for permission: its profile needs `hub = {{ ask_permission = true, ... }}`",
                    caller.grant_name
                )));
            }
        }
        let to = request.to.as_ref().or(thread_to).ok_or_else(|| {
            HubError::argument(
                "to",
                "say whom the ask is for: `human:<name>`, `@<role>` or `grant:<name>`",
            )
        })?;
        let to = self.ask_address(connection, caller, to, kind)?;
        let title = sanitize_title(&request.title);
        if title.is_empty() {
            return Err(HubError::argument("title", "an ask needs a title"));
        }
        if title.chars().count() > super::MAX_TITLE_CHARS {
            return Err(HubError::argument(
                "title",
                format!("a title has at most {} characters", super::MAX_TITLE_CHARS),
            ));
        }
        let choices = validate_ask_choices(kind, &request.choices)?;
        let scope = validate_scope(kind, request.scope.as_ref())?;
        // Callers name only the channel origin, which binds their asks to
        // their session; the rest follow from the caller.
        let origin = match request.origin {
            Some(AskOrigin::Channel) if caller.human.is_none() => AskOrigin::Channel,
            _ => AskOrigin::of(caller),
        };
        let mut due = deadline(request.deadline.as_deref(), now)?;
        if origin == AskOrigin::Channel {
            // A channel ask lives while its session polls, renewing its lease
            // in the stream once a minute: an hour at most keeps that bounded.
            if let Ok(latest) = now.checked_add(MAX_CHANNEL_DEADLINE) {
                due = due.min(latest);
            }
        }
        let notify = match &request.notify {
            None => None,
            Some(Address::Topic(_)) => {
                return Err(HubError::argument(
                    "notify",
                    "notify a person, role, grant or session, not a topic",
                ))
            }
            Some(address) => {
                let (participants, _, _) = self.resolve_target(connection, caller, address)?;
                participants.into_iter().next()
            }
        };
        if caller.human.is_none() {
            let principal = caller_principal(connection, caller)?;
            self.check_cap(connection, &to, &principal, now)?;
        }
        Ok(AskSpec {
            to,
            kind,
            title,
            choices,
            scope,
            deadline: format_time(due),
            notify,
            origin,
            compat: false,
        })
    }

    /// Refuses a non-settled ask from `asker` (a principal) to `to` past
    /// `[hub.limits] open_asks` (§4.1 rule 11).
    fn check_cap(
        &self,
        connection: &Connection,
        to: &str,
        asker: &str,
        now: jiff::Timestamp,
    ) -> Result<(), HubError> {
        let open: u64 = connection
            .query_row(
                &format!(
                    "SELECT COUNT(*) FROM asks a WHERE a.to_addr = ?1
                       AND (a.state = 'pending' OR (a.state = 'answered' AND a.window_ends > ?2))
                       AND {ASKER_PRINCIPAL} = ?3"
                ),
                params![to, format_time(now), asker],
                |row| row.get(0),
            )
            .map_err(sql)?;
        let most = u64::from(self.config.limits.open_asks);
        if open >= most {
            return Err(HubError::RateLimited {
                message: format!(
                    "{open} asks from this asker to {} are open; at most {most} may wait at once, so withdraw one or wait for answers",
                    display_address(connection, to)
                ),
                retry_after: String::new(),
            });
        }
        Ok(())
    }

    /// An ask's addressee as stored (`human:`, `role:`, `grant:<key>`), once
    /// the asker may address it and the type allows it.
    fn ask_address(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        to: &Address,
        kind: AskType,
    ) -> Result<String, HubError> {
        let needs_human = matches!(kind, AskType::Permission | AskType::Ack);
        match to {
            Address::Human(_) => {}
            Address::Role(_) if !needs_human => {}
            Address::Grant(_) if matches!(kind, AskType::Question | AskType::Review) => {}
            _ => {
                return Err(HubError::argument(
                    "to",
                    if needs_human {
                        format!("{} asks go to a person (`human:<name>`)", kind.as_str())
                    } else {
                        format!(
                            "{} asks go to `human:<name>` or `@<role>`{}",
                            kind.as_str(),
                            if kind == AskType::Decision {
                                ""
                            } else {
                                " or `grant:<name>`"
                            }
                        )
                    },
                ))
            }
        }
        let (participants, _, _) = self.resolve_target(connection, caller, to)?;
        participants
            .into_iter()
            .next()
            .ok_or_else(|| HubError::argument("to", "that address takes no asks"))
    }

    /// Asks something of a person, role or grant: posts the ask in a new
    /// direct thread to its addressee, or in `thread`.
    pub fn ask(
        &self,
        caller: &HubCaller,
        request: &AskRequest,
        now: jiff::Timestamp,
    ) -> Result<AskOutcome, HubError> {
        let post = PostRequest {
            to: if request.thread.is_none() {
                request.to.clone()
            } else {
                None
            },
            thread: request.thread.clone(),
            // The title says it all when there is no body.
            body: if request.body.trim().is_empty() {
                request.title.clone()
            } else {
                request.body.clone()
            },
            title: request.thread.is_none().then(|| request.title.clone()),
            priority: request.priority,
            idempotency_key: request.idempotency_key.clone(),
            ask: Some(request.clone()),
            project: request.project.clone(),
            thread_type: request.thread_type.clone(),
            ..PostRequest::default()
        };
        let outcome = self.post(caller, &post, now)?;
        let connection = self.connection(now)?;
        let row = ask_by_id(&connection, &outcome.post.id)?
            .ok_or_else(|| HubError::Internal("the ask was not indexed".to_string()))?;
        Ok(AskOutcome {
            ask: self.ask_view(&connection, caller, &row, now)?,
            post: Some(outcome.post),
            replayed: outcome.replayed,
            hints: outcome.hints,
        })
    }

    /// The pending asks the caller may answer (`NeedsMe`), or their own.
    pub fn asks(
        &self,
        caller: &HubCaller,
        filter: AskFilter,
        now: jiff::Timestamp,
    ) -> Result<AskList, HubError> {
        Self::require_read(caller)?;
        let connection = self.connection(now)?;
        let rows = match filter {
            AskFilter::NeedsMe => {
                let mut addresses = vec![format_time(now)];
                addresses.extend(self.answer_addresses(&connection, caller)?);
                let marks = vec!["?"; addresses.len() - 1].join(", ");
                // Answers still inside their window stay, so their Undo does.
                let mut statement = connection
                    .prepare(&format!(
                        "SELECT a.*, p.body AS post_body, t.title AS thread_title FROM asks a
                         LEFT JOIN posts p ON p.id = a.id
                         LEFT JOIN threads t ON t.id = a.thread
                         WHERE (a.state = 'pending' OR (a.state = 'answered' AND a.window_ends > ?))
                           AND a.to_addr IN ({marks})
                         ORDER BY a.deadline, CASE a.urgency WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
                            ELSE 2 END, a.seq"
                    ))
                    .map_err(sql)?;
                let rows = statement
                    .query_map(rusqlite::params_from_iter(addresses.iter()), ask_from_row)
                    .map_err(sql)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(sql)?;
                rows
            }
            AskFilter::Mine => {
                let principal = caller_principal(&connection, caller)?;
                let mut statement = connection
                    .prepare(&format!(
                        "SELECT a.*, p.body AS post_body, t.title AS thread_title FROM asks a
                         LEFT JOIN posts p ON p.id = a.id
                         LEFT JOIN threads t ON t.id = a.thread
                         WHERE {ASKER_PRINCIPAL} = ?1 ORDER BY a.seq DESC LIMIT 100"
                    ))
                    .map_err(sql)?;
                let rows = statement
                    .query_map([principal], ask_from_row)
                    .map_err(sql)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(sql)?;
                rows
            }
        };
        let mut asks = Vec::new();
        for row in rows {
            if self
                .visible_thread(&connection, caller, &row.thread)
                .is_err()
            {
                continue;
            }
            let view = self.ask_view(&connection, caller, &row, now)?;
            let undoable = view.state == "answered" && !view.settled;
            if filter == AskFilter::NeedsMe && !view.answerable && !undoable {
                continue;
            }
            asks.push(view);
        }
        Ok(AskList { asks })
    }

    /// One ask, if the caller may read its thread.
    pub fn ask_detail(
        &self,
        caller: &HubCaller,
        id: &str,
        now: jiff::Timestamp,
    ) -> Result<AskView, HubError> {
        Self::require_read(caller)?;
        let connection = self.connection(now)?;
        // Read as the thread is: an operator reads the asks the operator
        // view shows in a thread.
        let missing = || HubError::NotFound(format!("no ask `{id}`"));
        let row = ask_by_id(&connection, id)?.ok_or_else(missing)?;
        self.readable_thread(&connection, caller, &row.thread)
            .map_err(|_| missing())?;
        self.ask_view(&connection, caller, &row, now)
    }

    fn visible_ask(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        id: &str,
    ) -> Result<AskRow, HubError> {
        let missing = || HubError::NotFound(format!("no ask `{id}`"));
        let row = ask_by_id(connection, id)?.ok_or_else(missing)?;
        // An ask in a thread read only through the operator view or open
        // reading is refused as read-only, not called missing.
        self.visible_thread(connection, caller, &row.thread)
            .map_err(|error| match error {
                HubError::PermissionDenied(_) => error,
                _ => missing(),
            })?;
        Ok(row)
    }

    /// The addresses whose asks the caller may answer: their person or
    /// grant (and grants bound to the same principal), and their roles.
    pub(crate) fn answer_addresses(
        &self,
        connection: &Connection,
        caller: &HubCaller,
    ) -> Result<Vec<String>, HubError> {
        let mut addresses = self.caller_roles(caller);
        if let Some(human) = &caller.human {
            addresses.push(format!("human:{human}"));
        } else {
            let principal = caller_principal(connection, caller)?;
            for key in principal_keys(connection, &principal)? {
                addresses.push(format!("grant:{key}"));
            }
            addresses.push(format!("grant:{}", caller.grant_key));
        }
        addresses.sort();
        addresses.dedup();
        Ok(addresses)
    }

    /// Why the caller may not answer `row`, or `None` when they may (§4.1
    /// rule 5): its addressee, never the asker, and for a permission ask
    /// only its person through the web app, Telegram or Home Assistant.
    fn answer_refusal(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        row: &AskRow,
    ) -> Result<Option<String>, HubError> {
        if caller.access.access < HubAccess::Post {
            return Ok(Some(
                "this connection may not post in the hub, so it may not answer".to_string(),
            ));
        }
        let principal = caller_principal(connection, caller)?;
        if sender_principal(connection, &row.asker)? == principal {
            return Ok(Some("an ask is never answered by its asker".to_string()));
        }
        if row.spec.kind == AskType::Permission {
            let via = caller.grant_name.split_once('@').map_or("", |(via, _)| via);
            if caller.human.is_none()
                || row.spec.to != format!("human:{}", caller.human.as_deref().unwrap_or_default())
            {
                return Ok(Some(format!(
                    "only {} answers this permission ask",
                    display_address(connection, &row.spec.to)
                )));
            }
            if !PERMISSION_VIAS.contains(&via) {
                return Ok(Some(
                    "permission asks are answered in the web app, Telegram or Home Assistant, never through the CLI or email"
                        .to_string(),
                ));
            }
            return Ok(None);
        }
        if self
            .answer_addresses(connection, caller)?
            .contains(&row.spec.to)
        {
            Ok(None)
        } else {
            Ok(Some(format!(
                "this ask is for {}",
                display_address(connection, &row.spec.to)
            )))
        }
    }

    /// The ask as `caller` sees it.
    #[allow(clippy::too_many_lines)] // one view, field by field
    pub(crate) fn ask_view(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        row: &AskRow,
        now: jiff::Timestamp,
    ) -> Result<AskView, HubError> {
        let principal = caller_principal(connection, caller)?;
        let mine = sender_principal(connection, &row.asker)? == principal;
        let addressee = caller
            .human
            .as_deref()
            .is_some_and(|human| row.spec.to == format!("human:{human}"));
        let operator = caller
            .human
            .as_deref()
            .is_some_and(|human| super::api::is_operator(&self.config, human));
        // Who held the ask before a forward still sees what they forwarded.
        let earlier = caller.human.as_deref().is_some_and(|human| {
            row.forwarded_from
                .iter()
                .any(|address| *address == format!("human:{human}"))
        });
        // With open reading every reader of the thread sees it whole.
        let redacted = row.spec.kind == AskType::Permission
            && !self.config.open_reading
            && !(mine || addressee || operator || earlier);
        // Inside the retract window only who answered sees the answer: to
        // everyone else, the asker included, the ask is still pending.
        let hidden = Self::answer_hidden(caller, row, now);
        let state = if hidden {
            "pending"
        } else {
            row.state.as_str()
        };
        let answerable = row.state == "pending"
            && !hidden
            && self.answer_refusal(connection, caller, row)?.is_none();
        let settled = !hidden && row.settled(now);
        let answer = row.answer.as_ref().filter(|_| !redacted && !hidden).map(
            |(input, by, via, at, post)| AskAnswerView {
                choice: input.choice.clone(),
                text: input.text.clone(),
                by: SenderView::from(by),
                via: via.clone(),
                at: at.clone(),
                retract_until: row.window_ends.clone().unwrap_or_default(),
                post: post.clone(),
            },
        );
        let to = display_address(connection, &row.spec.to);
        let labels = thread_labels(connection, &row.thread)?;
        Ok(AskView {
            id: row.id.clone(),
            thread: row.thread.clone(),
            thread_project: labels.project,
            thread_type: labels.thread_type,
            audience: labels.audience,
            starter: labels.starter,
            thread_title: if redacted {
                format!("A permission ask to {to}")
            } else {
                row.thread_title.clone()
            },
            position: row.seq,
            state_position: row.state_seq,
            asker: SenderView::from(&row.asker),
            title: if redacted {
                format!("A permission ask to {to}, {state}")
            } else {
                row.spec.title.clone()
            },
            body: (!redacted).then(|| row.body.clone()),
            choices: row.spec.choices.clone(),
            buttons: row.spec.kind.buttons(&row.spec.choices),
            text: matches!(
                row.spec.kind,
                AskType::Decision | AskType::Question | AskType::Review
            ),
            scope: row.spec.scope.clone().filter(|_| !redacted),
            deadline: row.spec.deadline.clone(),
            urgency: row.urgency,
            notify: row
                .spec
                .notify
                .as_deref()
                .map(|notify| display_address(connection, notify)),
            origin: row.spec.origin,
            state: state.to_string(),
            settled,
            created_at: row.created_at.clone(),
            settled_at: settled.then(|| row.settled_at.clone()).flatten(),
            answer,
            // Reasons may name what was asked ("Deny for git push").
            reason: row.reason.clone().filter(|_| !redacted),
            outcome: row
                .outcome
                .clone()
                .filter(|_| !hidden)
                .map(|outcome| AskOutcomeView {
                    reason: outcome.reason.filter(|_| !redacted),
                    ..outcome
                }),
            forwarded_from: row
                .forwarded_from
                .iter()
                .map(|address| display_address(connection, address))
                .collect(),
            redacted,
            answerable,
            mine,
            to,
            kind: row.spec.kind,
        })
    }

    /// Whether `row`'s answer is inside its retract window and `caller` is
    /// not who gave it.
    pub(crate) fn answer_hidden(caller: &HubCaller, row: &AskRow, now: jiff::Timestamp) -> bool {
        row.window_open(now).is_some()
            && !row.answer.as_ref().is_some_and(|(_, by, ..)| {
                same_actor(
                    serde_json::to_string(by).ok().as_deref(),
                    Some(&caller.sender()),
                )
            })
    }

    /// Answers an ask (§4.1): a choice for buttons, a text where the type
    /// takes one. The answer is a post in the ask's thread by the caller,
    /// written with its `ask.answered`; of two concurrent answers the first
    /// in the stream wins and the other is refused with what was recorded.
    pub fn answer_ask(
        &self,
        caller: &HubCaller,
        id: &str,
        input: &AnswerInput,
        now: jiff::Timestamp,
    ) -> Result<AskOutcome, HubError> {
        let connection = self.connection(now)?;
        let row = self.visible_ask(&connection, caller, id)?;
        if row.state != "pending" {
            return Err(HubError::Conflict(self.settled_message(
                &connection,
                caller,
                &row,
                now,
            )?));
        }
        if let Some(refusal) = self.answer_refusal(&connection, caller, &row)? {
            return Err(HubError::PermissionDenied(refusal));
        }
        let answer = normalize_answer(&row, input)?;
        let body = answer_body(&answer);
        drop(connection);
        self.write_answer(caller, &row, answer, body, None, now)
    }

    /// Writes an answer and its post; `reply` is the person's own post when
    /// a reply answers a question (§4.4).
    fn write_answer(
        &self,
        caller: &HubCaller,
        row: &AskRow,
        answer: AnswerInput,
        body: String,
        reply: Option<&PostRequest>,
        now: jiff::Timestamp,
    ) -> Result<AskOutcome, HubError> {
        let mut transition = HubRecord::new(TYPE_ASK_ANSWERED, Some(row.thread.clone()), &(), now)?;
        let request = reply.cloned().unwrap_or_else(|| PostRequest {
            thread: Some(row.thread.clone()),
            reply_to: Some(row.id.clone()),
            body,
            // Only a tapped choice keeps a resolved thread resolved (§4.4,
            // Eric 2026-12-20); a typed answer reopens it like a reply.
            composed: answer.choice.is_some(),
            ..PostRequest::default()
        });
        let mut request = request;
        request.ask_answer = Some(AskAnswerRef {
            ask: row.id.clone(),
            choice: answer.choice.clone(),
            text: answer.text.clone(),
            transition: transition.id.clone(),
        });
        let (mut records, post_id) = match self.prepare_post(caller, &request, now)? {
            super::PreparedPost::Replay(outcome) => {
                let connection = self.connection(now)?;
                let row = ask_by_id(&connection, &row.id)?.unwrap_or_else(|| row.clone());
                return Ok(AskOutcome {
                    ask: self.ask_view(&connection, caller, &row, now)?,
                    post: Some(outcome.post),
                    replayed: true,
                    hints: Vec::new(),
                });
            }
            super::PreparedPost::New {
                records, post_id, ..
            } => (records, post_id),
        };
        let mut data = AskTransitionData::new(&row.id, "pending");
        data.by = Some(caller.sender());
        data.choice = answer.choice;
        data.text = answer.text;
        data.via = Some(via_of(caller));
        data.post = Some(post_id.clone());
        transition.data =
            serde_json::to_value(&data).map_err(|error| HubError::Internal(error.to_string()))?;
        let at = records
            .iter()
            .position(|record| record.id == post_id)
            .unwrap_or(records.len());
        records.insert(at, transition.clone());
        self.append(&records, now)?;
        let connection = self.connection(now)?;
        let current = ask_by_id(&connection, &row.id)?
            .ok_or_else(|| HubError::Internal("the ask is gone".to_string()))?;
        if !transition_applied(&connection, &transition.id)? {
            return Err(HubError::Conflict(self.settled_message(
                &connection,
                caller,
                &current,
                now,
            )?));
        }
        let post = super::post_by_id(&connection, &post_id)?;
        let mut posts = vec![PostView::from(post)];
        self.present(&connection, caller, &mut posts, now)?;
        Ok(AskOutcome {
            ask: self.ask_view(&connection, caller, &current, now)?,
            post: posts.pop(),
            replayed: false,
            hints: Vec::new(),
        })
    }

    /// What a settled or answered ask recorded, for a refused answer:
    /// "Already answered: Allow, by you in the web app".
    fn settled_message(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        row: &AskRow,
        now: jiff::Timestamp,
    ) -> Result<String, HubError> {
        let view = self.ask_view(connection, caller, row, now)?;
        Ok(match (view.state.as_str(), &view.answer) {
            ("answered", Some(answer)) => {
                let what = answer
                    .choice
                    .clone()
                    .or_else(|| answer.text.clone())
                    .unwrap_or_default();
                let you = match (&caller.human, &answer.by.human) {
                    (Some(me), Some(them)) => me == them,
                    (None, None) => answer.by.grant == caller.grant_name,
                    _ => false,
                };
                let who = if you {
                    "you".to_string()
                } else {
                    answer.by.display.clone()
                };
                let surface = match answer.via.as_deref() {
                    Some("web") => " in the web app".to_string(),
                    Some("telegram") => " in Telegram".to_string(),
                    Some("cli") => " in the terminal".to_string(),
                    Some(other) => format!(" via {other}"),
                    None => String::new(),
                };
                format!("Already answered: {what}, by {who}{surface}")
            }
            ("answered", None) => "Already answered.".to_string(),
            ("pending", _) if row.state == "answered" => {
                "This ask was just answered and may still be taken back; look again in a few seconds."
                    .to_string()
            }
            ("expired", _) => "This ask expired.".to_string(),
            ("withdrawn", _) => format!(
                "This ask was withdrawn{}.",
                view.reason
                    .as_deref()
                    .map_or_else(String::new, |reason| format!(": {reason}"))
            ),
            (state, _) => format!("This ask is {state}."),
        })
    }

    /// Takes an answer back within 5 seconds (§4.1 rule 3): only the person
    /// or agent who answered, and the ask returns to the state it left.
    pub fn retract_answer(
        &self,
        caller: &HubCaller,
        id: &str,
        now: jiff::Timestamp,
    ) -> Result<AskView, HubError> {
        let connection = self.connection(now)?;
        let row = self.visible_ask(&connection, caller, id)?;
        let Some((_, by, ..)) = &row.answer else {
            return Err(HubError::Conflict(
                "this ask has no answer to take back".to_string(),
            ));
        };
        if !same_actor(
            serde_json::to_string(by).ok().as_deref(),
            Some(&caller.sender()),
        ) {
            return Err(HubError::PermissionDenied(
                "only who answered may take the answer back".to_string(),
            ));
        }
        if row.window_open(now).is_none() {
            return Err(HubError::Conflict(
                "the answer can no longer be taken back (5 seconds have passed)".to_string(),
            ));
        }
        if row.spec.kind == AskType::Permission && !approving_surface(&caller.sender()) {
            return Err(HubError::PermissionDenied(
                "a permission ask's answer is taken back in the web app, Telegram or Home Assistant, never through the CLI or email"
                    .to_string(),
            ));
        }
        drop(connection);
        let mut data = AskTransitionData::new(&row.id, "answered");
        data.by = Some(caller.sender());
        let record = HubRecord::new(TYPE_ASK_RETRACTED, Some(row.thread.clone()), &data, now)?;
        self.append(std::slice::from_ref(&record), now)?;
        let connection = self.connection(now)?;
        if !transition_applied(&connection, &record.id)? {
            return Err(HubError::Conflict(
                "the answer can no longer be taken back".to_string(),
            ));
        }
        let row = ask_by_id(&connection, id)?
            .ok_or_else(|| HubError::Internal("the ask is gone".to_string()))?;
        self.ask_view(&connection, caller, &row, now)
    }

    /// Withdraws the caller's own pending ask; for an answered one, records
    /// that its answer was not acted on (§4.1 rule 6).
    pub fn withdraw_ask(
        &self,
        caller: &HubCaller,
        id: &str,
        reason: Option<&str>,
        now: jiff::Timestamp,
    ) -> Result<AskView, HubError> {
        let connection = self.connection(now)?;
        let row = self.visible_ask(&connection, caller, id)?;
        Self::require_asker(&connection, caller, &row)?;
        Self::refuse_in_window(&row, now)?;
        let reason = reason
            .map(sanitize_title)
            .filter(|reason| !reason.is_empty())
            .map(|reason| reason.chars().take(200).collect::<String>());
        let (kind, mut data) = match row.state.as_str() {
            "pending" => (
                TYPE_ASK_WITHDRAWN,
                AskTransitionData::new(&row.id, "pending"),
            ),
            "answered" if row.outcome.is_none() => {
                let mut data = AskTransitionData::new(&row.id, "answered");
                data.outcome = Some("not_applied".to_string());
                (TYPE_ASK_OUTCOME, data)
            }
            _ => {
                return Err(HubError::Conflict(self.settled_message(
                    &connection,
                    caller,
                    &row,
                    now,
                )?))
            }
        };
        drop(connection);
        data.by = Some(caller.sender());
        data.reason = reason;
        let record = HubRecord::new(kind, Some(row.thread.clone()), &data, now)?;
        self.append(std::slice::from_ref(&record), now)?;
        self.transition_result(caller, &record, id, now)
    }

    /// Records what the asker did with an answer: `applied`, `not_applied`
    /// or `failed` (§4.1 rule 6, §4.2).
    pub fn record_outcome(
        &self,
        caller: &HubCaller,
        id: &str,
        outcome: &str,
        reason: Option<&str>,
        now: jiff::Timestamp,
    ) -> Result<AskView, HubError> {
        if !matches!(outcome, "applied" | "not_applied" | "failed") {
            return Err(HubError::argument(
                "outcome",
                "use applied, not_applied or failed",
            ));
        }
        let connection = self.connection(now)?;
        let row = self.visible_ask(&connection, caller, id)?;
        Self::require_asker(&connection, caller, &row)?;
        Self::refuse_in_window(&row, now)?;
        if row.state != "answered" {
            return Err(HubError::Conflict(format!(
                "only an answered ask has an outcome; this one is {}",
                row.state
            )));
        }
        if let Some(recorded) = &row.outcome {
            return Err(HubError::Conflict(format!(
                "its outcome is already recorded: {}",
                recorded.outcome
            )));
        }
        drop(connection);
        let mut data = AskTransitionData::new(&row.id, "answered");
        data.by = Some(caller.sender());
        data.outcome = Some(outcome.to_string());
        data.reason = reason
            .map(sanitize_title)
            .filter(|reason| !reason.is_empty())
            .map(|reason| reason.chars().take(200).collect());
        let record = HubRecord::new(TYPE_ASK_OUTCOME, Some(row.thread.clone()), &data, now)?;
        self.append(std::slice::from_ref(&record), now)?;
        self.transition_result(caller, &record, id, now)
    }

    /// Forwards a pending ask to another address the caller may post to
    /// (§4.1 rule 10), keeping its id, deadline and `notify`. The forward is
    /// also a post in the ask's thread, which brings the new addressee in.
    pub fn forward_ask(
        &self,
        caller: &HubCaller,
        id: &str,
        to: &Address,
        now: jiff::Timestamp,
    ) -> Result<AskOutcome, HubError> {
        let connection = self.connection(now)?;
        let row = self.visible_ask(&connection, caller, id)?;
        if row.state != "pending" {
            return Err(HubError::Conflict(self.settled_message(
                &connection,
                caller,
                &row,
                now,
            )?));
        }
        let addressee = self
            .answer_addresses(&connection, caller)?
            .contains(&row.spec.to);
        if !addressee {
            return Err(HubError::PermissionDenied(format!(
                "only its addressee ({}) forwards an ask",
                display_address(&connection, &row.spec.to)
            )));
        }
        // Whoever forwards a permission ask picks who approves it: like
        // answering, only its person through an approving surface.
        if row.spec.kind == AskType::Permission && !approving_surface(&caller.sender()) {
            return Err(HubError::PermissionDenied(
                "permission asks are forwarded in the web app, Telegram or Home Assistant, never through the CLI or email"
                    .to_string(),
            ));
        }
        let new_to = self.ask_address(&connection, caller, to, row.spec.kind)?;
        if new_to == row.spec.to {
            return Err(HubError::argument("to", "the ask is already for them"));
        }
        if row.forwarded_from.contains(&new_to) {
            return Err(HubError::argument(
                "to",
                "the ask was forwarded from them already; an ask is never forwarded back",
            ));
        }
        let asker = sender_principal(&connection, &row.asker)?;
        if address_principal(&connection, &new_to)? == asker {
            return Err(HubError::argument(
                "to",
                "the ask came from them; an asker never answers its own ask",
            ));
        }
        // The asker's cap carries over to the new addressee (§4.1 rule 10).
        if row.asker.human.is_none() {
            self.check_cap(&connection, &new_to, &asker, now)?;
        }
        let mut data = AskTransitionData::new(&row.id, "pending");
        data.by = Some(caller.sender());
        data.to = Some(new_to.clone());
        let transition = HubRecord::new(TYPE_ASK_FORWARDED, Some(row.thread.clone()), &data, now)?;
        let to_display = display_address(&connection, &new_to);
        drop(connection);
        let request = PostRequest {
            thread: Some(row.thread.clone()),
            reply_to: Some(row.id.clone()),
            body: if row.spec.kind == AskType::Permission {
                format!("Forwarded a permission ask to {to_display}")
            } else {
                format!("Forwarded “{}” to {to_display}", row.spec.title)
            },
            extra_participants: vec![new_to],
            ..PostRequest::default()
        };
        let (mut records, post_id) = match self.prepare_post(caller, &request, now)? {
            super::PreparedPost::New {
                records, post_id, ..
            } => (records, post_id),
            super::PreparedPost::Replay(_) => {
                return Err(HubError::Internal(
                    "a forward is never replayed".to_string(),
                ))
            }
        };
        records.insert(0, transition.clone());
        self.append(&records, now)?;
        let connection = self.connection(now)?;
        if !transition_applied(&connection, &transition.id)? {
            let current = ask_by_id(&connection, id)?.unwrap_or(row);
            return Err(HubError::Conflict(self.settled_message(
                &connection,
                caller,
                &current,
                now,
            )?));
        }
        let current = ask_by_id(&connection, id)?
            .ok_or_else(|| HubError::Internal("the ask is gone".to_string()))?;
        let post = super::post_by_id(&connection, &post_id)
            .ok()
            .map(PostView::from);
        Ok(AskOutcome {
            ask: self.ask_view(&connection, caller, &current, now)?,
            post,
            replayed: false,
            hints: Vec::new(),
        })
    }

    /// Refuses the asker's withdrawal or outcome while an answer may still
    /// be taken back: they must not act on, or learn, an answer before then.
    fn refuse_in_window(row: &AskRow, now: jiff::Timestamp) -> Result<(), HubError> {
        if row.window_open(now).is_some() {
            return Err(HubError::Conflict(
                "this ask was just answered and the answer may still be taken back; try again in a few seconds"
                    .to_string(),
            ));
        }
        Ok(())
    }

    fn require_asker(
        connection: &Connection,
        caller: &HubCaller,
        row: &AskRow,
    ) -> Result<(), HubError> {
        if sender_principal(connection, &row.asker)? == caller_principal(connection, caller)? {
            Ok(())
        } else {
            Err(HubError::PermissionDenied(
                "only the asker may do that".to_string(),
            ))
        }
    }

    fn transition_result(
        &self,
        caller: &HubCaller,
        record: &HubRecord,
        id: &str,
        now: jiff::Timestamp,
    ) -> Result<AskView, HubError> {
        let connection = self.connection(now)?;
        let row = ask_by_id(&connection, id)?
            .ok_or_else(|| HubError::Internal("the ask is gone".to_string()))?;
        if !transition_applied(&connection, &record.id)? {
            return Err(HubError::Conflict(self.settled_message(
                &connection,
                caller,
                &row,
                now,
            )?));
        }
        self.ask_view(&connection, caller, &row, now)
    }

    /// Attaches the ask each post carries or answers, hides what a
    /// permission ask keeps from readers who are neither its asker, its
    /// addressee nor an operator (§3.2; nobody, with `open_reading`), and drops an answer inside its
    /// retract window for everyone but who gave it (§4.1 rule 3).
    pub(crate) fn present(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        posts: &mut Vec<PostView>,
        now: jiff::Timestamp,
    ) -> Result<(), HubError> {
        let mut hidden = BTreeSet::new();
        for post in posts.iter_mut() {
            let id = post
                .ask_answer
                .as_ref()
                .map_or_else(|| post.id.clone(), |answer| answer.ask.clone());
            let Some(row) = ask_by_id(connection, &id)? else {
                continue;
            };
            if let Some(answer) = &post.ask_answer {
                if row.answer_transition.as_deref() == Some(answer.transition.as_str())
                    && Self::answer_hidden(caller, &row, now)
                {
                    hidden.insert(post.id.clone());
                    continue;
                }
            }
            let view = self.ask_view(connection, caller, &row, now)?;
            if view.redacted {
                if post.ask_answer.is_some() {
                    post.body = "Answered a permission ask.".to_string();
                    if let Some(answer) = post.ask_answer.as_mut() {
                        answer.choice = None;
                        answer.text = None;
                    }
                } else {
                    post.body.clone_from(&view.title);
                }
                post.attachments.clear();
            }
            if post.ask_answer.is_none() {
                post.ask = Some(Box::new(view));
            }
        }
        posts.retain(|post| !hidden.contains(&post.id));
        Ok(())
    }

    /// [`Self::present`] for inbox items.
    pub(crate) fn present_items(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        items: &mut Vec<super::InboxItem>,
        now: jiff::Timestamp,
    ) -> Result<(), HubError> {
        let mut posts: Vec<PostView> = items.iter().map(|item| item.post.clone()).collect();
        self.present(connection, caller, &mut posts, now)?;
        let mut posts: std::collections::BTreeMap<String, PostView> = posts
            .into_iter()
            .map(|post| (post.id.clone(), post))
            .collect();
        items.retain_mut(|item| match posts.remove(&item.post.id) {
            Some(post) => {
                item.post = post;
                true
            }
            None => false,
        });
        Ok(())
    }

    /// A reply that answers an ask (§4.4): a post by an addressee in a thread
    /// with a pending question (or an ask made from `expects_reply`) answers
    /// the newest one, or the one it replies to. `None` for other posts.
    pub(crate) fn reply_answer(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        request: &PostRequest,
    ) -> Result<Option<AskRow>, HubError> {
        if request.ask.is_some() || request.ask_answer.is_some() || request.body.trim().is_empty() {
            return Ok(None);
        }
        let Some(thread) = &request.thread else {
            return Ok(None);
        };
        let mut statement = connection
            .prepare(
                "SELECT a.*, p.body AS post_body, t.title AS thread_title FROM asks a
                 LEFT JOIN posts p ON p.id = a.id
                 LEFT JOIN threads t ON t.id = a.thread
                 WHERE a.thread = ?1 AND a.state = 'pending' ORDER BY a.seq DESC",
            )
            .map_err(sql)?;
        let rows = statement
            .query_map([thread], ask_from_row)
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        for row in rows {
            if let Some(reply_to) = &request.reply_to {
                if *reply_to != row.id {
                    continue;
                }
            }
            let answers = row.spec.kind == AskType::Question || row.spec.compat;
            if answers
                && row.spec.kind != AskType::Permission
                && self.answer_refusal(connection, caller, &row)?.is_none()
            {
                return Ok(Some(row));
            }
        }
        Ok(None)
    }

    /// Posts `request`, which [`Self::reply_answer`] found to answer `row`.
    pub(crate) fn post_reply_answer(
        &self,
        caller: &HubCaller,
        row: &AskRow,
        request: &PostRequest,
        now: jiff::Timestamp,
    ) -> Result<PostOutcome, HubError> {
        let text = clean_text(&request.body)
            .chars()
            .take(MAX_ANSWER_TEXT)
            .collect::<String>();
        let answer = if row.spec.kind == AskType::Decision {
            normalize_answer(
                row,
                &AnswerInput {
                    choice: None,
                    text: Some(text),
                },
            )?
        } else {
            AnswerInput {
                choice: None,
                text: Some(text),
            }
        };
        let mut reply = request.clone();
        if reply.reply_to.is_none() {
            reply.reply_to = Some(row.id.clone());
        }
        let outcome = self.write_answer(caller, row, answer, String::new(), Some(&reply), now)?;
        let post = outcome
            .post
            .ok_or_else(|| HubError::Internal("an answer without its post".to_string()))?;
        let connection = self.connection(now)?;
        let thread = self.shown_thread(&connection, caller, &post.thread, now)?;
        Ok(PostOutcome {
            post,
            thread,
            replayed: outcome.replayed,
            not_before: None,
            hints: Vec::new(),
        })
    }

    /// Settled asks for the caller after `position`: their own, and those
    /// that notify them, once their answers can no longer be taken back.
    pub(crate) fn settled_asks(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        position: u64,
        delivery: bool,
        now: jiff::Timestamp,
    ) -> Result<Vec<AskView>, HubError> {
        let principal = caller_principal(connection, caller)?;
        let mut addresses = self.inbox_addresses(caller);
        if caller.human.is_none() {
            for key in principal_keys(connection, &principal)? {
                addresses.push(format!("grant:{key}"));
            }
        }
        let marks = vec!["?"; addresses.len()].join(", ");
        let mut values: Vec<rusqlite::types::Value> = vec![
            rusqlite::types::Value::Integer(i64::try_from(position).unwrap_or(i64::MAX)),
            rusqlite::types::Value::Text(format_time(now)),
            rusqlite::types::Value::Text(principal),
            rusqlite::types::Value::Text(caller.session.clone().unwrap_or_default()),
        ];
        values.extend(addresses.into_iter().map(rusqlite::types::Value::Text));
        values.push(rusqlite::types::Value::Text(actor(&caller.sender())));
        values.push(rusqlite::types::Value::Integer(i64::from(delivery)));
        let mut statement = connection
            .prepare(&format!(
                "SELECT a.*, p.body AS post_body, t.title AS thread_title FROM asks a
                 LEFT JOIN posts p ON p.id = a.id
                 LEFT JOIN threads t ON t.id = a.thread
                 WHERE a.state_seq > ?
                   AND (a.state IN ('expired', 'withdrawn')
                        OR (a.state = 'answered' AND a.window_ends <= ?))
                   AND (({ASKER_PRINCIPAL} = ?
                         -- A channel ask is its session's: another session
                         -- of a shared grant must not take its verdict.
                         AND (a.origin <> 'channel' OR IFNULL(a.asker_session, '') = ?))
                        OR a.notify IN ({marks}))
                   -- A withdrawal does not come back to whoever made it;
                   -- delivery still tells a channel session, whose relay
                   -- waits on its prompt's ask.
                   AND NOT (a.state = 'withdrawn' AND IFNULL(a.settled_by, '') = ?
                            AND NOT (? AND a.origin = 'channel'))
                 ORDER BY a.state_seq"
            ))
            .map_err(sql)?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(values.iter()), ask_from_row)
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        rows.iter()
            .map(|row| self.ask_view(connection, caller, row, now))
            .collect()
    }

    /// What is due on the host (§4.1 rules 4, 7, 8; §4.2): expired
    /// deadlines, lapsed Allows and asks of revoked askers; with `host`
    /// (the hosting daemon, the single timer owner) also channel asks whose
    /// session ended; and the migration of open `expects_reply` posts.
    /// Record ids derive from the ask and the state they leave, so hosts
    /// racing write one record, and a record that did not apply (an expiry
    /// behind an answer later taken back) does not block the next.
    pub(crate) fn due_ask_records(
        connection: &Connection,
        now: jiff::Timestamp,
        host: bool,
        no_ask_types: &[String],
    ) -> Result<Vec<HubRecord>, HubError> {
        let mut records = Vec::new();
        let at = format_time(now);
        let lapsed_before = format_time(
            now.checked_sub(ALLOW_VALID_FOR)
                .map_err(|error| HubError::Internal(error.to_string()))?,
        );
        let resolving = resolving_sender_sql();
        // Only rows that may be due: SQL narrows, the checks below decide.
        let gone = asker_gone("a.asker_key");
        let mut statement = connection
            .prepare(&format!(
                "SELECT a.*, p.body AS post_body, t.title AS thread_title, ({gone}) AS revoked,
                        {resolving} AS resolving_sender
                 FROM asks a LEFT JOIN posts p ON p.id = a.id LEFT JOIN threads t ON t.id = a.thread
                 WHERE (a.state = 'pending'
                        AND (a.deadline <= ?1 OR (?3 AND a.origin = 'channel') OR ({gone})
                             OR {resolving} IS NOT NULL))
                    OR (a.state = 'answered' AND a.outcome IS NULL AND a.type = 'permission'
                        AND json_extract(a.answer_json, '$.choice') = 'Allow'
                        AND a.answer_at <= ?2)"
            ))
            .map_err(sql)?;
        let rows = statement
            .query_map(params![at, lapsed_before, host], |row| {
                Ok((
                    ask_from_row(row)?,
                    row.get::<_, Option<bool>>("revoked")?.unwrap_or(false),
                    row.get::<_, Option<String>>("resolving_sender")?,
                ))
            })
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        for (row, revoked, resolving_sender) in rows {
            if row.state == "answered" {
                records.extend(lapse_record(&row, now)?);
                continue;
            }
            // §4.1 rule 8: however the resolve came, and after a retract.
            if let Some(resolver) = resolving_sender {
                let resolver = serde_json::from_str(&resolver)
                    .map_err(|error| HubError::Internal(error.to_string()))?;
                records.push(resolve_withdrawal(&row, resolver, now)?);
                continue;
            }
            // A session's withdrawal also names the lease it outlived: one
            // that a racing renewal kept from applying is not repeated, and
            // the next, once the renewal runs out too, has an id of its own.
            let withdraw = if revoked && row.asker.human.is_none() {
                Some((
                    "asker revoked",
                    format!("{}.withdrawn.{}", row.id, row.state_seq),
                ))
            } else if host && row.spec.origin == AskOrigin::Channel {
                lease_ends(connection, &row)?
                    .filter(|ends| now >= *ends)
                    .map(|ends| {
                        (
                            "session ended",
                            format!(
                                "{}.withdrawn.{}.{}",
                                row.id,
                                row.state_seq,
                                ends.as_millisecond()
                            ),
                        )
                    })
            } else {
                None
            };
            if let Some((reason, id)) = withdraw {
                let mut data = AskTransitionData::new(&row.id, "pending");
                data.reason = Some(reason.to_string());
                let mut record =
                    HubRecord::new(TYPE_ASK_WITHDRAWN, Some(row.thread.clone()), &data, now)?;
                record.id = id;
                records.push(record);
                continue;
            }
            // A deadline inside a retract window waits for its end.
            let window = row
                .window_ends
                .as_deref()
                .and_then(|end| end.parse::<jiff::Timestamp>().ok());
            let due = match (row.deadline(), window) {
                (Some(deadline), Some(window)) => Some(deadline.max(window)),
                (deadline, _) => deadline,
            };
            if due.is_some_and(|due| now >= due) {
                let data = AskTransitionData::new(&row.id, "pending");
                let mut record =
                    HubRecord::new(TYPE_ASK_EXPIRED, Some(row.thread.clone()), &data, now)?;
                record.id = format!("{}.expired.{}", row.id, row.state_seq);
                records.push(record);
            }
        }
        records.extend(Self::migration_records(connection, now, no_ask_types)?);
        Ok(records)
    }

    /// The migration's `ask.attached` records (§9.2): an ask for each open
    /// `expects_reply` post to a person or role with no later post by
    /// anyone else, due 7 days after the migration. Ids derive from
    /// the post, so two devices migrating write one record each.
    fn migration_records(
        connection: &Connection,
        now: jiff::Timestamp,
        no_ask_types: &[String],
    ) -> Result<Vec<HubRecord>, HubError> {
        // Posts are looked at once: those after the last migration. Only
        // an older version writes `expects_reply` posts without asks, and
        // none writes once the stream asks for format 2.
        let after: u64 = super::index::meta(connection, "asks_migrated_seq")?
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        let horizon = format_time(
            now.checked_sub(MIGRATION_HORIZON)
                .map_err(|error| HubError::Internal(error.to_string()))?,
        );
        // Not a person's own post in a thread started for them: that would
        // be an ask to themselves, which nobody may answer. Not in a thread
        // whose type makes no asks (`[hub] no_ask_types`, hub-rethink §12.2):
        // the setting is read here and at post time, never by the fold.
        let skipped_types = serde_json::to_string(no_ask_types)
            .map_err(|error| HubError::Internal(error.to_string()))?;
        let mut statement = connection
            .prepare(
                "SELECT p.id, p.choices, t.title, t.started_for, p.thread FROM posts p
                 JOIN threads t ON t.id = p.thread
                 WHERE p.seq > ?1 AND p.expects_reply = 1
                   AND t.state = 'open'
                   AND p.time >= ?2
                   AND (t.started_for LIKE 'human:%' OR t.started_for LIKE '@%')
                   AND (p.sender_human IS NULL OR t.started_for <> 'human:' || p.sender_human)
                   AND NOT EXISTS (SELECT 1 FROM asks a WHERE a.id = p.id)
                   AND IFNULL(t.type, 'chat') NOT IN (SELECT value FROM json_each(?3))
                   AND NOT EXISTS (SELECT 1 FROM posts q WHERE q.thread = p.thread
                       AND q.seq > p.seq
                       AND (q.sender_key <> p.sender_key
                            OR IFNULL(q.sender_human, '') <> IFNULL(p.sender_human, '')))",
            )
            .map_err(sql)?;
        let rows = statement
            .query_map(params![after, horizon, skipped_types], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        let due = now
            .checked_add(DEFAULT_DEADLINE)
            .map_err(|error| HubError::Internal(error.to_string()))?;
        let mut records = Vec::new();
        for (post, choices, title, started_for) in rows {
            let to = match started_for.strip_prefix('@') {
                Some(role) => format!("role:{role}"),
                None => started_for,
            };
            let choices: Vec<String> = serde_json::from_str(&choices).unwrap_or_default();
            let kind = if choices.len() >= MIN_ASK_CHOICES {
                AskType::Decision
            } else {
                AskType::Question
            };
            let ask = AskSpec {
                to,
                kind,
                title: super::truncate_chars(&sanitize_title(&title), super::MAX_TITLE_CHARS),
                choices: if kind == AskType::Decision {
                    choices
                } else {
                    Vec::new()
                },
                scope: None,
                deadline: format_time(due),
                notify: None,
                origin: AskOrigin::Mcp,
                compat: true,
            };
            let mut record = HubRecord::new(
                record::TYPE_ASK_ATTACHED,
                None,
                &AskAttachedData {
                    post: post.clone(),
                    ask,
                },
                now,
            )?;
            record.id = format!("{post}.ask");
            records.push(record);
        }
        Ok(records)
    }

    /// The lease record a channel shim's feed read writes (§4.1 rule 7):
    /// only while its session has pending channel asks, and at most once a
    /// [`LEASE_RENEWAL`], so an idle shim adds nothing to the stream.
    pub(crate) fn lease_record(
        connection: &Connection,
        caller: &HubCaller,
        now: jiff::Timestamp,
    ) -> Result<Option<HubRecord>, HubError> {
        if caller.human.is_some() {
            return Ok(None);
        }
        let session = caller.session.clone().unwrap_or_default();
        let (pending, seen): (bool, Option<String>) = connection
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM asks WHERE asker_key = ?1
                            AND IFNULL(asker_session, '') = ?2 AND origin = 'channel'
                            AND state = 'pending'),
                        (SELECT seen_at FROM leases WHERE grant_key = ?1 AND session = ?2)",
                params![caller.grant_key, session],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(sql)?;
        if !pending {
            return Ok(None);
        }
        let fresh = seen
            .and_then(|seen| seen.parse::<jiff::Timestamp>().ok())
            .and_then(|seen| seen.checked_add(LEASE_RENEWAL).ok())
            .is_some_and(|renew| now < renew);
        if fresh {
            return Ok(None);
        }
        HubRecord::new(
            TYPE_ASK_LEASE,
            None,
            &AskLeaseData {
                by: caller.sender(),
            },
            now,
        )
        .map(Some)
    }
}

/// The surface an answer comes through.
fn via_of(caller: &HubCaller) -> String {
    match caller.grant_name.split_once('@') {
        Some((via @ ("web" | "telegram" | "cli" | "webhook" | "email" | "home_assistant"), _)) => {
            via.to_string()
        }
        _ => "mcp".to_string(),
    }
}

/// An answer checked against the ask's vocabulary (§4): buttons by label
/// (case ignored), and text where the type takes it. A decision's text is
/// recorded as "other: <text>".
fn normalize_answer(row: &AskRow, input: &AnswerInput) -> Result<AnswerInput, HubError> {
    let text = input
        .text
        .as_deref()
        .map(clean_text)
        .filter(|text| !text.is_empty());
    if text
        .as_ref()
        .is_some_and(|text| text.chars().count() > MAX_ANSWER_TEXT)
    {
        return Err(HubError::argument(
            "text",
            format!("an answer has at most {MAX_ANSWER_TEXT} characters"),
        ));
    }
    let buttons = row.spec.kind.buttons(&row.spec.choices);
    let choice = match input.choice.as_deref().map(str::trim) {
        Some(choice) if !choice.is_empty() => Some(
            buttons
                .iter()
                .find(|label| label.to_lowercase() == choice.to_lowercase())
                .cloned()
                .ok_or_else(|| {
                    HubError::argument(
                        "choice",
                        if buttons.is_empty() {
                            "this ask is answered with text".to_string()
                        } else {
                            format!("answer with one of: {}", buttons.join(", "))
                        },
                    )
                })?,
        ),
        _ => None,
    };
    match row.spec.kind {
        AskType::Permission | AskType::Ack => {
            if text.is_some() {
                return Err(HubError::argument(
                    "text",
                    format!("a {} ask takes no text", row.spec.kind.as_str()),
                ));
            }
            choice
                .map(|choice| AnswerInput {
                    choice: Some(choice),
                    text: None,
                })
                .ok_or_else(|| {
                    HubError::argument("choice", format!("answer with {}", buttons.join(" or ")))
                })
        }
        AskType::Decision => match (choice, text) {
            (Some(choice), None) => Ok(AnswerInput {
                choice: Some(choice),
                text: None,
            }),
            (None, Some(text)) => Ok(AnswerInput {
                choice: None,
                text: Some(format!("other: {text}")),
            }),
            (Some(_), Some(_)) => Err(HubError::argument(
                "text",
                "answer with a choice or with text, not both",
            )),
            (None, None) => Err(HubError::argument(
                "choice",
                format!("answer with one of: {}, or a text", buttons.join(", ")),
            )),
        },
        AskType::Question => match (choice, text) {
            (_, Some(text)) => Ok(AnswerInput {
                choice: None,
                text: Some(text),
            }),
            _ => Err(HubError::argument(
                "text",
                "a question is answered with text",
            )),
        },
        AskType::Review => choice
            .map(|choice| AnswerInput {
                choice: Some(choice),
                text: text.clone(),
            })
            .ok_or_else(|| {
                HubError::argument("choice", "answer with Approve or Changes requested")
            }),
    }
}

/// The body of an answer's post: `Answered “Allow”`, `Answered: <text>`.
fn answer_body(answer: &AnswerInput) -> String {
    match (&answer.choice, &answer.text) {
        (Some(choice), Some(text)) => format!("Answered “{choice}”: {text}"),
        (Some(choice), None) => format!("Answered “{choice}”"),
        (None, Some(text)) => format!("Answered: {text}"),
        (None, None) => "Answered".to_string(),
    }
}
