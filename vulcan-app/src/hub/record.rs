//! Hub records: `CloudEvents` 1.0 structured JSON, one per state change.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use ulid::Ulid;

use super::address::Address;
use super::HubError;

/// The `CloudEvents` type prefix of hub records.
pub const HUB_TYPE_PREFIX: &str = "dev.tionis.vulcan.hub.";
pub const TYPE_POST_CREATED: &str = "dev.tionis.vulcan.hub.post.created.v1";
pub const TYPE_POSITION_SET: &str = "dev.tionis.vulcan.hub.position.set.v1";
/// A reader's position in one thread: its posts up to it are read, whatever
/// the reader's stream position (opening a thread in the web app).
pub const TYPE_THREAD_READ: &str = "dev.tionis.vulcan.hub.thread.read.v1";
pub const TYPE_GRANT_NAMED: &str = "dev.tionis.vulcan.hub.grant.named.v1";
pub const TYPE_GRANT_REVOKED: &str = "dev.tionis.vulcan.hub.grant.revoked.v1";
pub const TYPE_SUBSCRIPTION_SET: &str = "dev.tionis.vulcan.hub.subscription.set.v1";
pub const TYPE_SUBSCRIPTION_REMOVED: &str = "dev.tionis.vulcan.hub.subscription.removed.v1";
pub const TYPE_WIKI_CHANGED: &str = "dev.tionis.vulcan.hub.wiki.changed.v1";
/// A calendar or contact source changed (`docs/specs/calendars-and-contacts.md`,
/// Change events): its name, generation and counts, never item content.
/// Readers before it skip it.
pub const TYPE_SOURCE_CHANGED: &str = "dev.tionis.vulcan.hub.source.changed.v1";
pub const TYPE_WEBHOOK_SET: &str = "dev.tionis.vulcan.hub.webhook.set.v1";
pub const TYPE_WEBHOOK_REMOVED: &str = "dev.tionis.vulcan.hub.webhook.removed.v1";
pub const TYPE_POST_SCHEDULED: &str = "dev.tionis.vulcan.hub.post.scheduled.v1";
pub const TYPE_POST_CANCELLED: &str = "dev.tionis.vulcan.hub.post.cancelled.v1";
/// The first record of every stream, so that position 0, the read position
/// of a reader that has read nothing, is never a post or a change.
pub const TYPE_STREAM_STARTED: &str = "dev.tionis.vulcan.hub.stream.started.v1";
/// The stream's format: the oldest reader that may serve it
/// (`docs/specs/hub-attention.md` §9.1).
pub const TYPE_HUB_FORMAT: &str = "dev.tionis.vulcan.hub.format.v1";
/// A grant bound to another principal by an operator
/// (`docs/specs/hub-attention.md` §3.1).
pub const TYPE_PRINCIPAL_BOUND: &str = "dev.tionis.vulcan.hub.principal.bound.v1";
pub const TYPE_PRINCIPAL_UNBOUND: &str = "dev.tionis.vulcan.hub.principal.unbound.v1";
/// Ask transitions (`docs/specs/hub-attention.md` §4.1). Each names the state
/// it leaves; the fold applies it only when the ask is in that state.
pub const TYPE_ASK_ANSWERED: &str = "dev.tionis.vulcan.hub.ask.answered.v1";
pub const TYPE_ASK_RETRACTED: &str = "dev.tionis.vulcan.hub.ask.retracted.v1";
pub const TYPE_ASK_WITHDRAWN: &str = "dev.tionis.vulcan.hub.ask.withdrawn.v1";
pub const TYPE_ASK_EXPIRED: &str = "dev.tionis.vulcan.hub.ask.expired.v1";
pub const TYPE_ASK_FORWARDED: &str = "dev.tionis.vulcan.hub.ask.forwarded.v1";
pub const TYPE_ASK_OUTCOME: &str = "dev.tionis.vulcan.hub.ask.outcome.v1";
/// The migration's ask for a post written before asks (§9.2).
pub const TYPE_ASK_ATTACHED: &str = "dev.tionis.vulcan.hub.ask.attached.v1";
/// A channel shim's lease on its pending asks (§4.1 rule 7).
pub const TYPE_ASK_LEASE: &str = "dev.tionis.vulcan.hub.ask.lease.v1";
/// A thread's task reference set or cleared after it started (§6.2).
/// Readers before task references skip it and show the thread without one.
pub const TYPE_THREAD_TASK_SET: &str = "dev.tionis.vulcan.hub.thread.task_set.v1";
/// A thread's metadata (project, type, title, archived, pinned) changed
/// (`docs/specs/hub-rethink.md` §4.1). Readers before it skip it and show
/// the thread as it started.
pub const TYPE_THREAD_META_SET: &str = "dev.tionis.vulcan.hub.thread.meta_set.v1";
/// A one-time migration ran (§9.2): the first such record of a name marks
/// the stream position the migration covers, so it never reaches threads
/// started later, also after an index rebuild. Readers before it skip it.
pub const TYPE_HUB_MIGRATION: &str = "dev.tionis.vulcan.hub.migration.v1";
/// The hub stream format this version writes and reads. A stream whose
/// `hub.format` record names a higher `min_reader` is refused, not served
/// with records skipped.
pub const HUB_FORMAT: u32 = 2;
/// The format a stream must announce as its `min_reader` before asks or
/// principal bindings are written to it: a reader of format 1 would show
/// asks as plain posts and skip their transitions.
pub const ASKS_FORMAT: u32 = 2;

/// One stored record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HubRecord {
    pub specversion: String,
    /// A ULID the writer makes before the first append attempt; readers
    /// drop records whose id they have seen, so retried appends are harmless.
    pub id: String,
    pub source: String,
    #[serde(rename = "type")]
    pub kind: String,
    /// RFC 3339 UTC.
    pub time: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(default = "json_content_type")]
    pub datacontenttype: String,
    pub data: Value,
}

fn json_content_type() -> String {
    "application/json".to_string()
}

impl HubRecord {
    pub fn new(
        kind: &str,
        subject: Option<String>,
        data: &impl Serialize,
        now: jiff::Timestamp,
    ) -> Result<Self, HubError> {
        Ok(Self {
            specversion: "1.0".to_string(),
            id: Ulid::new().to_string(),
            source: "vulcan:hub".to_string(),
            kind: kind.to_string(),
            time: format_time(now),
            subject,
            datacontenttype: json_content_type(),
            data: serde_json::to_value(data)
                .map_err(|error| HubError::Internal(error.to_string()))?,
        })
    }

    /// The record's time, or `None` when it is not RFC 3339.
    #[must_use]
    pub fn timestamp(&self) -> Option<jiff::Timestamp> {
        self.time.parse().ok()
    }

    /// The typed payload of a known record type; `None` for types this
    /// version does not know, which readers skip.
    pub fn event(&self) -> Result<Option<HubEvent>, HubError> {
        let parse = |what: &str| {
            HubError::Store(format!("record {} has a malformed {what} payload", self.id))
        };
        Ok(Some(match self.kind.as_str() {
            TYPE_POST_CREATED => HubEvent::PostCreated(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("post"))?,
            ),
            TYPE_POSITION_SET => HubEvent::PositionSet(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("position"))?,
            ),
            TYPE_THREAD_READ => HubEvent::ThreadRead(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("thread read"))?,
            ),
            TYPE_GRANT_NAMED => HubEvent::GrantNamed(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("grant"))?,
            ),
            TYPE_GRANT_REVOKED => HubEvent::GrantRevoked(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("grant"))?,
            ),
            TYPE_SUBSCRIPTION_SET => HubEvent::SubscriptionSet(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("subscription"))?,
            ),
            TYPE_SUBSCRIPTION_REMOVED => HubEvent::SubscriptionRemoved(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("subscription"))?,
            ),
            TYPE_WIKI_CHANGED => HubEvent::WikiChanged(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("wiki change"))?,
            ),
            TYPE_SOURCE_CHANGED => HubEvent::SourceChanged(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("source change"))?,
            ),
            TYPE_WEBHOOK_SET => HubEvent::WebhookSet(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("webhook"))?,
            ),
            TYPE_WEBHOOK_REMOVED => HubEvent::WebhookRemoved(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("webhook"))?,
            ),
            TYPE_POST_SCHEDULED => HubEvent::PostScheduled(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("scheduled post"))?,
            ),
            TYPE_POST_CANCELLED => HubEvent::PostCancelled(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("cancelled post"))?,
            ),
            TYPE_HUB_FORMAT => HubEvent::Format(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("format"))?,
            ),
            TYPE_PRINCIPAL_BOUND => HubEvent::PrincipalBound(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("principal"))?,
            ),
            TYPE_PRINCIPAL_UNBOUND => HubEvent::PrincipalUnbound(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("principal"))?,
            ),
            TYPE_ASK_ANSWERED | TYPE_ASK_RETRACTED | TYPE_ASK_WITHDRAWN | TYPE_ASK_EXPIRED
            | TYPE_ASK_FORWARDED | TYPE_ASK_OUTCOME => HubEvent::AskTransition(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("ask transition"))?,
            ),
            TYPE_ASK_ATTACHED => HubEvent::AskAttached(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("attached ask"))?,
            ),
            TYPE_ASK_LEASE => HubEvent::AskLease(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("ask lease"))?,
            ),
            TYPE_THREAD_TASK_SET => HubEvent::ThreadTaskSet(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("thread task"))?,
            ),
            TYPE_THREAD_META_SET => HubEvent::ThreadMetaSet(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("thread meta"))?,
            ),
            TYPE_HUB_MIGRATION => HubEvent::Migration(
                serde_json::from_value(self.data.clone()).map_err(|_| parse("migration"))?,
            ),
            _ => return Ok(None),
        }))
    }
}

#[must_use]
pub fn format_time(time: jiff::Timestamp) -> String {
    time.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)] // short-lived: decoded, folded, dropped
pub enum HubEvent {
    PostCreated(PostData),
    PositionSet(PositionData),
    ThreadRead(ThreadReadData),
    GrantNamed(GrantNamedData),
    GrantRevoked(GrantRevokedData),
    SubscriptionSet(SubscriptionData),
    SubscriptionRemoved(SubscriptionRemovedData),
    WikiChanged(WikiChangedData),
    SourceChanged(SourceChangedData),
    WebhookSet(WebhookData),
    WebhookRemoved(WebhookRemovedData),
    PostScheduled(ScheduledPostData),
    PostCancelled(CancelledPostData),
    Format(HubFormatData),
    PrincipalBound(PrincipalBoundData),
    PrincipalUnbound(PrincipalUnboundData),
    AskTransition(super::asks::AskTransitionData),
    AskAttached(super::asks::AskAttachedData),
    AskLease(super::asks::AskLeaseData),
    ThreadTaskSet(super::tasks::ThreadTaskSetData),
    ThreadMetaSet(super::meta::ThreadMetaSetData),
    Migration(HubMigrationData),
}

/// Data of a [`TYPE_HUB_MIGRATION`] record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubMigrationData {
    /// Which migration: `thread_tasks` (threads titled `Task <slug>`).
    pub migration: String,
}

/// Whether a record needs readers of [`ASKS_FORMAT`]: asks, their
/// transitions and answers, and principal bindings.
#[must_use]
pub fn needs_asks_format(record: &HubRecord) -> bool {
    record.kind.starts_with("dev.tionis.vulcan.hub.ask.")
        || record.kind.starts_with("dev.tionis.vulcan.hub.principal.")
        || (record.kind == TYPE_POST_CREATED
            && (record.data.get("ask").is_some() || record.data.get("ask_answer").is_some()))
}

/// Data of a [`TYPE_PRINCIPAL_BOUND`] record: from now on the grant acts as
/// `principal` (`grant:<key>`, another grant's implicit principal) for asks,
/// visibility and ownership.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrincipalBoundData {
    pub grant_key: String,
    pub principal: String,
    /// Who bound it: always an operator on the device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// Data of a [`TYPE_PRINCIPAL_UNBOUND`] record: the grant is its own
/// implicit principal again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrincipalUnboundData {
    pub grant_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// Data of a [`TYPE_HUB_FORMAT`] record: the stream's format and the
/// oldest format a reader must understand to serve it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubFormatData {
    /// The format the writer wrote.
    pub format: u32,
    /// Readers of an older format must refuse the stream.
    pub min_reader: u32,
    /// The Vulcan version that wrote the record, for the refusal message.
    #[serde(default)]
    pub writer: String,
}

impl HubFormatData {
    /// The record this version writes, asking readers of at least
    /// `min_reader`: 1 until the stream holds asks, which need
    /// [`ASKS_FORMAT`].
    #[must_use]
    pub fn current(min_reader: u32) -> Self {
        Self {
            format: HUB_FORMAT,
            min_reader: min_reader.clamp(1, HUB_FORMAT),
            writer: env!("CARGO_PKG_VERSION").to_string(),
        }
    }
}

/// Data of a [`TYPE_STREAM_STARTED`] record. Readers skip it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamStartedData {}

/// Who sent a post, stamped by the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sender {
    /// The stable grant key: the grant's id, or the fixed name of a
    /// connection without OAuth (`stdio@host`).
    pub grant_key: String,
    /// The grant's name when the post was made.
    pub grant: String,
    /// The self-declared session label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// The human, when a person posted (through the CLI or an adapter).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human: Option<String>,
}

impl Sender {
    /// `gandalf-ec (claude-code@normandy)`, `eric via cli@normandy`.
    #[must_use]
    pub fn display(&self) -> String {
        match (&self.human, &self.session) {
            (Some(human), _) => format!("{human} via {}", self.grant),
            (None, Some(session)) => format!("{session} ({})", self.grant),
            (None, None) => self.grant.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    Low,
    #[default]
    Normal,
    High,
    Urgent,
}

impl Priority {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Normal => "normal",
            Self::High => "high",
            Self::Urgent => "urgent",
        }
    }
}

/// How a post starts a thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadStart {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    pub title: String,
    /// The address the thread was started for.
    pub to: Address,
    /// The slug of the task note the thread is about (§6.2). Readers before
    /// task references ignore it and show the thread without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// The fingerprint of the task note the starter could read when they
    /// named it ([`super::tasks::note_fingerprint`]), stamped by the hub
    /// (§6.2): `tasks log --post` carries note content to the thread only
    /// while the slug still names exactly that note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_note: Option<String>,
    /// The project the thread starts in (`docs/specs/hub-rethink.md` §4).
    /// Readers before thread metadata ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// The type the thread starts with; none is `chat`.
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub thread_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostData {
    pub thread: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<ThreadStart>,
    pub sender: Sender,
    pub kind: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub expects_reply: bool,
    #[serde(default)]
    pub priority: Priority,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// `Some(true)` resolves the thread, `Some(false)` reopens it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve: Option<bool>,
    /// Participant keys this post adds to the thread, resolved by the writer
    /// (`grant:<key>`, `session:<label>/<key>`, `human:<name>`,
    /// `role:<name>`), so a rebuild never depends on later renames.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub participants: Vec<String>,
    /// References such as `request:<id>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
    /// Files attached from the blob store.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<super::blobs::BlobDescriptor>,
    /// Answers a question offers as buttons (at most four).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    /// The choice this post answers with, when it is a tap on one
    /// (before asks; such posts still render).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<ChoiceAnswer>,
    /// The ask this post carries (`docs/specs/hub-attention.md` §4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<super::asks::AskSpec>,
    /// The answer this post records: written with the `ask.answered`
    /// record it names, and only shown when that record applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_answer: Option<super::asks::AskAnswerRef>,
    /// The hub composed this answer post from a tap or an answer call, not
    /// the person typing a reply: with `resolve` unset it leaves a resolved
    /// thread resolved (`docs/specs/hub-rethink.md` §4.4). Readers before it
    /// reopen the thread, as every post did.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub composed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// Digest of the arguments an idempotency key was used with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_digest: Option<String>,
    /// Whether the post reaches a human, directly or through a role: the
    /// stricter rate limit counts these.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reaches_human: bool,
}

/// A person's tap on one of a question's choices: the question's post id
/// and the chosen label. Never a permission verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChoiceAnswer {
    pub post: String,
    pub choice: String,
}

/// Whose read position: `grant:<key>`, `session:<label>/<key>` or
/// `human:<name>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PositionData {
    pub reader: String,
    /// The last sequence read through.
    pub position: u64,
}

/// A reader has read `thread` through stream position `position`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadReadData {
    pub reader: String,
    pub thread: String,
    pub position: u64,
    /// A mark a rebind moved from the old grant: the old grant's own mark
    /// already counts against the principal's hourly budget, so this one
    /// does not count again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub carried: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantNamedData {
    pub grant_key: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantRevokedData {
    pub grant_key: String,
}

/// A subscription: what its owner wants in their inbox besides the
/// threads they take part in. Setting an id again replaces it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionData {
    pub id: String,
    /// Whose inbox: `grant:<key>`, `session:<label>/<key>` or `human:<name>`.
    pub owner: String,
    /// Vault path globs; matching `wiki.changed` events reach the inbox.
    /// A term `source:<name>` (or `source:*`) instead brings that source's
    /// `source.changed` events.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Topics whose every post reaches the inbox.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<String>,
    /// Threads whose every post reaches the inbox.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub threads: Vec<String>,
    /// Resolved senders (`grant:<key>`, `session:<label>/<key>`,
    /// `human:<name>`) whose posts in visible threads reach the inbox.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub principals: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionRemovedData {
    pub id: String,
    pub owner: String,
}

/// How a path changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeKind {
    Created,
    Modified,
    Deleted,
    Renamed,
}

/// One changed vault path. Events carry paths, never content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiChange {
    pub path: String,
    pub change: ChangeKind,
    /// The old path of a rename.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

/// Vault paths that changed, from the daemon's watcher or from Git sync.
/// Only changes some subscription matches are recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiChangedData {
    pub changes: Vec<WikiChange>,
    /// The applied commit, when the change came from Git sync.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

/// A calendar or contact source whose refresh changed something on the
/// route's owner device. Hub streams may live on a remote store, so it
/// carries counts only: subscribers read the items through the scoped
/// calendar and contact surfaces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceChangedData {
    /// The vault's directory name.
    pub vault: String,
    pub source: String,
    /// The replica's generation after the refresh.
    pub generation: u64,
    /// A first load, full resync or replaced replica rather than a change.
    #[serde(default)]
    pub baseline: bool,
    pub added: usize,
    pub changed: usize,
    pub removed: usize,
}

/// A webhook an agent registered for its own feed: a doorbell rung when
/// something reaches its inbox, until `expires_at`. Registering the same
/// owner and URL again replaces it and renews the lease.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookData {
    pub id: String,
    /// Whose feed: `grant:<key>` or `session:<label>/<key>`.
    pub owner: String,
    /// Who registered it, as the hub saw them then: the feed is read as
    /// this caller, so the doorbell rings only for what they may read.
    pub caller: WebhookCaller,
    pub url: String,
    /// The shared secret the doorbell is signed with.
    pub secret: String,
    /// RFC 3339 UTC.
    pub expires_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookCaller {
    pub grant_key: String,
    pub grant_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    pub access: vulcan_core::HubGrant,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_paths: Option<vulcan_core::PathPermission>,
    /// A profile bounding the registering caller has a policy hook, which
    /// the doorbell cannot run: it reads task notes as unreadable.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub policy_hook: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookRemovedData {
    pub id: String,
    pub owner: String,
}

/// A delayed post called off before it was due. It is never released, and
/// should another device have released it at the same moment, the release
/// that comes after this record in the stream is ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelledPostData {
    /// The id of the post that is not to be delivered.
    pub post: String,
    /// Who called it off: `grant:<key>`, `session:<label>/<key>` or
    /// `human:<name>`.
    pub by: String,
}

/// A post written now and delivered at `due`: `records` are the records
/// the post would have appended (its `post.created`, and a `grant.named`
/// when the name was new), timed at `due`. Whoever finds it due first
/// appends them unchanged; their ids make a second release a no-op.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduledPostData {
    /// The id of the post it releases.
    pub post: String,
    /// RFC 3339 UTC.
    pub due: String,
    pub sender_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    pub records: Vec<HubRecord>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trip_and_unknown_types_are_skipped() {
        let data = GrantNamedData {
            grant_key: "01J".to_string(),
            name: "claude.ai".to_string(),
        };
        let record =
            HubRecord::new(TYPE_GRANT_NAMED, None, &data, jiff::Timestamp::UNIX_EPOCH).unwrap();
        assert_eq!(record.time, "1970-01-01T00:00:00.000Z");
        let text = serde_json::to_string(&record).unwrap();
        assert!(text.contains("\"type\":\"dev.tionis.vulcan.hub.grant.named.v1\""));
        let back: HubRecord = serde_json::from_str(&text).unwrap();
        assert_eq!(back.event().unwrap(), Some(HubEvent::GrantNamed(data)));
        assert_eq!(back.timestamp(), Some(jiff::Timestamp::UNIX_EPOCH));

        let mut future = back.clone();
        future.kind = "dev.tionis.vulcan.hub.something.v9".to_string();
        assert_eq!(future.event().unwrap(), None);
        let mut broken = back;
        broken.data = serde_json::json!({"nope": 1});
        assert!(broken.event().is_err());
    }

    #[test]
    fn sender_display() {
        let mut sender = Sender {
            grant_key: "k".to_string(),
            grant: "claude-code@normandy".to_string(),
            session: None,
            human: None,
        };
        assert_eq!(sender.display(), "claude-code@normandy");
        sender.session = Some("gandalf-ec".to_string());
        assert_eq!(sender.display(), "gandalf-ec (claude-code@normandy)");
        sender.human = Some("eric".to_string());
        assert_eq!(sender.display(), "eric via claude-code@normandy");
    }
}
