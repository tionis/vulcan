//! The agent hub: each vault's MCP server is also a message hub.
//!
//! Principals post to topics, threads, grants, sessions, humans and roles,
//! and read an inbox. Every change is a record in a [`HubStreamStore`] (a
//! local log by default, `PicoMQ` where configured); the [`index`] is a
//! rebuildable fold of it. Nothing here knows a particular person, service
//! or use case: those are vault configuration. See `docs/specs/agent-hub.md`.

pub mod address;
pub mod api;
pub mod asks;
pub mod awaiting;
pub mod blobs;
mod carry;
pub mod channel;
pub mod channel_cursor;
pub mod client;
pub mod feed;
pub mod index;
pub mod markdown;
pub mod meta;
pub mod pairing;
#[cfg(feature = "web")]
pub mod picomq;
pub mod reads;
pub mod record;
pub mod reminders;
pub mod remote;
pub mod scheduled;
pub mod store;
pub mod subscriptions;
pub mod tasks;
pub mod views;
pub mod webhooks;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ulid::Ulid;
use vulcan_core::{HubAccess, HubConfig, HubGrant, HubStoreBackend, SourceScope, VaultPaths};

pub use address::Address;
pub use api::{
    handle_hub_api, handle_make_task, is_operator, make_task_thread, HubApiRequest, HubApiResponse,
};
pub use asks::{
    AnswerInput, AskAnswerRef, AskFilter, AskList, AskOrigin, AskOutcome, AskRequest, AskScope,
    AskType, AskView, HubCapabilities,
};
pub use awaiting::AwaitingReply;
pub use blobs::{BlobDescriptor, BlobStore, LocalBlobStore};
pub use client::HubClient;
pub use feed::{FeedEvent, FeedPage};
pub use index::{HubIndex, IndexedPost, IndexedThread};
pub use meta::{SkippedKey, ThreadMetaFields, ThreadMetaOutcome};
use reads::ThreadReads;
pub use reads::{ThreadRead, MAX_THREAD_READS_PER_HOUR};
pub use record::{format_time, ChoiceAnswer, Priority, Sender};
pub use record::{ChangeKind, WikiChange};
pub use remote::RemoteHub;
pub use store::{HubStreamStore, LocalLogStore};
pub use subscriptions::{
    record_vault_changes, InboxEvent, SubscribeRequest, SubscriptionList, SubscriptionView,
};
pub use tasks::{MadeTask, TaskRefState, TaskRefView, TaskThread, TaskThreads, TaskWork};
pub use views::{AddressView, HubSummary, InboxThread, InboxThreads, ThreadTail};

use index::{post_from_row, sql, thread_from_row};
use record::{
    GrantNamedData, HubRecord, PositionData, PostData, ScheduledPostData, ThreadStart,
    TYPE_GRANT_NAMED, TYPE_POSITION_SET, TYPE_POST_CREATED, TYPE_POST_SCHEDULED,
};

/// The largest post body, in bytes.
pub const MAX_BODY_BYTES: usize = 64 * 1024;
/// The most choices a question offers.
pub const MAX_CHOICES: usize = 4;
/// The longest a choice label may be, in characters.
pub const MAX_CHOICE_CHARS: usize = 40;
/// The longest thread title, in characters.
pub const MAX_TITLE_CHARS: usize = 120;
/// The default and largest page of inbox items or thread posts.
pub const DEFAULT_PAGE: usize = 20;
pub const MAX_PAGE: usize = 100;
const MAX_REFS: usize = 16;
const MAX_IDEMPOTENCY_KEY: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubError {
    /// The vault has no hub (`hub.enabled` is false).
    Disabled,
    /// The hub configuration is unusable.
    Config(String),
    /// A bad argument, named.
    Argument {
        parameter: &'static str,
        message: String,
    },
    Invalid(String),
    NotFound(String),
    PermissionDenied(String),
    RateLimited {
        message: String,
        retry_after: String,
    },
    /// An idempotency key reused with different arguments.
    Conflict(String),
    /// A read below the stream's first retained sequence.
    Trimmed,
    Store(String),
    Index(String),
    Internal(String),
}

impl HubError {
    /// The stable MCP tool error code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Disabled
            | Self::Config(_)
            | Self::Store(_)
            | Self::Index(_)
            | Self::Trimmed
            | Self::Internal(_) => "failed",
            Self::Argument { .. } | Self::Invalid(_) => "invalid_argument",
            Self::NotFound(_) => "not_found",
            Self::PermissionDenied(_) => "permission_denied",
            Self::RateLimited { .. } => "rate_limited",
            Self::Conflict(_) => "conflict",
        }
    }

    #[must_use]
    pub fn parameter(&self) -> Option<&'static str> {
        match self {
            Self::Argument { parameter, .. } => Some(parameter),
            _ => None,
        }
    }

    fn argument(parameter: &'static str, message: impl Into<String>) -> Self {
        Self::Argument {
            parameter,
            message: message.into(),
        }
    }
}

impl fmt::Display for HubError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disabled => write!(f, "this vault has no hub (hub.enabled is false)"),
            Self::Config(message) => write!(f, "hub configuration: {message}"),
            Self::Argument { parameter, message } => write!(f, "`{parameter}`: {message}"),
            Self::Invalid(message)
            | Self::NotFound(message)
            | Self::PermissionDenied(message)
            | Self::Conflict(message)
            | Self::RateLimited { message, .. } => write!(f, "{message}"),
            Self::Trimmed => write!(f, "the hub stream was trimmed below the requested sequence"),
            Self::Store(message) => write!(f, "hub store: {message}"),
            Self::Index(message) => write!(f, "hub index: {message}"),
            Self::Internal(message) => write!(f, "hub: {message}"),
        }
    }
}

impl std::error::Error for HubError {}

/// The device's name for fixed grant names (`stdio@<device>`).
#[must_use]
pub fn local_device_name() -> String {
    let candidates = [
        std::env::var("VULCAN_DEVICE_NAME").ok(),
        std::fs::read_to_string("/proc/sys/kernel/hostname").ok(),
        std::fs::read_to_string("/etc/hostname").ok(),
        std::env::var("HOSTNAME").ok(),
        std::env::var("COMPUTERNAME").ok(),
    ];
    candidates
        .into_iter()
        .flatten()
        .map(|name| {
            name.trim()
                .split('.')
                .next()
                .unwrap_or_default()
                .to_lowercase()
                .chars()
                .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
                .collect::<String>()
        })
        .find(|name| !name.is_empty())
        .unwrap_or_else(|| "device".to_string())
}

/// The grant name of a connection without OAuth on this device:
/// `stdio`, `token`, `loopback` or `cli`.
#[must_use]
pub fn fixed_grant_name(kind: &str) -> String {
    format!("{kind}@{}", local_device_name())
}

/// The name shown for a grant approved before grants had names.
#[must_use]
pub fn unnamed_grant(grant_id: &str) -> String {
    format!(
        "grant-{}",
        grant_id.chars().take(8).collect::<String>().to_lowercase()
    )
}

/// Who calls the hub, as the transport established it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubCaller {
    /// The grant's id, or the fixed name of a connection without OAuth.
    pub grant_key: String,
    /// The grant's current name.
    pub grant_name: String,
    /// The self-declared session label.
    pub session: Option<String>,
    /// The human, when a person acts (through the CLI on this device).
    pub human: Option<String>,
    /// What the connection's profile allows in the hub.
    pub access: HubGrant,
    /// The vault paths the connection may read, which bounds path
    /// subscriptions and the changes they show; `None` reads everything.
    pub read_paths: Option<vulcan_core::PathPermission>,
    /// The permission profiles that bound what the caller may read in the
    /// vault, each of which must admit a note (path and tag rules, policy
    /// hooks): task references show a note only to callers they all admit.
    /// Each comes with its name, which policy hooks see as `profile`.
    /// Empty: `read_paths` alone decides.
    pub read_profiles: Vec<(String, vulcan_core::PermissionProfile)>,
    /// A profile bounding the caller has a policy hook this caller cannot
    /// run: a webhook doorbell keeps only the path rules of the caller who
    /// registered it. Task notes then count as unreadable.
    pub read_hooked: bool,
}

impl HubCaller {
    /// A person acting on this device through the CLI: every topic and
    /// address, no rate limit.
    #[must_use]
    pub fn human(name: &str) -> Self {
        Self::human_via(name, "cli")
    }

    /// A declared person acting through `via` (`cli`, `web`, `telegram`,
    /// `webhook`), bounded by every profile in `limits`: the transport's
    /// (a bot user's profile, what a web listener exposes) and the person's
    /// own ([`person_profile`]). Hub access, topics and addresses are what
    /// all of them allow; the read paths, which bound path subscriptions,
    /// are the narrowest, and profiles of which neither reads within the
    /// other are refused rather than guessed at. No limits: every topic and
    /// address, as for the device's owner.
    ///
    /// # Errors
    ///
    /// When the hub does not declare `human`, or the read paths of the
    /// limits cannot be ordered.
    pub fn for_person(
        config: &HubConfig,
        human: &str,
        via: &str,
        limits: &[(&str, &vulcan_core::PermissionProfile)],
    ) -> Result<Self, HubError> {
        if !config.humans.contains_key(human) {
            return Err(HubError::PermissionDenied(format!(
                "`{human}` is not a person this hub declares in [hub.humans]"
            )));
        }
        let mut caller = Self::human_via(human, via);
        let mut read: Option<vulcan_core::PathPermission> = None;
        for (_, profile) in limits {
            caller.access = caller
                .access
                .intersect(&HubGrant::from_config(&profile.hub));
            let paths = vulcan_core::PathPermission::from_config(&profile.read);
            read = Some(match read {
                None => paths,
                Some(current) if current.is_subset_of(&paths) => current,
                Some(current) if paths.is_subset_of(&current) => paths,
                Some(_) => {
                    return Err(HubError::PermissionDenied(format!(
                        "the profiles bounding `{human}` read different parts of the vault; \
                         give `{human}` a profile whose read paths lie within the other's"
                    )))
                }
            });
        }
        caller.read_paths = read;
        caller.read_profiles = limits
            .iter()
            .map(|(name, profile)| ((*name).to_string(), (*profile).clone()))
            .collect();
        Ok(caller)
    }

    /// A person acting through `via` with every topic and address and no
    /// rate limit. Transports acting for a person use [`Self::for_person`].
    #[must_use]
    pub fn human_via(name: &str, via: &str) -> Self {
        let grant_name = fixed_grant_name(via);
        Self {
            grant_key: grant_name.clone(),
            grant_name,
            session: None,
            human: Some(name.to_string()),
            access: HubGrant {
                access: HubAccess::Post,
                topics: SourceScope {
                    all: true,
                    names: BTreeSet::new(),
                },
                address: SourceScope {
                    all: true,
                    names: BTreeSet::new(),
                },
                urgent: true,
                choices: true,
                asks: true,
                ask_permission: true,
            },
            read_paths: None,
            read_profiles: Vec::new(),
            read_hooked: false,
        }
    }

    /// The owners whose subscriptions reach this caller's inbox: a session
    /// also gets its grant's.
    fn owners(&self) -> Vec<String> {
        let mut owners = vec![self.reader()];
        owners.extend(self.grant_reader());
        owners
    }

    /// Whether the caller may read calendar or contact source `source`:
    /// every bounding profile's `sources.read` names it. A caller without
    /// profiles reads every source only when it reads every path.
    fn may_read_source(&self, source: &str) -> bool {
        if self.read_profiles.is_empty() {
            return self.read_paths.is_none();
        }
        self.read_profiles.iter().all(|(_, profile)| {
            vulcan_core::SourceScope::from_config(&profile.sources.read).allows(source)
        })
    }

    /// Whether the caller may read every source (`source:*`).
    fn may_read_every_source(&self) -> bool {
        if self.read_profiles.is_empty() {
            return self.read_paths.is_none();
        }
        self.read_profiles
            .iter()
            .all(|(_, profile)| vulcan_core::SourceScope::from_config(&profile.sources.read).all)
    }

    fn may_read_path(&self, path: &str) -> bool {
        self.read_paths
            .as_ref()
            .is_none_or(|paths| paths.is_allowed(path))
    }

    fn reader(&self) -> String {
        match (&self.human, &self.session) {
            (Some(human), _) => format!("human:{human}"),
            (None, Some(session)) => format!("session:{session}/{}", self.grant_key),
            (None, None) => format!("grant:{}", self.grant_key),
        }
    }

    fn grant_reader(&self) -> Option<String> {
        (self.human.is_none() && self.session.is_some())
            .then(|| format!("grant:{}", self.grant_key))
    }

    fn sender(&self) -> Sender {
        Sender {
            grant_key: self.grant_key.clone(),
            grant: self.grant_name.clone(),
            session: self.session.clone(),
            human: self.human.clone(),
        }
    }

    /// The participant keys a post by this caller adds.
    fn own_participants(&self) -> Vec<String> {
        match (&self.human, &self.session) {
            (Some(human), _) => vec![format!("human:{human}")],
            (None, Some(session)) => vec![
                format!("grant:{}", self.grant_key),
                format!("session:{session}/{}", self.grant_key),
            ],
            (None, None) => vec![format!("grant:{}", self.grant_key)],
        }
    }

    fn can_read(&self) -> bool {
        self.access.access >= HubAccess::Read
    }
}

/// `human`'s own profile, `[hub.humans.<name>] profile`, with its name,
/// resolved in the vault; `None` when the person names none.
///
/// # Errors
///
/// When the named profile does not resolve: a person's hub use fails closed.
pub fn person_profile(
    paths: &VaultPaths,
    config: &HubConfig,
    human: &str,
) -> Result<Option<(String, vulcan_core::PermissionProfile)>, HubError> {
    let Some(name) = config
        .humans
        .get(human)
        .and_then(|person| person.profile.as_deref())
    else {
        return Ok(None);
    };
    vulcan_core::resolve_permission_profile(paths, Some(name))
        .map(|resolved| Some((name.to_string(), resolved.profile)))
        .map_err(|error| {
            HubError::PermissionDenied(format!("the profile of `{human}` is unusable: {error}"))
        })
}

/// What a post would do, from [`Hub::check_post`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostPlan {
    pub thread: String,
    pub starts_thread: bool,
    pub kind: String,
    /// The participant keys the thread would have from this post.
    pub participants: Vec<String>,
    pub reaches_human: bool,
    /// The idempotency key matches an earlier post, which would be returned.
    pub replay: bool,
    /// When a delayed post would be delivered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_before: Option<String>,
    /// Advice the post would get, such as an unknown project's names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<String>,
}

enum PreparedPost {
    Replay(Box<PostOutcome>),
    New {
        records: Vec<HubRecord>,
        post_id: String,
        thread_id: String,
        data: Box<PostData>,
        hints: Vec<String>,
    },
}

/// What `post` is asked to do.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PostRequest {
    pub to: Option<Address>,
    pub thread: Option<String>,
    pub kind: Option<String>,
    pub body: String,
    pub title: Option<String>,
    pub expects_reply: bool,
    pub priority: Priority,
    pub reply_to: Option<String>,
    pub resolve: Option<bool>,
    pub refs: Vec<String>,
    /// Files from `upload`, by SHA-256 (`<hex>` or `sha256:<hex>`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
    /// Answers to offer as buttons on a question (`expects_reply`), at most
    /// four; needs the profile's `choices` capability.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    /// Set by [`Hub::answer`] only: the choice this post taps.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<ChoiceAnswer>,
    /// The ask this post carries ([`Hub::ask`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask: Option<AskRequest>,
    /// Set by the hub only: the answer this post records.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask_answer: Option<AskAnswerRef>,
    /// Set by the hub only: the hub composed this answer post (a tap or an
    /// answer call), so it does not reopen a resolved thread.
    #[serde(skip)]
    pub composed: bool,
    /// Set by the hub only: participants the post adds besides its sender
    /// (a forward brings in the new addressee).
    #[serde(skip)]
    pub extra_participants: Vec<String>,
    pub idempotency_key: Option<String>,
    /// Deliver at this time (RFC 3339) or after this long (`2h`, `30m`)
    /// instead of now: the post is written now and reaches inboxes when
    /// due. At most 30 days ahead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_before: Option<String>,
    /// The slug of the task note the thread is about (§6.2): set on a new
    /// thread, or on the replied-to thread when it names another.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// The project of the thread this post starts
    /// (`docs/specs/hub-rethink.md` §4.2); later changes use `thread_set`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// The type of the thread this post starts (`[hub] thread_types`);
    /// none is `chat`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostView {
    pub id: String,
    pub position: u64,
    pub thread: String,
    pub sender: SenderView,
    pub kind: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub expects_reply: bool,
    pub priority: Priority,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<BlobDescriptor>,
    /// Answers the question offers as buttons.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    /// The choice this post answers with (posts written before asks).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<ChoiceAnswer>,
    /// The ask this post carries, in its current state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<Box<AskView>>,
    /// The ask this post answers, and with what.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_answer: Option<AskAnswerRef>,
    /// The answer was taken back within its 5 seconds.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub answer_retracted: bool,
    pub time: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SenderView {
    /// `gandalf-ec (claude-code@normandy)`.
    pub display: String,
    /// The stamped grant name: trustworthy.
    pub grant: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Session labels are chosen by the agent itself.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub session_self_declared: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human: Option<String>,
}

impl From<&Sender> for SenderView {
    fn from(sender: &Sender) -> Self {
        Self {
            display: sender.display(),
            grant: sender.grant.clone(),
            session: sender.session.clone(),
            session_self_declared: sender.session.is_some(),
            human: sender.human.clone(),
        }
    }
}

impl From<IndexedPost> for PostView {
    fn from(post: IndexedPost) -> Self {
        Self {
            sender: SenderView::from(&post.sender),
            id: post.id,
            position: post.seq,
            thread: post.thread,
            kind: post.kind,
            body: post.body,
            expects_reply: post.expects_reply,
            priority: post.priority,
            reply_to: post.reply_to,
            resolve: post.resolve,
            refs: post.refs,
            attachments: post.attachments,
            choices: post.choices,
            answer: post.answer,
            ask: None,
            ask_answer: post.ask_answer,
            answer_retracted: post.answer_retracted,
            time: post.time,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)] // independent facts about one thread
pub struct ThreadView {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    pub title: String,
    /// The address the thread was started for.
    pub started_for: String,
    pub state: String,
    pub posts: u64,
    pub participants: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    pub last_position: u64,
    /// The task note the thread is about, as far as the reader may read
    /// it (§3.2, §6.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<TaskRefView>,
    /// The stored slug and when it was set, never shown: [`Hub`] reads
    /// resolve it into `task` for their caller.
    #[serde(skip)]
    pub(crate) task_slug: Option<(String, String)>,
    /// In a thread list: the caller reads this thread only through the
    /// operator view or open reading, so it may not post, answer or
    /// subscribe in it. Thread reads say so on the page instead.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    /// The project shown (`docs/specs/hub-rethink.md` §4.2): the task's,
    /// for a reader of the task note when it names a project, else the
    /// thread's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// The thread's own project, as stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_own: Option<String>,
    /// The thread's type; a thread without one is `chat`.
    #[serde(rename = "type", default = "chat_type")]
    pub thread_type: String,
    /// The type shown: `ask` while an ask in it is pending, else `task`
    /// when it has a task, in place of `chat` only; else `type`.
    #[serde(default = "chat_type")]
    pub shown_type: String,
    /// On a `report` thread: the first post's kind, shown as a tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_kind: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// Archived threads leave the default lists until someone but the
    /// archiver posts.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    /// Who archived it (a participant key or `human:<name>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_by: Option<String>,
    /// Who started the thread, as stamped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter: Option<SenderView>,
    /// Whom it is for: `#topic`, `@role`, a person's or a grant's name.
    #[serde(default)]
    pub audience: String,
    /// Who the thread waits on (§4.3): the addressee of its oldest pending
    /// ask, else its task's claimant or owner for a reader of the task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_on: Option<String>,
    /// Whether it waits on the reader: the oldest pending ask is theirs to
    /// answer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub waiting_on_me: bool,
    /// A `report` thread with no task and no post by anyone but its
    /// starter.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_owner: bool,
}

fn chat_type() -> String {
    "chat".to_string()
}

/// A row's header (`docs/specs/hub-rethink.md` §4.3): `project · type ·
/// starter → audience`, the project left out when there is none.
#[must_use]
pub fn thread_header(
    project: Option<&str>,
    thread_type: &str,
    starter: Option<&str>,
    audience: &str,
) -> String {
    let mut parts: Vec<String> = project.into_iter().map(str::to_string).collect();
    parts.push(thread_type.to_string());
    parts.push(match starter {
        Some(starter) => format!("{starter} → {audience}"),
        None => format!("→ {audience}"),
    });
    parts.join(" · ")
}

/// A thread type as a label: `report` reads `Report`.
#[must_use]
pub fn type_label(thread_type: &str) -> String {
    let mut chars = thread_type.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

impl ThreadView {
    /// The thread's row header: `project · type · starter → audience`.
    #[must_use]
    pub fn header(&self) -> String {
        thread_header(
            self.project.as_deref(),
            &self.shown_type,
            self.starter
                .as_ref()
                .map(|starter| starter.display.as_str()),
            &self.audience,
        )
    }
}

/// Whom a thread started for `started_for` in `topic` is for, as rows show
/// it (`docs/specs/hub-rethink.md` §4.3): never "direct".
#[must_use]
pub fn audience_of(started_for: &str, topic: Option<&str>) -> String {
    if let Some(topic) = topic {
        return format!("#{topic}");
    }
    match started_for.parse::<Address>() {
        Ok(Address::Role(role)) => format!("@{role}"),
        Ok(Address::Human(name) | Address::Grant(name)) => name,
        Ok(Address::Session { label, grant }) => format!("{label} ({grant})"),
        Ok(Address::Topic(topic)) => format!("#{topic}"),
        Err(_) => started_for.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostOutcome {
    pub post: PostView,
    pub thread: ThreadView,
    /// Whether an earlier post with the same idempotency key was returned.
    pub replayed: bool,
    /// When a delayed post will be delivered; until then it has no
    /// position (0) and is in no inbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_before: Option<String>,
    /// Advice for the caller, such as an unknown project's valid names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxItem {
    #[serde(flatten)]
    pub post: PostView,
    pub thread_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    pub thread_state: String,
    /// The thread's task note, as far as the reader may read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<TaskRefView>,
    #[serde(skip)]
    pub(crate) task_slug: Option<(String, String)>,
    /// The thread's project as shown ([`ThreadView::project`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_project: Option<String>,
    /// The thread's type; `chat` when it has none.
    #[serde(default = "chat_type")]
    pub thread_type: String,
    /// Whom the thread is for ([`ThreadView::audience`]).
    #[serde(default)]
    pub audience: String,
    /// Who started the thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter: Option<SenderView>,
    /// Whom the thread started for, as addressed.
    #[serde(skip)]
    pub(crate) started_for: String,
}

impl InboxItem {
    /// The thread's row header: `project · type · starter → audience`.
    #[must_use]
    pub fn header(&self) -> String {
        thread_header(
            self.thread_project.as_deref(),
            &self.thread_type,
            self.starter
                .as_ref()
                .map(|starter| starter.display.as_str()),
            &self.audience,
        )
    }

    /// `post` as an inbox item of `thread`, as the thread was read (its
    /// task reference already resolved for that reader).
    #[must_use]
    pub fn of_thread(post: PostView, thread: &ThreadView) -> Self {
        Self {
            post,
            thread_title: thread.title.clone(),
            topic: thread.topic.clone(),
            thread_state: thread.state.clone(),
            task: thread.task.clone(),
            task_slug: None,
            thread_project: thread.project.clone(),
            thread_type: thread.thread_type.clone(),
            audience: thread.audience.clone(),
            starter: thread.starter.clone(),
            started_for: thread.started_for.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxPage {
    /// The caller's asks that settled (answered, expired, withdrawn), and
    /// asks that notify them, listed first (§4.1 rule 9).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asks: Vec<AskView>,
    pub items: Vec<InboxItem>,
    /// The position read through before this page.
    pub position: u64,
    /// Pass as `mark_read_through` once these items are handled.
    pub next_position: u64,
    pub has_more: bool,
    /// Unread items after `position`.
    pub unread: u64,
    /// `wiki.changed` events the caller's path subscriptions matched,
    /// interleaved with `items` by position.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<InboxEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadPage {
    pub thread: ThreadView,
    pub posts: Vec<PostView>,
    pub next_after: Option<u64>,
    pub has_more: bool,
    /// The caller reads this thread only through the operator view: it may
    /// not post, answer or subscribe in it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    /// The caller's own pending asks in the thread, which resolving it
    /// withdraws (`docs/specs/hub-rethink.md` §4.4).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub own_pending_asks: u64,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // shaped for `skip_serializing_if`
fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadList {
    pub threads: Vec<ThreadView>,
    /// Pass as `before` for the next page.
    pub next_before: Option<u64>,
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicView {
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
}

/// A role the caller may address, with what it is for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleView {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThreadStateFilter {
    #[default]
    Open,
    Resolved,
    All,
}

/// Which archived threads a list holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArchivedFilter {
    /// Not archived ones: the default lists.
    #[default]
    Exclude,
    /// Archived ones only.
    Only,
    /// Both.
    Include,
}

impl std::str::FromStr for ArchivedFilter {
    type Err = HubError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "exclude" | "no" => Ok(Self::Exclude),
            "only" => Ok(Self::Only),
            "include" | "all" => Ok(Self::Include),
            _ => Err(HubError::argument(
                "archived",
                format!("`{text}`: use `only` or `include`"),
            )),
        }
    }
}

/// A thread list's filters ([`Hub::thread_rows`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadQuery {
    pub topic: Option<String>,
    pub state: ThreadStateFilter,
    pub before: Option<u64>,
    pub limit: usize,
    /// A stored project (case-insensitively), or `none` for threads without
    /// one.
    pub project: Option<String>,
    pub archived: ArchivedFilter,
}

/// One vault's hub.
pub struct Hub {
    config: HubConfig,
    store: Arc<dyn HubStreamStore>,
    index: HubIndex,
    blobs: Option<Arc<dyn BlobStore>>,
    /// The vault, whose index task references resolve against; without
    /// it every reference shows as "a task note".
    vault: Option<VaultPaths>,
}

impl Hub {
    /// Opens the vault's hub with the store its configuration names.
    pub fn open(paths: &VaultPaths, config: &HubConfig) -> Result<Self, HubError> {
        if !config.enabled {
            return Err(HubError::Disabled);
        }
        let problems = config.problems();
        if !problems.is_empty() {
            return Err(HubError::Config(problems.join("; ")));
        }
        let directory = hub_directory(paths)?;
        let store: Arc<dyn HubStreamStore> = match config.store.backend {
            HubStoreBackend::Local => Arc::new(LocalLogStore::open(directory.join("local"))?),
            #[cfg(feature = "web")]
            HubStoreBackend::Picomq => Arc::new(picomq::PicoMqStore::from_config(&config.store)?),
            #[cfg(not(feature = "web"))]
            HubStoreBackend::Picomq => {
                return Err(HubError::Config(
                    "the picomq store needs a Vulcan built with the `web` feature".to_string(),
                ))
            }
        };
        Ok(Self::with_store(
            config.clone(),
            store,
            HubIndex::at(directory.join("index.sqlite")),
        )
        .with_blobs(Arc::new(LocalBlobStore::at(directory.join("blobs"))))
        .with_vault(paths))
    }

    /// The same hub resolving task references in the vault at `paths`.
    #[must_use]
    pub fn with_vault(mut self, paths: &VaultPaths) -> Self {
        self.vault = Some(paths.clone());
        self
    }

    /// The same hub with files kept in `blobs`.
    #[must_use]
    pub fn with_blobs(mut self, blobs: Arc<dyn BlobStore>) -> Self {
        self.blobs = Some(blobs);
        self
    }

    /// A hub over an explicit store and index (tests, adapters).
    #[must_use]
    pub fn with_store(
        mut config: HubConfig,
        store: Arc<dyn HubStreamStore>,
        index: HubIndex,
    ) -> Self {
        // Limits out of range are clamped, never refused, so one overshoot
        // cannot stop the hub. The config loader reports each as a config
        // diagnostic; a config built otherwise is clamped here as well.
        config.limits.clamp();
        Self {
            config,
            store,
            index,
            blobs: None,
            vault: None,
        }
    }

    #[must_use]
    pub fn config(&self) -> &HubConfig {
        &self.config
    }

    /// The stream store, shared.
    #[must_use]
    pub fn store_arc(&self) -> Arc<dyn HubStreamStore> {
        Arc::clone(&self.store)
    }

    #[must_use]
    pub fn store(&self) -> &dyn HubStreamStore {
        self.store.as_ref()
    }

    /// A connection caught up to the store's tail.
    fn connection(&self, now: jiff::Timestamp) -> Result<Connection, HubError> {
        let mut connection = self.index.connect()?;
        self.index
            .catch_up(&mut connection, self.store.as_ref(), now)?;
        // Delayed posts that came due are released by whoever looks first;
        // their records keep their ids, so a second release is ignored. A
        // store this device may not write leaves them to another.
        let due = index::due_scheduled(&connection, now)?;
        if !due.is_empty() && self.store.append(&due).is_ok() {
            self.index
                .catch_up(&mut connection, self.store.as_ref(), now)?;
        }
        // Ask transitions that came due (deadlines, lapsed Allows, revoked
        // askers) and the migration are applied here too, the spec's lazy
        // rule for a device without a running daemon (§4.1 rule 4). Their
        // record ids derive from the ask and its state, so a call racing
        // the daemon writes the same record. Channel leases are left to the
        // daemon alone: see [`Self::apply_due`].
        self.apply_due_asks(connection, now, false)
    }

    /// Appends the due ask records and catches up again; a store this
    /// device may not write leaves them to another.
    fn apply_due_asks(
        &self,
        mut connection: Connection,
        now: jiff::Timestamp,
        host: bool,
    ) -> Result<Connection, HubError> {
        let mut due = Self::due_ask_records(
            &connection,
            now,
            host,
            &self.config.effective_no_ask_types(),
        )?;
        due.extend(self.task_migration_records(&connection, now)?);
        let migrated_through: u64 = connection
            .query_row("SELECT IFNULL(MAX(seq), 0) FROM posts", [], |row| {
                row.get(0)
            })
            .map_err(index::sql)?;
        if !due.is_empty() {
            drop(connection);
            let written = self.append(&due, now).is_ok();
            connection = self.index.connect()?;
            self.index
                .catch_up(&mut connection, self.store.as_ref(), now)?;
            if !written {
                return Ok(connection);
            }
        }
        let migrated = index::meta(&connection, "asks_migrated_seq")?
            .and_then(|value| value.parse::<u64>().ok());
        if migrated != Some(migrated_through) {
            index::set_meta(
                &connection,
                "asks_migrated_seq",
                &migrated_through.to_string(),
            )?;
        }
        Ok(connection)
    }

    /// The hosting daemon's timer (§4.1 rule 4): applies what hub calls
    /// apply, and withdraws channel asks whose shim stopped renewing its
    /// lease. Only the daemon that hosts the store calls this, so a hub
    /// opened elsewhere (another device on a shared store, a fresh index)
    /// never ends a live session's asks.
    pub fn apply_due(&self, now: jiff::Timestamp) -> Result<(), HubError> {
        let connection = self.connection(now)?;
        self.apply_due_asks(connection, now, true).map(drop)
    }

    /// What this hub supports (`GET /hub/capabilities`).
    #[must_use]
    pub fn capabilities(&self) -> HubCapabilities {
        HubCapabilities::current()
    }

    /// Binds grant `grant_key` to the principal of grant `to` (§3.1):
    /// operator-only, from `vulcan mcp connections rebind`.
    pub fn bind_principal(
        &self,
        grant_key: &str,
        to: &str,
        by: &str,
        now: jiff::Timestamp,
    ) -> Result<String, HubError> {
        if grant_key == to {
            return Err(HubError::argument(
                "to",
                "a grant is its own principal already",
            ));
        }
        let connection = self.connection(now)?;
        let principal = asks::principal_of(&connection, to)?;
        if principal == format!("grant:{grant_key}") {
            return Err(HubError::argument(
                "to",
                "that grant acts for this one; unbind it first",
            ));
        }
        // The new grant reads on from where the old one had read, its
        // sessions included, so the old grant's threads do not come back
        // as unread, and keeps its subscriptions and doorbells. Revoking
        // the old grant drops its positions, so bind before the
        // revocation reaches the hub (else the new grant starts at the
        // tail).
        let tail = self.store.bounds()?.next.saturating_sub(1);
        let carried = carry::carry_over(&connection, to, grant_key, tail, now)?;
        drop(connection);
        let mut records = vec![HubRecord::new(
            record::TYPE_PRINCIPAL_BOUND,
            None,
            &record::PrincipalBoundData {
                grant_key: grant_key.to_string(),
                principal: principal.clone(),
                by: Some(by.to_string()),
            },
            now,
        )?];
        records.extend(carried);
        self.append(&records, now)?;
        Ok(principal)
    }

    /// Makes grant `grant_key` its own principal again.
    pub fn unbind_principal(
        &self,
        grant_key: &str,
        by: &str,
        now: jiff::Timestamp,
    ) -> Result<(), HubError> {
        let record = HubRecord::new(
            record::TYPE_PRINCIPAL_UNBOUND,
            None,
            &record::PrincipalUnboundData {
                grant_key: grant_key.to_string(),
                by: Some(by.to_string()),
            },
            now,
        )?;
        self.append(&[record], now)
    }

    /// Records that a grant was revoked, so its pending asks are withdrawn
    /// ("asker revoked") and its read positions dropped.
    pub fn note_grant_revoked(
        &self,
        grant_key: &str,
        now: jiff::Timestamp,
    ) -> Result<(), HubError> {
        let record = HubRecord::new(
            record::TYPE_GRANT_REVOKED,
            None,
            &record::GrantRevokedData {
                grant_key: grant_key.to_string(),
            },
            now,
        )?;
        self.append(&[record], now)
    }

    /// Whether the hub knows grant `grant_key` and has not recorded its
    /// revocation.
    pub fn grant_known_active(
        &self,
        grant_key: &str,
        now: jiff::Timestamp,
    ) -> Result<bool, HubError> {
        let connection = self.connection(now)?;
        connection
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM grant_names WHERE grant_key = ?1 AND revoked = 0)",
                [grant_key],
                |row| row.get(0),
            )
            .map_err(index::sql)
    }

    /// The principal grant `grant_key` acts as.
    pub fn principal(&self, grant_key: &str, now: jiff::Timestamp) -> Result<String, HubError> {
        let connection = self.connection(now)?;
        asks::principal_of(&connection, grant_key)
    }

    /// Releases delayed posts that are due; every hub call does this too.
    pub fn release_due(&self, now: jiff::Timestamp) -> Result<(), HubError> {
        self.connection(now).map(drop)
    }

    /// Writes a post to be delivered at `due`: its records, timed at `due`,
    /// inside one `post.scheduled` record.
    fn schedule_post(
        &self,
        caller: &HubCaller,
        request: &PostRequest,
        due: jiff::Timestamp,
        now: jiff::Timestamp,
    ) -> Result<PostOutcome, HubError> {
        let digest = request_digest(request);
        if let Some(key) = &request.idempotency_key {
            let connection = self.connection(now)?;
            let earlier: Option<(String, Option<String>)> = connection
                .query_row(
                    "SELECT records, digest FROM scheduled s
                     WHERE sender_key = ?1 AND idempotency_key = ?2 AND cancelled_at IS NULL
                       AND NOT EXISTS (SELECT 1 FROM posts p WHERE p.id = s.post_id)",
                    params![caller.grant_key, key],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(sql)?;
            if let Some((records, stored)) = earlier {
                if stored.as_deref() != Some(digest.as_str()) {
                    return Err(HubError::Conflict(format!(
                        "idempotency_key `{key}` was already used with different arguments"
                    )));
                }
                let records: Vec<HubRecord> = serde_json::from_str(&records)
                    .map_err(|error| HubError::Index(error.to_string()))?;
                let mut outcome = Self::scheduled_outcome(&connection, &records)?;
                self.show_tasks(
                    &connection,
                    caller,
                    std::iter::once(&mut outcome.thread),
                    now,
                );
                outcome.replayed = true;
                return Ok(outcome);
            }
        }
        if let Some(to) = &request.to {
            self.check_timer(caller, to, due, now)?;
        }
        let (mut records, post_id) = match self.prepare_post_at(caller, request, due, now)? {
            // Its key names a post already delivered: that post is the answer.
            PreparedPost::Replay(outcome) => return Ok(*outcome),
            PreparedPost::New {
                records, post_id, ..
            } => (records, post_id),
        };
        for record in &mut records {
            record.time = format_time(due);
        }
        let connection = self.connection(now)?;
        let mut outcome = Self::scheduled_outcome(&connection, &records)?;
        self.show_tasks(
            &connection,
            caller,
            std::iter::once(&mut outcome.thread),
            now,
        );
        drop(connection);
        let scheduled = HubRecord::new(
            TYPE_POST_SCHEDULED,
            None,
            &ScheduledPostData {
                post: post_id,
                due: format_time(due),
                sender_key: caller.grant_key.clone(),
                idempotency_key: request.idempotency_key.clone(),
                records,
            },
            now,
        )?;
        self.append(&[scheduled], now)?;
        Ok(outcome)
    }

    /// A delayed post that starts a thread for its own sender is a timer
    /// that wakes the sender; loop protection counts posts per thread and
    /// never sees a chain of them, so timers wait at least
    /// `[hub.limits] min_timer_delay_minutes` and a grant has at most
    /// `pending_timers` waiting.
    fn check_timer(
        &self,
        caller: &HubCaller,
        to: &Address,
        due: jiff::Timestamp,
        now: jiff::Timestamp,
    ) -> Result<(), HubError> {
        let connection = self.connection(now)?;
        if !self.is_own_address(&connection, caller, to) {
            return Ok(());
        }
        let minutes = self.config.limits.min_timer_delay_minutes;
        let delay = jiff::SignedDuration::from_mins(i64::from(minutes));
        if due < now.saturating_add(delay).unwrap_or(now) {
            return Err(HubError::argument(
                "not_before",
                format!(
                    "a delayed post to yourself is a timer and waits at least {minutes} minute{}",
                    if minutes == 1 { "" } else { "s" }
                ),
            ));
        }
        let mut statement = connection
            .prepare(
                "SELECT s.records FROM scheduled s
                 WHERE s.sender_key = ?1 AND s.cancelled_at IS NULL
                   AND NOT EXISTS (SELECT 1 FROM posts q WHERE q.id = s.post_id)",
            )
            .map_err(sql)?;
        let pending = statement
            .query_map([&caller.grant_key], |row| row.get::<_, String>(0))
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        let mut timers = 0;
        for records in pending {
            let records: Vec<HubRecord> = serde_json::from_str(&records)
                .map_err(|error| HubError::Index(error.to_string()))?;
            let started_for = records
                .iter()
                .filter(|record| record.kind == TYPE_POST_CREATED)
                .find_map(|record| {
                    serde_json::from_value::<PostData>(record.data.clone())
                        .ok()
                        .and_then(|data| data.start.map(|start| start.to))
                });
            if started_for.is_some_and(|to| self.is_own_address(&connection, caller, &to)) {
                timers += 1;
            }
        }
        if timers >= self.config.limits.pending_timers {
            return Err(HubError::argument(
                "not_before",
                format!(
                    "you have {timers} timers waiting, the most this hub allows (`[hub.limits] pending_timers` = {}); call one off with `vulcan hub scheduled --cancel` or wait",
                    self.config.limits.pending_timers
                ),
            ));
        }
        Ok(())
    }

    /// Whether `to` names the caller: its person, its grant or one of its
    /// sessions, or a role it holds.
    pub(crate) fn is_own_address(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        to: &Address,
    ) -> bool {
        let own_grant = |name: &str| {
            caller.human.is_none()
                && (caller.grant_name == name
                    || grant_key_by_name(connection, name).is_ok_and(|key| key == caller.grant_key))
        };
        match to {
            Address::Human(human) => caller.human.as_deref() == Some(human.as_str()),
            Address::Grant(name) => own_grant(name),
            Address::Session { grant, .. } => own_grant(grant),
            Address::Role(role) => self.caller_roles(caller).contains(&format!("role:{role}")),
            Address::Topic(_) => false,
        }
    }

    /// What a delayed post will be, from its records.
    fn scheduled_outcome(
        connection: &Connection,
        records: &[HubRecord],
    ) -> Result<PostOutcome, HubError> {
        let record = records
            .iter()
            .find(|record| record.kind == TYPE_POST_CREATED)
            .ok_or_else(|| HubError::Index("a scheduled post without its post".to_string()))?;
        let data: PostData = serde_json::from_value(record.data.clone())
            .map_err(|error| HubError::Index(error.to_string()))?;
        let thread = match &data.start {
            Some(start) => thread_view(IndexedThread {
                id: data.thread.clone(),
                topic: start.topic.clone(),
                title: start.title.clone(),
                started_for: start.to.to_string(),
                state: "open".to_string(),
                created_seq: 0,
                last_seq: 0,
                posts: 0,
                participants: data.participants.clone(),
                created_at: record.time.clone(),
                updated_at: record.time.clone(),
                task: start.task.clone().map(|slug| (slug, record.time.clone())),
                task_note: None,
                project: start.project.clone(),
                thread_type: start.thread_type.clone(),
                pinned: false,
                archived_by: None,
                starter: Some(data.sender.clone()),
                title_start: Some(start.title.clone()),
            }),
            None => Self::thread_view(connection, &data.thread)?,
        };
        Ok(PostOutcome {
            post: PostView {
                id: record.id.clone(),
                position: 0,
                thread: data.thread,
                sender: SenderView::from(&data.sender),
                kind: data.kind,
                body: data.body,
                expects_reply: data.expects_reply,
                priority: data.priority,
                reply_to: data.reply_to,
                resolve: data.resolve,
                refs: data.refs,
                attachments: data.attachments,
                choices: data.choices,
                answer: data.answer,
                ask: None,
                ask_answer: None,
                answer_retracted: false,
                time: record.time.clone(),
            },
            thread,
            replayed: false,
            not_before: Some(record.time.clone()),
            hints: Vec::new(),
        })
    }

    /// Drops the index and replays the stream.
    pub fn rebuild(&self, now: jiff::Timestamp) -> Result<u64, HubError> {
        let mut connection = self.index.connect()?;
        self.index.reset(&connection)?;
        self.index
            .catch_up(&mut connection, self.store.as_ref(), now)?;
        connection
            .query_row("SELECT COUNT(*) FROM posts", [], |row| row.get(0))
            .map_err(sql)
    }

    /// The session label grant `grant_key` gave on its newest post, `None`
    /// when that post had none or the grant never posted.
    pub fn last_session_label(
        &self,
        grant_key: &str,
        now: jiff::Timestamp,
    ) -> Result<Option<String>, HubError> {
        let connection = self.connection(now)?;
        connection
            .query_row(
                "SELECT sender_session FROM posts
                 WHERE sender_key = ?1 AND sender_human IS NULL
                 ORDER BY seq DESC LIMIT 1",
                [grant_key],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .map(Option::flatten)
            .map_err(sql)
    }

    /// The topics `caller` may read, with descriptions.
    #[must_use]
    pub fn topics(&self, caller: &HubCaller) -> Vec<TopicView> {
        if !caller.can_read() {
            return Vec::new();
        }
        self.config
            .topics
            .iter()
            .filter(|(name, _)| caller.access.topics.allows(name))
            .map(|(name, topic)| TopicView {
                name: name.clone(),
                description: topic.description.clone(),
                kinds: topic.kinds.clone(),
            })
            .collect()
    }

    /// The roles `caller` may address, with descriptions. Empty for callers
    /// that may not post.
    #[must_use]
    pub fn roles(&self, caller: &HubCaller) -> Vec<RoleView> {
        if caller.access.access < HubAccess::Post {
            return Vec::new();
        }
        self.config
            .roles
            .iter()
            .filter(|(name, _)| caller.access.address.allows(name))
            .map(|(name, role)| RoleView {
                name: name.clone(),
                description: role.description.clone(),
            })
            .collect()
    }

    /// Records the caller's grant name when the hub does not know it yet
    /// or knows another one.
    pub fn note_grant_name(
        &self,
        grant_key: &str,
        name: &str,
        now: jiff::Timestamp,
    ) -> Result<(), HubError> {
        let connection = self.connection(now)?;
        if let Some(record) = grant_name_record(&connection, grant_key, name, now)? {
            self.append(&[record], now)?;
        }
        Ok(())
    }

    pub fn post(
        &self,
        caller: &HubCaller,
        request: &PostRequest,
        now: jiff::Timestamp,
    ) -> Result<PostOutcome, HubError> {
        if let Some(due) = not_before(request, now)? {
            if request.ask.is_some() || request.expects_reply {
                return Err(HubError::argument(
                    "not_before",
                    "an ask is asked now; give it a deadline instead",
                ));
            }
            return self.schedule_post(caller, request, due, now);
        }
        let connection = self.connection(now)?;
        if let Some(row) = self.reply_answer(&connection, caller, request)? {
            drop(connection);
            return self.post_reply_answer(caller, &row, request, now);
        }
        drop(connection);
        match self.prepare_post(caller, request, now)? {
            PreparedPost::Replay(outcome) => Ok(*outcome),
            PreparedPost::New {
                records,
                post_id,
                thread_id,
                hints,
                ..
            } => {
                self.append(&records, now)?;
                let connection = self.connection(now)?;
                let post = post_by_id(&connection, &post_id)?;
                let thread = self.shown_thread(&connection, caller, &thread_id, now)?;
                let mut posts = vec![PostView::from(post)];
                self.present(&connection, caller, &mut posts, now)?;
                Ok(PostOutcome {
                    post: posts
                        .pop()
                        .ok_or_else(|| HubError::Internal("the post is hidden".to_string()))?,
                    thread,
                    replayed: false,
                    not_before: None,
                    hints,
                })
            }
        }
    }

    /// [`Self::answer`] on a question that is an ask: answered as one, and
    /// the same choice tapped again by the same person gives the first
    /// answer back.
    fn answer_choice_ask(
        &self,
        caller: &HubCaller,
        human: &str,
        row: &asks::AskRow,
        choice: &str,
        now: jiff::Timestamp,
    ) -> Result<PostOutcome, HubError> {
        // Tapping the same choice again gives the first answer back.
        if let Some((input, by, _, _, Some(answer_post))) = &row.answer {
            let same = input
                .choice
                .as_deref()
                .is_some_and(|chosen| chosen.eq_ignore_ascii_case(choice.trim()))
                && by.human.as_deref() == Some(human);
            if same {
                let connection = self.connection(now)?;
                let post = post_by_id(&connection, answer_post)?;
                return Ok(PostOutcome {
                    thread: self.shown_thread(&connection, caller, &post.thread, now)?,
                    post: post.into(),
                    replayed: true,
                    not_before: None,
                    hints: Vec::new(),
                });
            }
        }
        let outcome = self.answer_ask(
            caller,
            &row.id,
            &AnswerInput {
                choice: Some(choice.to_string()),
                text: None,
            },
            now,
        )?;
        let post = outcome
            .post
            .ok_or_else(|| HubError::Internal("an answer without its post".to_string()))?;
        let connection = self.connection(now)?;
        Ok(PostOutcome {
            thread: self.shown_thread(&connection, caller, &post.thread, now)?,
            post,
            replayed: outcome.replayed,
            not_before: None,
            hints: Vec::new(),
        })
    }

    /// A person's tap on one of a question's `choices`: posted in its
    /// thread as `Chose “<choice>”`, answering it. Accepted while the
    /// thread is open and the question is its latest one and unanswered;
    /// the same person tapping again gets their first answer back, and a
    /// different choice is refused (idempotent per person and question).
    pub fn answer(
        &self,
        caller: &HubCaller,
        thread_id: &str,
        post_id: &str,
        choice: &str,
        now: jiff::Timestamp,
    ) -> Result<PostOutcome, HubError> {
        let Some(human) = caller.human.as_deref() else {
            return Err(HubError::PermissionDenied(
                "only people answer choices".to_string(),
            ));
        };
        let connection = self.connection(now)?;
        let thread = self.visible_thread(&connection, caller, thread_id)?;
        // A question that is an ask is answered as one.
        if let Some(row) =
            asks::ask_by_id(&connection, post_id)?.filter(|row| row.thread == thread.id)
        {
            drop(connection);
            return self.answer_choice_ask(caller, human, &row, choice, now);
        }
        let question = post_by_id(&connection, post_id)
            .ok()
            .filter(|post| post.thread == thread.id)
            .ok_or_else(|| {
                HubError::argument(
                    "post",
                    format!("no post `{post_id}` in thread `{thread_id}`"),
                )
            })?;
        let Some(label) = question
            .choices
            .iter()
            .find(|label| label.as_str() == choice.trim())
            .cloned()
        else {
            return Err(HubError::argument(
                "choice",
                if question.choices.is_empty() {
                    "that post offers no choices".to_string()
                } else {
                    format!("choose one of: {}", question.choices.join(", "))
                },
            ));
        };
        let key = format!("answer:{post_id}:{human}");
        let answered_before: bool = connection
            .query_row(
                "SELECT COUNT(*) > 0 FROM idempotency WHERE sender_key = ?1 AND key = ?2",
                params![caller.grant_key, key],
                |row| row.get(0),
            )
            .map_err(sql)?;
        if !answered_before {
            if thread.state != "open" {
                return Err(HubError::argument("thread", "the thread is resolved"));
            }
            let latest: Option<String> = connection
                .query_row(
                    "SELECT id FROM posts WHERE thread = ?1 AND expects_reply = 1
                     ORDER BY seq DESC LIMIT 1",
                    [&thread.id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(sql)?;
            let answered: bool = connection
                .query_row(
                    "SELECT COUNT(*) > 0 FROM posts WHERE answer_post = ?1",
                    [post_id],
                    |row| row.get(0),
                )
                .map_err(sql)?;
            if latest.as_deref() != Some(post_id) || answered {
                return Err(HubError::argument(
                    "post",
                    "that question was already answered or a newer one was asked; reply in the thread instead",
                ));
            }
        }
        drop(connection);
        self.post(
            caller,
            &PostRequest {
                thread: Some(thread.id),
                reply_to: Some(post_id.to_string()),
                body: format!("Chose “{label}”"),
                answer: Some(ChoiceAnswer {
                    post: post_id.to_string(),
                    choice: label,
                }),
                idempotency_key: Some(key),
                ..PostRequest::default()
            },
            now,
        )
    }

    /// Checks a post as [`Self::post`] would, without writing it.
    pub fn check_post(
        &self,
        caller: &HubCaller,
        request: &PostRequest,
        now: jiff::Timestamp,
    ) -> Result<PostPlan, HubError> {
        Ok(match self.prepare_post(caller, request, now)? {
            PreparedPost::Replay(outcome) => PostPlan {
                thread: outcome.thread.id,
                starts_thread: false,
                kind: outcome.post.kind,
                participants: outcome.thread.participants,
                reaches_human: false,
                replay: true,
                not_before: None,
                hints: Vec::new(),
            },
            PreparedPost::New {
                thread_id,
                data,
                hints,
                ..
            } => PostPlan {
                hints,
                thread: thread_id,
                starts_thread: data.start.is_some(),
                kind: data.kind,
                participants: data.participants,
                reaches_human: data.reaches_human,
                replay: false,
                not_before: not_before(request, now)?.map(format_time),
            },
        })
    }

    fn prepare_post(
        &self,
        caller: &HubCaller,
        request: &PostRequest,
        now: jiff::Timestamp,
    ) -> Result<PreparedPost, HubError> {
        self.prepare_post_at(caller, request, now, now)
    }

    /// [`Self::prepare_post`] for a post sent at `at`, which the rate
    /// limits are checked for: `now`, or a delayed post's due time.
    #[allow(clippy::too_many_lines)] // one validation pass, read top to bottom
    fn prepare_post_at(
        &self,
        caller: &HubCaller,
        request: &PostRequest,
        at: jiff::Timestamp,
        now: jiff::Timestamp,
    ) -> Result<PreparedPost, HubError> {
        if caller.access.access < HubAccess::Post {
            return Err(HubError::PermissionDenied(
                "this connection may not post in the hub (its permission profile's hub access is not `post`)".to_string(),
            ));
        }
        validate_post(request)?;
        if !request.choices.is_empty() && caller.human.is_none() && !caller.access.choices {
            return Err(HubError::PermissionDenied(format!(
                "grant `{}` may not offer choices: its profile needs `hub = {{ choices = true, ... }}`; ask in the body instead",
                caller.grant_name
            )));
        }
        if request.answer.is_some() && caller.human.is_none() {
            return Err(HubError::PermissionDenied(
                "only people answer choices".to_string(),
            ));
        }
        let connection = self.connection(now)?;
        let digest = request_digest(request);
        if let Some(key) = &request.idempotency_key {
            if let Some((post_id, stored)) = connection
                .query_row(
                    "SELECT post_id, digest FROM idempotency WHERE sender_key = ?1 AND key = ?2",
                    params![caller.grant_key, key],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()
                .map_err(sql)?
            {
                if stored != digest {
                    return Err(HubError::Conflict(format!(
                        "idempotency_key `{key}` was already used with different arguments"
                    )));
                }
                let post = post_by_id(&connection, &post_id)?;
                let thread = self.shown_thread(&connection, caller, &post.thread, now)?;
                return Ok(PreparedPost::Replay(Box::new(PostOutcome {
                    post: post.into(),
                    thread,
                    replayed: true,
                    not_before: None,
                    hints: Vec::new(),
                })));
            }
        }

        let kind = match &request.kind {
            Some(kind) => kind.clone(),
            None => self.default_kind(&connection, caller, request)?,
        };
        let kinds = self.config.effective_kinds();
        if !kinds.contains_key(&kind) {
            return Err(HubError::argument(
                "kind",
                format!(
                    "unknown kind `{kind}`; this hub declares {}",
                    kinds.keys().cloned().collect::<Vec<_>>().join(", ")
                ),
            ));
        }

        let task = request
            .task
            .as_deref()
            .map(|slug| self.check_task_reference(caller, slug))
            .transpose()?;
        let mut retask: Option<HubRecord> = None;
        let mut participants = caller.own_participants();
        let mut thread_to: Option<Address> = request.to.clone();
        let mut thread_title: Option<String> = None;
        let mut hints = Vec::new();
        // The thread's type when this post is made, for `no_ask_types`.
        let mut thread_type: Option<String> = None;
        if request.thread.is_some() && (request.project.is_some() || request.thread_type.is_some())
        {
            return Err(HubError::argument(
                if request.project.is_some() {
                    "project"
                } else {
                    "thread_type"
                },
                "`project` and `thread_type` are set when a post starts a thread; change an existing thread's with `thread_set`",
            ));
        }
        let (thread_id, start, reaches_human) = match (&request.to, &request.thread) {
            (Some(to), None) => {
                let (participant, reaches_human, topic) =
                    self.resolve_target(&connection, caller, to)?;
                if let Some(topic) = &topic {
                    self.check_topic_kind(topic, &kind)?;
                }
                participants.extend(participant);
                let title = request
                    .title
                    .as_deref()
                    .map(sanitize_title)
                    .filter(|title| !title.is_empty())
                    .unwrap_or_else(|| title_from_body(&request.body));
                let meta = self.start_meta(
                    caller,
                    request.project.as_deref(),
                    request.thread_type.as_deref(),
                )?;
                hints.extend(meta.hints);
                thread_type.clone_from(&meta.thread_type);
                if let (Some(project), Some(slug)) = (&meta.project, &task) {
                    let shown = self
                        .task_reader(caller)
                        .and_then(|reader| reader.resolve(&slug.0, &format_time(now), now).project);
                    if let Some(shown) = shown.filter(|shown| !shown.eq_ignore_ascii_case(project))
                    {
                        hints.push(format!(
                            "stored; the thread shows its task's project `{shown}` to readers of the task note"
                        ));
                    }
                }
                (
                    Ulid::new().to_string(),
                    Some(ThreadStart {
                        topic,
                        title: truncate_chars(&title, MAX_TITLE_CHARS),
                        to: to.clone(),
                        task: task.as_ref().map(|(slug, _)| slug.clone()),
                        task_note: task.as_ref().and_then(|(_, note)| note.clone()),
                        project: meta.project,
                        thread_type: meta.thread_type,
                    }),
                    reaches_human,
                )
            }
            (None, Some(thread_id)) => {
                let thread = self.visible_thread(&connection, caller, thread_id)?;
                if let Some(topic) = &thread.topic {
                    self.check_topic_kind(topic, &kind)?;
                }
                if let Some(reply_to) = &request.reply_to {
                    let target = post_by_id(&connection, reply_to).map_err(|_| {
                        HubError::argument("reply_to", format!("no post `{reply_to}`"))
                    })?;
                    if target.thread != thread.id {
                        return Err(HubError::argument(
                            "reply_to",
                            format!("post `{reply_to}` is not in thread `{thread_id}`"),
                        ));
                    }
                }
                let reaches_human = thread
                    .participants
                    .iter()
                    .any(|address| address.starts_with("role:") || address.starts_with("human:"));
                thread_to = thread.started_for.parse().ok();
                thread_title = Some(thread.title.clone());
                thread_type.clone_from(&thread.thread_type);
                // A reply moves the reference only for those who could set
                // it without one: checked before the post, which would make
                // its sender a participant, and written before it so the
                // fold checks the same.
                // The same slug, now vetted for its note, is recorded only
                // when the sender may set it; otherwise the reply goes on.
                if let Some(task) = task.clone() {
                    if thread.task.as_ref().map(|(current, _)| current) != Some(&task.0) {
                        let by = self.task_setter(&connection, caller, &thread.id)?;
                        retask = Some(Self::task_set_record(by, &thread.id, Some(task), now)?);
                    } else if tasks::task_changes(&thread, Some(&task)) {
                        if let Ok(by) = self.task_setter(&connection, caller, &thread.id) {
                            retask = Some(Self::task_set_record(by, &thread.id, Some(task), now)?);
                        }
                    }
                }
                (thread.id, None, reaches_human)
            }
            _ => {
                return Err(HubError::argument(
                    "to",
                    "give exactly one of `to` (start a thread) and `thread` (reply)",
                ))
            }
        };
        if request.thread.is_none() && request.reply_to.is_some() {
            return Err(HubError::argument(
                "reply_to",
                "`reply_to` names a post in the thread you reply to; give `thread` too",
            ));
        }
        if caller.human.is_none() {
            if request.priority == Priority::Urgent && !caller.access.urgent {
                return Err(HubError::PermissionDenied(format!(
                    "grant `{}` may not send urgent posts: its profile needs `hub = {{ urgent = true, ... }}`; use `high` instead",
                    caller.grant_name
                )));
            }
            self.check_rate(&connection, caller, reaches_human, at)?;
            if request.priority == Priority::Urgent {
                self.check_urgent_rate(&connection, caller, at)?;
            }
        }

        let ask = self.post_ask(
            &connection,
            caller,
            request,
            thread_to.as_ref(),
            start
                .as_ref()
                .map(|start| start.title.clone())
                .or(thread_title),
            thread_type.as_deref(),
            now,
        )?;
        participants.extend(request.extra_participants.iter().cloned());
        let mut records: Vec<HubRecord> = retask.into_iter().collect();
        if caller.human.is_none() {
            if let Some(record) =
                grant_name_record(&connection, &caller.grant_key, &caller.grant_name, now)?
            {
                records.push(record);
            }
        }
        participants.sort();
        participants.dedup();
        let data = PostData {
            thread: thread_id.clone(),
            start,
            sender: caller.sender(),
            kind,
            body: request.body.clone(),
            expects_reply: request.expects_reply,
            priority: request.priority,
            reply_to: request.reply_to.clone(),
            resolve: request.resolve,
            participants,
            refs: request.refs.clone(),
            attachments: self.resolve_attachments(&request.attachments)?,
            choices: request
                .choices
                .iter()
                .map(|choice| choice.trim().to_string())
                .collect(),
            answer: request.answer.clone(),
            ask,
            ask_answer: request.ask_answer.clone(),
            composed: request.composed && request.ask_answer.is_some(),
            idempotency_key: request.idempotency_key.clone(),
            request_digest: request.idempotency_key.as_ref().map(|_| digest.clone()),
            reaches_human,
        };
        let record = HubRecord::new(TYPE_POST_CREATED, Some(thread_id.clone()), &data, now)?;
        let post_id = record.id.clone();
        records.push(record);
        Ok(PreparedPost::New {
            records,
            post_id,
            thread_id,
            data: Box::new(data),
            hints,
        })
    }

    /// The ask a post carries: the one it asks ([`Self::ask`]), or, for an
    /// `expects_reply` post to a person or role, a question (a
    /// decision when it offers choices) made from it without the `asks`
    /// capability or the cap (§9.2), unless the thread's type is one of
    /// `[hub] no_ask_types` when the post is made
    /// (`docs/specs/hub-rethink.md` §12.2).
    #[allow(clippy::too_many_arguments)] // the post and the thread it lands in
    fn post_ask(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        request: &PostRequest,
        thread_to: Option<&Address>,
        title: Option<String>,
        thread_type: Option<&str>,
        now: jiff::Timestamp,
    ) -> Result<Option<asks::AskSpec>, HubError> {
        if let Some(ask) = &request.ask {
            return self
                .resolve_ask(connection, caller, ask, thread_to, now)
                .map(Some);
        }
        if !request.expects_reply || request.answer.is_some() {
            return Ok(None);
        }
        if self
            .config
            .effective_no_ask_types()
            .iter()
            .any(|name| Some(name.as_str()) == Some(thread_type.unwrap_or("chat")))
        {
            return Ok(None);
        }
        let to = match thread_to {
            Some(Address::Human(human)) if self.config.humans.contains_key(human) => {
                format!("human:{human}")
            }
            Some(Address::Role(role)) if self.config.roles.contains_key(role) => {
                format!("role:{role}")
            }
            _ => return Ok(None),
        };
        let choices: Vec<String> = request
            .choices
            .iter()
            .map(|choice| choice.trim().to_string())
            .collect();
        let decision = choices.len() >= asks::MIN_ASK_CHOICES;
        Ok(Some(asks::AskSpec {
            to,
            kind: if decision {
                AskType::Decision
            } else {
                AskType::Question
            },
            title: truncate_chars(
                &title.unwrap_or_else(|| title_from_body(&request.body)),
                MAX_TITLE_CHARS,
            ),
            choices: if decision { choices } else { Vec::new() },
            scope: None,
            deadline: format_time(
                now.checked_add(asks::DEFAULT_DEADLINE)
                    .map_err(|error| HubError::Internal(error.to_string()))?,
            ),
            notify: None,
            origin: AskOrigin::of(caller),
            compat: true,
        }))
    }

    /// Stores a file for posts to attach (the `upload` tool).
    pub fn upload(
        &self,
        caller: &HubCaller,
        bytes: &[u8],
        media_type: &str,
        name: Option<&str>,
        now: jiff::Timestamp,
    ) -> Result<BlobDescriptor, HubError> {
        if caller.access.access < HubAccess::Post {
            return Err(HubError::PermissionDenied(
                "this connection may not upload to the hub (its hub access is not `post`)"
                    .to_string(),
            ));
        }
        blobs::check_upload(media_type, name, bytes.len())?;
        self.blob_store()?.put(bytes, media_type, name, now)
    }

    /// A stored file's descriptor and bytes. Its hash is the capability:
    /// whoever may read the hub and knows it may fetch it.
    pub fn blob(
        &self,
        caller: &HubCaller,
        sha256: &str,
    ) -> Result<(BlobDescriptor, Vec<u8>), HubError> {
        Self::require_read(caller)?;
        let store = self.blob_store()?;
        let missing = || HubError::NotFound(format!("no file `{sha256}` in this hub"));
        let descriptor = store.describe(sha256)?.ok_or_else(missing)?;
        let bytes = store.get(sha256)?.ok_or_else(missing)?;
        Ok((descriptor, bytes))
    }

    fn blob_store(&self) -> Result<&dyn BlobStore, HubError> {
        self.blobs
            .as_deref()
            .ok_or_else(|| HubError::Config("this hub has no blob store".to_string()))
    }

    fn resolve_attachments(&self, references: &[String]) -> Result<Vec<BlobDescriptor>, HubError> {
        if references.is_empty() {
            return Ok(Vec::new());
        }
        let store = self.blob_store()?;
        references
            .iter()
            .map(|reference| {
                let hash = blobs::attachment_hash(reference)?;
                store.describe(hash)?.ok_or_else(|| {
                    HubError::argument(
                        "attachments",
                        format!("no uploaded file `{hash}`; upload it first"),
                    )
                })
            })
            .collect()
    }

    pub fn inbox(
        &self,
        caller: &HubCaller,
        mark_read_through: Option<u64>,
        limit: usize,
        now: jiff::Timestamp,
    ) -> Result<InboxPage, HubError> {
        Self::require_read(caller)?;
        let mut connection = self.connection(now)?;
        let current = Self::position(&connection, caller)?;
        if let Some(mark) = mark_read_through {
            if mark > current {
                let next = self.store.bounds()?.next;
                if mark >= next {
                    return Err(HubError::argument(
                        "mark_read_through",
                        format!(
                            "position {mark} is past the hub's last position {}",
                            next.saturating_sub(1)
                        ),
                    ));
                }
                let record = HubRecord::new(
                    TYPE_POSITION_SET,
                    None,
                    &PositionData {
                        reader: caller.reader(),
                        position: mark,
                    },
                    now,
                )?;
                drop(connection);
                self.append(&[record], now)?;
                connection = self.connection(now)?;
            }
        }
        let position = Self::position(&connection, caller)?;
        let limit = limit.clamp(1, MAX_PAGE);
        let hold = asks::answer_hold(&connection, now)?;
        let (filter, mut values) = self.inbox_filter(caller, position, hold, ThreadReads::Apply);
        let unread: u64 = connection
            .query_row(
                &format!(
                    "SELECT COUNT(*) FROM posts p JOIN threads t ON t.id = p.thread WHERE {filter}"
                ),
                params_from_iter(values.iter()),
                |row| row.get(0),
            )
            .map_err(sql)?;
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
        let mut items = statement
            .query_map(params_from_iter(values.iter()), inbox_item_from_row)
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        let all_events = Self::inbox_events(&connection, caller, position, None)?;
        let mut settled = self.settled_asks(&connection, caller, position, false, now)?;
        settled.retain(|ask| hold.is_none_or(|hold| ask_position(ask) < hold));
        let unread = unread + all_events.len() as u64 + settled.len() as u64;
        let mut events: Vec<InboxEvent> = all_events.into_iter().take(limit + 1).collect();
        settled.truncate(limit + 1);
        self.present_items(&connection, caller, &mut items, now)?;
        self.show_item_tasks(caller, &mut items, now);
        // The first `limit` of posts, events and settled asks together, by
        // position.
        let mut positions: Vec<u64> = items
            .iter()
            .map(|item| item.post.position)
            .chain(events.iter().map(|event| event.position))
            .chain(settled.iter().map(ask_position))
            .collect();
        positions.sort_unstable();
        let has_more = positions.len() > limit;
        let next_position = positions
            .get(limit.min(positions.len()).wrapping_sub(1))
            .copied()
            .unwrap_or(position);
        items.retain(|item| item.post.position <= next_position);
        events.retain(|event| event.position <= next_position);
        settled.retain(|ask| ask_position(ask) <= next_position);
        if events.len() + items.len() > limit {
            // Several subscriptions matched the last event: keep the page
            // whole rather than split one position.
            items.truncate(limit);
        }
        Ok(InboxPage {
            asks: settled,
            items,
            position,
            next_position,
            has_more,
            unread,
            events,
        })
    }

    /// Unread inbox items for `caller`; 0 when the caller may not read.
    pub fn unread(&self, caller: &HubCaller, now: jiff::Timestamp) -> Result<u64, HubError> {
        if !caller.can_read() {
            return Ok(0);
        }
        let connection = self.connection(now)?;
        let position = Self::position(&connection, caller)?;
        let hold = asks::answer_hold(&connection, now)?;
        let (filter, values) = self.inbox_filter(caller, position, hold, ThreadReads::Apply);
        let posts: u64 = connection
            .query_row(
                &format!(
                    "SELECT COUNT(*) FROM posts p JOIN threads t ON t.id = p.thread WHERE {filter}"
                ),
                params_from_iter(values.iter()),
                |row| row.get(0),
            )
            .map_err(sql)?;
        let events = Self::inbox_events(&connection, caller, position, None)?.len() as u64;
        let settled = self
            .settled_asks(&connection, caller, position, false, now)?
            .iter()
            .filter(|ask| hold.is_none_or(|hold| ask_position(ask) < hold))
            .count() as u64;
        Ok(posts + events + settled)
    }

    /// The thread holding post `post_id`, read as by [`Self::thread`]:
    /// what a post's deep link opens (`docs/specs/hub-attention.md` §7.4).
    /// A post in a thread the caller may not read is not found.
    pub fn post_thread(
        &self,
        caller: &HubCaller,
        post_id: &str,
        now: jiff::Timestamp,
    ) -> Result<ThreadPage, HubError> {
        Self::require_read(caller)?;
        let connection = self.connection(now)?;
        let found: Option<(String, i64)> = connection
            .query_row(
                "SELECT thread, seq FROM posts WHERE id = ?1",
                [post_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(sql)?;
        let missing = || HubError::NotFound(format!("no post `{post_id}`"));
        let (thread, seq) = found.ok_or_else(missing)?;
        // The page starts up to half a page before the post, so the post is
        // on it however long the thread is.
        let earlier: Option<i64> = connection
            .query_row(
                "SELECT seq FROM posts WHERE thread = ?1 AND seq < ?2
                 ORDER BY seq DESC LIMIT 1 OFFSET ?3",
                params![thread, seq, i64::try_from(MAX_PAGE / 2 - 1).unwrap_or(0)],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql)?;
        let after = earlier.and_then(|earlier| u64::try_from(earlier - 1).ok());
        drop(connection);
        self.thread(caller, &thread, after, MAX_PAGE, now)
            .map_err(|error| match error {
                HubError::NotFound(_) | HubError::PermissionDenied(_) => missing(),
                other => other,
            })
    }

    pub fn thread(
        &self,
        caller: &HubCaller,
        thread_id: &str,
        after: Option<u64>,
        limit: usize,
        now: jiff::Timestamp,
    ) -> Result<ThreadPage, HubError> {
        Self::require_read(caller)?;
        let connection = self.connection(now)?;
        let thread = self.readable_thread(&connection, caller, thread_id)?;
        let limit = limit.clamp(1, MAX_PAGE);
        let mut statement = connection
            .prepare("SELECT * FROM posts WHERE thread = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3")
            .map_err(sql)?;
        let after_value = after.map_or(-1, |after| i64::try_from(after).unwrap_or(i64::MAX));
        let mut posts = statement
            .query_map(
                params![
                    thread.id,
                    after_value,
                    i64::try_from(limit + 1).unwrap_or(i64::MAX)
                ],
                post_from_row,
            )
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        let has_more = posts.len() > limit;
        posts.truncate(limit);
        let next_after = has_more
            .then(|| posts.last().map(|post| post.seq))
            .flatten();
        let mut posts: Vec<PostView> = posts.into_iter().map(PostView::from).collect();
        self.present(&connection, caller, &mut posts, now)?;
        let read_only = self.read_only(&connection, caller, &thread.id)?;
        let own_pending_asks = asks::own_pending_asks(&connection, caller, &thread.id)?;
        let mut thread = thread_view(thread);
        self.show_tasks(&connection, caller, std::iter::once(&mut thread), now);
        Ok(ThreadPage {
            thread,
            posts,
            next_after,
            has_more,
            read_only,
            own_pending_asks,
        })
    }

    /// Threads `caller` can see, newest activity first: in one topic, or all.
    /// Archived threads are left out; pinned ones come first.
    pub fn threads(
        &self,
        caller: &HubCaller,
        topic: Option<&str>,
        state: ThreadStateFilter,
        before: Option<u64>,
        limit: usize,
        now: jiff::Timestamp,
    ) -> Result<ThreadList, HubError> {
        self.thread_rows(
            caller,
            &ThreadQuery {
                topic: topic.map(str::to_string),
                state,
                before,
                limit,
                ..ThreadQuery::default()
            },
            now,
        )
    }

    /// Threads `caller` can read that match `query`
    /// (`docs/specs/hub-rethink.md` §4.1, §9.3): pinned first, then newest
    /// activity. Paging is by activity, so pinned threads come on the first
    /// page only.
    pub fn thread_rows(
        &self,
        caller: &HubCaller,
        query: &ThreadQuery,
        now: jiff::Timestamp,
    ) -> Result<ThreadList, HubError> {
        Self::require_read(caller)?;
        // `topic:coordination`, as `post` addresses it, names the same topic.
        let topic = query.topic.as_deref().map(bare_topic);
        if let Some(topic) = topic {
            if !self.config.topics.contains_key(topic) {
                return Err(HubError::argument(
                    "topic",
                    format!("no topic `{topic}`; {}", self.topic_names(caller)),
                ));
            }
            if !caller.access.topics.allows(topic) {
                return Err(HubError::PermissionDenied(format!(
                    "this connection may not read topic `{topic}`"
                )));
            }
        }
        let connection = self.connection(now)?;
        let (visible, mut values) = self.readable_filter(caller);
        let mut conditions = vec![visible];
        if let Some(topic) = topic {
            conditions.push("t.topic = ?".to_string());
            values.push(SqlValue::Text(topic.to_string()));
        }
        match query.state {
            ThreadStateFilter::Open => conditions.push("t.state = 'open'".to_string()),
            ThreadStateFilter::Resolved => conditions.push("t.state = 'resolved'".to_string()),
            ThreadStateFilter::All => {}
        }
        match query.archived {
            ArchivedFilter::Exclude => conditions.push("t.archived_seq IS NULL".to_string()),
            ArchivedFilter::Only => conditions.push("t.archived_seq IS NOT NULL".to_string()),
            ArchivedFilter::Include => {}
        }
        match query.project.as_deref() {
            None => {}
            Some("none") => conditions.push("t.project IS NULL".to_string()),
            Some(project) => {
                conditions.push("t.project = ? COLLATE NOCASE".to_string());
                values.push(SqlValue::Text(project.trim().to_string()));
            }
        }
        if let Some(before) = query.before {
            // Later pages: pinned threads came on the first.
            conditions.push("t.last_seq < ? AND t.pinned = 0".to_string());
            values.push(SqlValue::Integer(i64::try_from(before).unwrap_or(i64::MAX)));
        }
        let limit = query.limit.clamp(1, MAX_PAGE);
        values.push(SqlValue::Integer(
            i64::try_from(limit + 1).unwrap_or(i64::MAX),
        ));
        let mut statement = connection
            .prepare(&format!(
                "SELECT t.* FROM threads t WHERE {} ORDER BY t.pinned DESC, t.last_seq DESC LIMIT ?",
                conditions.join(" AND ")
            ))
            .map_err(sql)?;
        let mut threads = statement
            .query_map(params_from_iter(values.iter()), thread_from_row)
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        let has_more = threads.len() > limit;
        threads.truncate(limit);
        // The cursor is the last unpinned row's activity; a page of pinned
        // threads only continues with every unpinned one.
        let next_before = has_more.then(|| {
            threads
                .iter()
                .rev()
                .find(|thread| !thread.pinned)
                .map_or(u64::MAX >> 11, |thread| thread.last_seq)
        });
        let mut threads = threads
            .into_iter()
            .map(|mut thread| {
                thread.participants = participants(&connection, &thread.id)?;
                let read_only = self.read_only(&connection, caller, &thread.id)?;
                Ok(ThreadView {
                    read_only,
                    ..thread_view(thread)
                })
            })
            .collect::<Result<Vec<_>, HubError>>()?;
        self.show_tasks(&connection, caller, threads.iter_mut(), now);
        Ok(ThreadList {
            threads,
            next_before,
            has_more,
        })
    }

    fn append(&self, records: &[HubRecord], now: jiff::Timestamp) -> Result<(), HubError> {
        // Readers read after a position, and one that has read nothing is
        // at 0, so a new stream starts with a header the readers skip: else
        // its first post or change would reach nobody. Two writers racing on
        // a new stream may both add one; a second header is skipped as well.
        //
        // The first write by this version also records the stream format
        // (`docs/specs/hub-attention.md` §9.1), so a reader too old for a
        // later format refuses the stream instead of skipping records.
        //
        // When trimming passes the last format record, the next write
        // announces it again: an index rebuilt from what the store still
        // holds must learn the format too.
        //
        // Asks and principal bindings are written only to a stream whose
        // format record asks readers of at least `ASKS_FORMAT`: an older
        // reader then refuses the hub instead of showing asks as plain posts.
        let mut lead = Vec::new();
        let bounds = self.store.bounds()?;
        let connection = self.index.connect()?;
        let announced_min = index::stream_min_reader(&connection)?;
        let needs = if records.iter().any(record::needs_asks_format) {
            record::ASKS_FORMAT
        } else {
            1
        };
        let min_reader = announced_min.max(needs);
        if bounds.next == 0 {
            lead.push(HubRecord::new(
                record::TYPE_STREAM_STARTED,
                None,
                &record::StreamStartedData::default(),
                now,
            )?);
        }
        if lead.is_empty() {
            if !index::format_announced(&connection, bounds.start)? || announced_min < needs {
                // The index may lag the stream; a second format record from
                // a race or a stale index is harmless.
                lead.push(Self::format_record(min_reader, now)?);
            }
        } else {
            lead.push(Self::format_record(min_reader, now)?);
        }
        drop(connection);
        if lead.is_empty() {
            self.store.append(records)?;
        } else {
            lead.extend_from_slice(records);
            self.store.append(&lead)?;
        }
        let mut connection = self.index.connect()?;
        self.index
            .catch_up(&mut connection, self.store.as_ref(), now)
    }

    fn format_record(min_reader: u32, now: jiff::Timestamp) -> Result<HubRecord, HubError> {
        HubRecord::new(
            record::TYPE_HUB_FORMAT,
            None,
            &record::HubFormatData::current(min_reader),
            now,
        )
    }

    fn require_read(caller: &HubCaller) -> Result<(), HubError> {
        if caller.can_read() {
            Ok(())
        } else {
            Err(HubError::PermissionDenied(
                "this connection has no hub access (its permission profile's hub access is `none`)"
                    .to_string(),
            ))
        }
    }

    fn topic_names(&self, caller: &HubCaller) -> String {
        let names: Vec<_> = self
            .config
            .topics
            .keys()
            .filter(|name| caller.access.topics.allows(name))
            .cloned()
            .collect();
        if names.is_empty() {
            "this connection may read no topics".to_string()
        } else {
            format!("topics: {}", names.join(", "))
        }
    }

    /// The kind of a post that names none: `message`, unless it goes to a
    /// topic that does not take messages. A reply there takes its thread's
    /// first kind (or the topic's first, if that kind is no longer listed);
    /// a new thread must choose, which `check_topic_kind` says once the
    /// caller may post there at all.
    fn default_kind(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        request: &PostRequest,
    ) -> Result<String, HubError> {
        let message = "message".to_string();
        let Some(thread) = &request.thread else {
            return Ok(message);
        };
        if request.to.is_some() {
            return Ok(message);
        }
        let topic = self.visible_thread(connection, caller, thread)?.topic;
        let Some(kinds) = topic
            .as_ref()
            .and_then(|topic| self.config.topics.get(topic))
            .map(|config| &config.kinds)
            .filter(|kinds| !kinds.is_empty() && !kinds.contains(&message))
        else {
            return Ok(message);
        };
        let first: Option<String> = connection
            .query_row(
                "SELECT kind FROM posts WHERE thread = ?1 ORDER BY seq LIMIT 1",
                [thread],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| HubError::Index(error.to_string()))?;
        Ok(first
            .filter(|kind| kinds.contains(kind))
            .unwrap_or_else(|| kinds[0].clone()))
    }

    fn check_topic_kind(&self, topic: &str, kind: &str) -> Result<(), HubError> {
        let Some(config) = self.config.topics.get(topic) else {
            return Ok(());
        };
        if config.kinds.is_empty() || config.kinds.iter().any(|allowed| allowed == kind) {
            Ok(())
        } else {
            Err(HubError::argument(
                "kind",
                format!(
                    "topic `{topic}` takes the kinds {}; pass `kind` to say which this is",
                    config.kinds.join(", ")
                ),
            ))
        }
    }

    /// The participant keys a new thread's target adds, whether it reaches
    /// a human, and its topic.
    fn resolve_target(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        to: &Address,
    ) -> Result<(Vec<String>, bool, Option<String>), HubError> {
        match to {
            Address::Topic(topic) => {
                if !self.config.topics.contains_key(topic) {
                    return Err(HubError::argument(
                        "to",
                        format!("no topic `{topic}`; {}", self.topic_names(caller)),
                    ));
                }
                if !caller.access.topics.allows(topic) {
                    return Err(HubError::PermissionDenied(format!(
                        "this connection may not post in topic `{topic}`"
                    )));
                }
                Ok((Vec::new(), false, Some(topic.clone())))
            }
            Address::Role(role) => {
                let Some(members) = self.config.roles.get(role) else {
                    return Err(HubError::argument(
                        "to",
                        format!(
                            "no role `@{role}`; roles: {}",
                            self.config
                                .roles
                                .keys()
                                .map(|name| format!("@{name}"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    ));
                };
                if !caller.access.address.allows(role) {
                    return Err(HubError::PermissionDenied(format!(
                        "this connection may not address `@{role}` (not in its profile's hub.address)"
                    )));
                }
                let reaches_human = members
                    .holders
                    .iter()
                    .any(|member| member.starts_with("human:"));
                Ok((vec![format!("role:{role}")], reaches_human, None))
            }
            Address::Human(human) => {
                if !self.config.humans.contains_key(human) {
                    return Err(HubError::argument("to", format!("no human `{human}`")));
                }
                if !caller.access.address.allows(human) {
                    return Err(HubError::PermissionDenied(format!(
                        "this connection may not address `human:{human}` (not in its profile's hub.address)"
                    )));
                }
                Ok((vec![format!("human:{human}")], true, None))
            }
            Address::Grant(name) => {
                let key = Self::own_key_or_by_name(connection, caller, name)?;
                Ok((vec![format!("grant:{key}")], false, None))
            }
            Address::Session { label, grant } => {
                let key = Self::own_key_or_by_name(connection, caller, grant)?;
                Ok((vec![format!("session:{label}/{key}")], false, None))
            }
        }
    }

    /// The key of grant `name`: the caller's own when it is the caller's
    /// name (a timer to oneself before the hub has seen the name), else
    /// the newest active grant of that name.
    fn own_key_or_by_name(
        connection: &Connection,
        caller: &HubCaller,
        name: &str,
    ) -> Result<String, HubError> {
        if caller.human.is_none() && caller.grant_name == name {
            return Ok(caller.grant_key.clone());
        }
        grant_key_by_name(connection, name)
    }

    /// Rate limits for a post sent at `at` (now, or a delayed post's due
    /// time).
    fn check_rate(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        reaches_human: bool,
        at: jiff::Timestamp,
    ) -> Result<(), HubError> {
        let limits = &self.config.limits;
        let check = |extra: &str, pending: &str, limit: u32, what: &str| -> Result<(), HubError> {
            let (count, retry_after) =
                rate_count(connection, &caller.grant_key, at, extra, pending, limit)?;
            if count >= u64::from(limit) {
                return Err(HubError::RateLimited {
                    message: format!(
                        "grant `{}` reached its limit of {limit} {what} per hour; the next is allowed at {retry_after}",
                        caller.grant_name
                    ),
                    retry_after,
                });
            }
            Ok(())
        };
        check("", "", limits.posts_per_hour, "posts")?;
        if reaches_human {
            check(
                "AND reaches_human = 1",
                "AND json_extract(r.value, '$.data.reaches_human') = 1",
                limits.human_posts_per_hour,
                "posts reaching a human",
            )?;
        }
        Ok(())
    }

    fn check_urgent_rate(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        at: jiff::Timestamp,
    ) -> Result<(), HubError> {
        let limit = self.config.limits.urgent_per_hour;
        let (count, retry_after) = rate_count(
            connection,
            &caller.grant_key,
            at,
            "AND priority = 'urgent'",
            "AND json_extract(r.value, '$.data.priority') = 'urgent'",
            limit,
        )?;
        if count < u64::from(limit) {
            return Ok(());
        }
        Err(HubError::RateLimited {
            message: format!(
                "grant `{}` reached its limit of {limit} urgent posts per hour; send `high` or wait until {retry_after}",
                caller.grant_name
            ),
            retry_after,
        })
    }

    fn position(connection: &Connection, caller: &HubCaller) -> Result<u64, HubError> {
        let read = |reader: &str| -> Result<Option<u64>, HubError> {
            connection
                .query_row(
                    "SELECT position FROM positions WHERE reader = ?1",
                    [reader],
                    |row| row.get(0),
                )
                .optional()
                .map_err(sql)
        };
        if let Some(position) = read(&caller.reader())? {
            return Ok(position);
        }
        // A session without its own position starts from its grant's, but
        // never past a post addressed to that session alone: the grant
        // reader cannot see those, so its position must not swallow them.
        if let (Some(reader), Some(session)) = (caller.grant_reader(), &caller.session) {
            if let Some(position) = read(&reader)? {
                let first: Option<u64> = connection
                    .query_row(
                        "SELECT MIN(p.seq) FROM posts p JOIN participants x
                         ON x.thread = p.thread AND x.address = ?1
                         WHERE p.seq >= x.since AND p.seq <= ?2",
                        params![
                            format!("session:{session}/{}", caller.grant_key),
                            i64::try_from(position).unwrap_or(i64::MAX)
                        ],
                        |row| row.get(0),
                    )
                    .map_err(sql)?;
                return Ok(first.map_or(position, |first| position.min(first.saturating_sub(1))));
            }
        }
        Ok(0)
    }

    /// The roles whose members include the caller.
    fn caller_roles(&self, caller: &HubCaller) -> Vec<String> {
        let member = match &caller.human {
            Some(human) => format!("human:{human}"),
            None => format!("grant:{}", caller.grant_name),
        };
        self.config
            .roles
            .iter()
            .filter(|(_, members)| members.holds(&member))
            .map(|(role, _)| format!("role:{role}"))
            .collect()
    }

    /// `<column is a participant key of the caller>`: its own keys, its
    /// roles, its sessions' keys and the grants acting as its principal.
    fn mine_condition(
        &self,
        column: &str,
        caller: &HubCaller,
        values: &mut Vec<SqlValue>,
    ) -> String {
        let addresses = self.inbox_addresses(caller);
        let marks = vec!["?"; addresses.len()].join(", ");
        values.extend(addresses.into_iter().map(SqlValue::Text));
        let mut condition = format!("{column} IN ({marks})");
        if caller.human.is_none() {
            condition.push_str(" OR ");
            condition.push_str(column);
            condition.push_str(" LIKE ?");
            values.push(SqlValue::Text(format!("session:%/{}", caller.grant_key)));
            condition.push_str(&Self::principal_condition_on(column, caller, values));
        }
        condition
    }

    /// The participant keys that put a thread in the caller's inbox.
    fn inbox_addresses(&self, caller: &HubCaller) -> Vec<String> {
        let mut addresses = caller.own_participants();
        addresses.extend(self.caller_roles(caller));
        addresses
    }

    fn topic_condition(caller: &HubCaller, values: &mut Vec<SqlValue>) -> String {
        if caller.access.topics.all {
            "t.topic IS NOT NULL".to_string()
        } else if caller.access.topics.names.is_empty() {
            "0".to_string()
        } else {
            let marks = vec!["?"; caller.access.topics.names.len()].join(", ");
            values.extend(
                caller
                    .access
                    .topics
                    .names
                    .iter()
                    .map(|name| SqlValue::Text(name.clone())),
            );
            format!("t.topic IN ({marks})")
        }
    }

    /// `(condition on t, values)`: threads the caller may see.
    fn visibility_filter(&self, caller: &HubCaller) -> (String, Vec<SqlValue>) {
        let mut values = Vec::new();
        let topics = Self::topic_condition(caller, &mut values);
        let addresses = self.inbox_addresses(caller);
        let marks = vec!["?"; addresses.len()].join(", ");
        values.extend(addresses.into_iter().map(SqlValue::Text));
        let mut participant = format!(
            "EXISTS (SELECT 1 FROM participants x WHERE x.thread = t.id AND (x.address IN ({marks})"
        );
        if caller.human.is_none() {
            participant.push_str(" OR x.address LIKE ?");
            values.push(SqlValue::Text(format!("session:%/{}", caller.grant_key)));
            participant.push_str(&Self::principal_condition(caller, &mut values));
        }
        participant.push_str("))");
        (format!("(({topics}) OR {participant})"), values)
    }

    /// Whether the caller reads every direct thread: an operator, or any
    /// grant on a hub with `open_reading`.
    pub(crate) fn reads_every_thread(&self, caller: &HubCaller) -> bool {
        self.is_operator_caller(caller) || (self.config.open_reading && caller.human.is_none())
    }

    /// `(condition on t, values)`: threads the caller may list and read.
    /// Besides the threads it may see, an operator (and, with
    /// `open_reading`, every grant) reads every direct thread (and every
    /// thread of a topic its profile reads), but only reads them: posting,
    /// answering, subscribing and the inbox follow
    /// [`Self::visibility_filter`].
    fn readable_filter(&self, caller: &HubCaller) -> (String, Vec<SqlValue>) {
        let (visible, values) = self.visibility_filter(caller);
        if self.reads_every_thread(caller) {
            return (format!("({visible} OR t.topic IS NULL)"), values);
        }
        (visible, values)
    }

    /// Whether the caller reads thread `thread_id` only through the
    /// operator view (or open reading).
    pub(crate) fn read_only(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        thread_id: &str,
    ) -> Result<bool, HubError> {
        if !self.reads_every_thread(caller) {
            return Ok(false);
        }
        let (visible, mut values) = self.visibility_filter(caller);
        values.push(SqlValue::Text(thread_id.to_string()));
        let visible: bool = connection
            .query_row(
                &format!("SELECT EXISTS (SELECT 1 FROM threads t WHERE {visible} AND t.id = ?)"),
                params_from_iter(values.iter()),
                |row| row.get(0),
            )
            .map_err(sql)?;
        Ok(!visible)
    }

    /// ` OR <x.address is a grant acting as the caller's principal>`: an
    /// operator's rebind (§3.1) lets a new grant see its old grant's threads.
    fn principal_condition(caller: &HubCaller, values: &mut Vec<SqlValue>) -> String {
        Self::principal_condition_on("x.address", caller, values)
    }

    fn principal_condition_on(
        column: &str,
        caller: &HubCaller,
        values: &mut Vec<SqlValue>,
    ) -> String {
        let principal =
            "IFNULL((SELECT c.principal FROM principals c WHERE c.grant_key = ?), 'grant:' || ?)";
        for _ in 0..2 {
            values.push(SqlValue::Text(caller.grant_key.clone()));
            values.push(SqlValue::Text(caller.grant_key.clone()));
        }
        format!(
            " OR {column} = {principal} OR {column} IN (SELECT 'grant:' || b.grant_key FROM principals b WHERE b.principal = {principal})"
        )
    }

    /// `(condition on p and t, values)`: unread inbox posts after `position`,
    /// and before `hold`, the first answer still inside its retract window
    /// (an answer that may be taken back wakes nobody yet). Answers taken
    /// back are left out.
    fn inbox_filter(
        &self,
        caller: &HubCaller,
        position: u64,
        hold: Option<u64>,
        reads: ThreadReads,
    ) -> (String, Vec<SqlValue>) {
        let mut values = vec![SqlValue::Integer(
            i64::try_from(position).unwrap_or(i64::MAX),
        )];
        let mut conditions = vec![
            "p.seq > ?".to_string(),
            "p.answer_retracted = 0".to_string(),
        ];
        if let Some(hold) = hold {
            conditions.push("p.seq < ?".to_string());
            values.push(SqlValue::Integer(i64::try_from(hold).unwrap_or(i64::MAX)));
        }
        if reads == ThreadReads::Apply {
            // Posts of a thread the caller read through them (`mark_thread_read`).
            conditions.push(
                "NOT EXISTS (SELECT 1 FROM thread_positions r
                    WHERE r.reader = ? AND r.thread = p.thread AND r.position >= p.seq)"
                    .to_string(),
            );
            values.push(SqlValue::Text(caller.reader()));
        }
        // A delayed post in a thread the caller started for itself (its
        // grant, session or a role it holds) is a timer: it reaches the
        // caller's inbox when due, although the caller sent it. "For
        // itself" is by key: every participant the thread started with is
        // the caller's.
        let timer = {
            let mut own = Vec::new();
            let mine = self.mine_condition("y.address", caller, &mut own);
            (
                format!(
                    "(EXISTS (SELECT 1 FROM scheduled sc WHERE sc.post_id = p.id)
                      AND NOT EXISTS (SELECT 1 FROM participants y
                        WHERE y.thread = p.thread AND y.since <= t.created_seq AND NOT ({mine})))"
                ),
                own,
            )
        };
        if let Some(human) = &caller.human {
            conditions.push(format!("(IFNULL(p.sender_human, '') <> ? OR {})", timer.0));
            values.push(SqlValue::Text(human.clone()));
        } else {
            // Own posts: this session's, and those of other grants acting
            // as the same principal (§3.1).
            conditions.push(format!(
                "(NOT (p.sender_human IS NULL AND ((p.sender_key = ? AND IFNULL(p.sender_session, '') = ?)
                    OR (p.sender_key <> ?
                        AND IFNULL((SELECT b.principal FROM principals b WHERE b.grant_key = p.sender_key), 'grant:' || p.sender_key)
                          = IFNULL((SELECT c.principal FROM principals c WHERE c.grant_key = ?), 'grant:' || ?))))
                 OR {})",
                timer.0
            ));
            values.push(SqlValue::Text(caller.grant_key.clone()));
            values.push(SqlValue::Text(caller.session.clone().unwrap_or_default()));
            for _ in 0..3 {
                values.push(SqlValue::Text(caller.grant_key.clone()));
            }
        }
        values.extend(timer.1);
        let addresses = self.inbox_addresses(caller);
        let marks = vec!["?"; addresses.len()].join(", ");
        values.extend(addresses.into_iter().map(SqlValue::Text));
        let principal = if caller.human.is_none() {
            Self::principal_condition(caller, &mut values)
        } else {
            String::new()
        };
        let participant = format!(
            "EXISTS (SELECT 1 FROM participants x WHERE x.thread = p.thread AND p.seq >= x.since AND (x.address IN ({marks}){principal}))"
        );
        // Or a subscription brings the post, in a thread the caller may see.
        let owners = caller.owners();
        let owner_marks = vec!["?"; owners.len()].join(", ");
        values.extend(owners.into_iter().map(SqlValue::Text));
        let (visible, visible_values) = self.visibility_filter(caller);
        values.extend(visible_values);
        conditions.push(format!(
            "({participant} OR (EXISTS (SELECT 1 FROM subscriptions s
                JOIN subscription_terms st ON st.subscription = s.id
                WHERE s.owner IN ({owner_marks}) AND p.seq > s.since AND (
                    (st.kind = 'topic' AND st.value = t.topic)
                    OR (st.kind = 'thread' AND st.value = p.thread)
                    OR (st.kind = 'principal' AND st.value IN (
                        'grant:' || p.sender_key,
                        'human:' || IFNULL(p.sender_human, ''),
                        'session:' || IFNULL(p.sender_session, '') || '/' || p.sender_key))))
             AND {visible}))"
        ));
        let mut topic_values = Vec::new();
        let topics = Self::topic_condition(caller, &mut topic_values);
        conditions.push(format!("(t.topic IS NULL OR {topics})"));
        values.extend(topic_values);
        (conditions.join(" AND "), values)
    }

    fn visible_thread(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        thread_id: &str,
    ) -> Result<IndexedThread, HubError> {
        let filter = self.visibility_filter(caller);
        Self::thread_in(connection, filter, thread_id).map_err(|error| {
            // A thread the caller reads only through the operator view or
            // open reading: say so instead of calling it missing.
            if self.reads_every_thread(caller)
                && Self::thread_in(connection, self.readable_filter(caller), thread_id).is_ok()
            {
                HubError::PermissionDenied(format!(
                    "this connection reads thread `{thread_id}` read-only: it takes no part in it, so it may not post, answer or subscribe there; start a new thread to its participants instead"
                ))
            } else {
                error
            }
        })
    }

    /// A thread the caller may read: [`Self::readable_filter`].
    fn readable_thread(
        &self,
        connection: &Connection,
        caller: &HubCaller,
        thread_id: &str,
    ) -> Result<IndexedThread, HubError> {
        let filter = self.readable_filter(caller);
        Self::thread_in(connection, filter, thread_id)
    }

    fn thread_in(
        connection: &Connection,
        (visible, mut values): (String, Vec<SqlValue>),
        thread_id: &str,
    ) -> Result<IndexedThread, HubError> {
        let not_found = || {
            HubError::argument(
                "thread",
                format!("no thread `{thread_id}` visible to this connection"),
            )
        };
        values.push(SqlValue::Text(thread_id.to_string()));
        let mut thread = connection
            .query_row(
                &format!("SELECT t.* FROM threads t WHERE {visible} AND t.id = ?"),
                params_from_iter(values.iter()),
                thread_from_row,
            )
            .optional()
            .map_err(sql)?
            .ok_or_else(not_found)?;
        thread.participants = participants(connection, &thread.id)?;
        Ok(thread)
    }

    fn thread_view(connection: &Connection, thread_id: &str) -> Result<ThreadView, HubError> {
        let mut thread = connection
            .query_row(
                "SELECT * FROM threads WHERE id = ?1",
                [thread_id],
                thread_from_row,
            )
            .map_err(sql)?;
        thread.participants = participants(connection, thread_id)?;
        Ok(thread_view(thread))
    }
}

/// An inbox or feed item from a row of posts joined with their threads.
pub(crate) fn inbox_item_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<InboxItem> {
    let task: Option<String> = row.get("thread_task")?;
    let topic: Option<String> = row.get("thread_topic")?;
    let started_for: String = row.get("thread_for")?;
    let starter: Option<String> = row.get("thread_starter")?;
    Ok(InboxItem {
        thread_project: row.get("thread_project")?,
        thread_type: row
            .get::<_, Option<String>>("thread_type")?
            .unwrap_or_else(chat_type),
        audience: audience_of(&started_for, topic.as_deref()),
        started_for,
        starter: starter
            .and_then(|json| serde_json::from_str::<Sender>(&json).ok())
            .as_ref()
            .map(SenderView::from),
        post: post_from_row(row)?.into(),
        thread_title: row.get("thread_title")?,
        topic,
        thread_state: row.get("thread_state")?,
        task: task.as_ref().map(|_| TaskRefView::hidden()),
        task_slug: task.map(|slug| {
            (
                slug,
                row.get::<_, Option<String>>("thread_task_at")
                    .ok()
                    .flatten()
                    .unwrap_or_default(),
            )
        }),
    })
}

/// The stream position at which a settled ask reached its state.
fn ask_position(ask: &AskView) -> u64 {
    ask.state_position
}

fn thread_view(thread: IndexedThread) -> ThreadView {
    let thread_type = thread.thread_type.unwrap_or_else(chat_type);
    ThreadView {
        audience: audience_of(&thread.started_for, thread.topic.as_deref()),
        id: thread.id,
        topic: thread.topic,
        title: thread.title,
        started_for: thread.started_for,
        state: thread.state,
        posts: thread.posts,
        participants: thread.participants,
        created_at: thread.created_at,
        updated_at: thread.updated_at,
        last_position: thread.last_seq,
        task: thread.task.as_ref().map(|_| TaskRefView::hidden()),
        task_slug: thread.task,
        read_only: false,
        project: thread.project.clone(),
        project_own: thread.project,
        shown_type: thread_type.clone(),
        thread_type,
        report_kind: None,
        pinned: thread.pinned,
        archived: thread.archived_by.is_some(),
        archived_by: thread.archived_by,
        starter: thread.starter.as_ref().map(SenderView::from),
        waiting_on: None,
        waiting_on_me: false,
        no_owner: false,
    }
}

/// Participant keys of a thread, with grant keys shown as `grant:<name>`.
fn participants(connection: &Connection, thread_id: &str) -> Result<Vec<String>, HubError> {
    let mut statement = connection
        .prepare("SELECT address FROM participants WHERE thread = ?1 ORDER BY address")
        .map_err(sql)?;
    let keys = statement
        .query_map([thread_id], |row| row.get::<_, String>(0))
        .map_err(sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql)?;
    let names: BTreeMap<String, String> = {
        let mut statement = connection
            .prepare("SELECT grant_key, name FROM grant_names")
            .map_err(sql)?;
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(sql)?
            .collect::<Result<BTreeMap<_, _>, _>>()
            .map_err(sql)?;
        rows
    };
    let display = |key: &str| names.get(key).cloned().unwrap_or_else(|| key.to_string());
    let mut shown: BTreeSet<String> = BTreeSet::new();
    for address in keys {
        let text = if let Some(key) = address.strip_prefix("grant:") {
            format!("grant:{}", display(key))
        } else if let Some(rest) = address.strip_prefix("session:") {
            match rest.split_once('/') {
                Some((label, key)) => format!("session:{label}/{}", display(key)),
                None => address.clone(),
            }
        } else if let Some(role) = address.strip_prefix("role:") {
            format!("@{role}")
        } else {
            address.clone()
        };
        shown.insert(text);
    }
    Ok(shown.into_iter().collect())
}

/// A topic name with or without the `topic:` prefix of its address.
pub(crate) fn bare_topic(topic: &str) -> &str {
    topic.strip_prefix("topic:").unwrap_or(topic)
}

fn post_by_id(connection: &Connection, id: &str) -> Result<IndexedPost, HubError> {
    connection
        .query_row("SELECT * FROM posts WHERE id = ?1", [id], post_from_row)
        .optional()
        .map_err(sql)?
        .ok_or_else(|| HubError::NotFound(format!("no post `{id}`")))
}

/// How many posts of `key`'s (matching the `posts` condition `extra`, and
/// waiting delayed ones matching `pending`) fall within an hour of `at`,
/// either side (strictly), and the first time after `at` at which fewer than
/// `limit` do. Delayed posts still waiting count as sent: otherwise
/// scheduling them would get past every limit. Ones due far off count only
/// near their due time, so one due later may keep the window full after
/// the earliest post leaves it.
fn rate_count(
    connection: &Connection,
    key: &str,
    at: jiff::Timestamp,
    extra: &str,
    pending: &str,
    limit: u32,
) -> Result<(u64, String), HubError> {
    let hour = jiff::SignedDuration::from_hours(1);
    let from = format_time(at.checked_sub(hour).unwrap_or(jiff::Timestamp::UNIX_EPOCH));
    let mut statement = connection
        .prepare(&format!(
            "SELECT time FROM posts
             WHERE sender_key = ?1 AND time > ?2 {extra}
             UNION ALL
             SELECT s.due FROM scheduled s
             WHERE s.sender_key = ?1 AND s.due > ?2
               AND s.cancelled_at IS NULL
               AND NOT EXISTS (SELECT 1 FROM posts q WHERE q.id = s.post_id)
               AND EXISTS (SELECT 1 FROM json_each(s.records) r
                           WHERE json_extract(r.value, '$.type') = ?3 {pending})"
        ))
        .map_err(sql)?;
    let mut times: Vec<jiff::Timestamp> = statement
        .query_map(params![key, from, TYPE_POST_CREATED], |row| {
            row.get::<_, String>(0)
        })
        .map_err(sql)?
        .filter_map(|time| time.ok()?.parse().ok())
        .collect();
    times.sort_unstable();
    // Posts within an hour of `t`, either side (`(t - 1h, t + 1h)`).
    let within = |t: jiff::Timestamp| -> u64 {
        let low = t.checked_sub(hour).unwrap_or(jiff::Timestamp::UNIX_EPOCH);
        let high = t.checked_add(hour).unwrap_or(jiff::Timestamp::MAX);
        times
            .iter()
            .filter(|time| **time > low && **time < high)
            .count() as u64
    };
    let count = within(at);
    // The count drops only when a post leaves the window, an hour after
    // it: the first such moment below the limit.
    let retry = times
        .iter()
        .filter_map(|time| time.checked_add(hour).ok())
        .filter(|leaves| *leaves > at)
        .find(|leaves| within(*leaves) < u64::from(limit))
        .unwrap_or(at);
    Ok((count, format_time(retry)))
}

fn grant_key_by_name(connection: &Connection, name: &str) -> Result<String, HubError> {
    let key: Option<String> = connection
        .query_row(
            "SELECT grant_key FROM grant_names WHERE name = ?1 AND revoked = 0
             ORDER BY rowid DESC LIMIT 1",
            [name],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql)?;
    key.ok_or_else(|| {
        HubError::argument(
            "to",
            format!("no grant named `{name}` has used this hub yet"),
        )
    })
}

fn grant_name_record(
    connection: &Connection,
    grant_key: &str,
    name: &str,
    now: jiff::Timestamp,
) -> Result<Option<HubRecord>, HubError> {
    let known: Option<String> = connection
        .query_row(
            "SELECT name FROM grant_names WHERE grant_key = ?1",
            [grant_key],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql)?;
    if known.as_deref() == Some(name) {
        return Ok(None);
    }
    HubRecord::new(
        TYPE_GRANT_NAMED,
        None,
        &GrantNamedData {
            grant_key: grant_key.to_string(),
            name: name.to_string(),
        },
        now,
    )
    .map(Some)
}

/// A choice label that could pass for a permission verdict (`yes`, `no
/// <id>`, ...) or for the bot's own buttons; such labels are refused.
fn reserved_choice(label: &str) -> bool {
    let lower = label.to_lowercase();
    let first = lower.split_whitespace().next().unwrap_or_default();
    matches!(
        first,
        "yes" | "y" | "no" | "n" | "allow" | "always" | "deny" | "approve" | "reject"
    ) || matches!(
        lower.as_str(),
        "open"
            | "resolve"
            | "reopen"
            | "mute"
            | "undo"
            | "remind me"
            | "post"
            | "discard"
            | "answer"
            | "read"
            | "mark all read"
    )
}

fn validate_choices(request: &PostRequest) -> Result<(), HubError> {
    if request.choices.is_empty() {
        return Ok(());
    }
    if !request.expects_reply {
        return Err(HubError::argument(
            "choices",
            "choices are offered on a question: set `expects_reply`",
        ));
    }
    if request.answer.is_some() {
        return Err(HubError::argument("choices", "an answer offers no choices"));
    }
    if request.choices.len() > MAX_CHOICES {
        return Err(HubError::argument(
            "choices",
            format!("at most {MAX_CHOICES} choices"),
        ));
    }
    let mut seen = BTreeSet::new();
    for choice in &request.choices {
        let label = choice.trim();
        if label.is_empty()
            || label.chars().count() > MAX_CHOICE_CHARS
            || sanitize_title(label) != label
        {
            return Err(HubError::argument(
                "choices",
                format!(
                    "`{label}` is not a choice: use 1–{MAX_CHOICE_CHARS} characters on one line"
                ),
            ));
        }
        if reserved_choice(label) {
            return Err(HubError::argument(
                "choices",
                format!("`{label}` reads as a permission verdict or a button of the bot; choices never approve anything, so name the option instead"),
            ));
        }
        if !seen.insert(label.to_lowercase()) {
            return Err(HubError::argument(
                "choices",
                format!("`{label}` is offered twice"),
            ));
        }
    }
    Ok(())
}

fn validate_post(request: &PostRequest) -> Result<(), HubError> {
    if request.ask.is_some() && (!request.choices.is_empty() || request.expects_reply) {
        return Err(HubError::argument(
            "choices",
            "an ask carries its own choices; leave out `choices` and `expects_reply`",
        ));
    }
    validate_choices(request)?;
    if request.body.trim().is_empty() && request.resolve.is_none() {
        return Err(HubError::argument("body", "a post needs a body"));
    }
    if request.body.len() > MAX_BODY_BYTES {
        return Err(HubError::argument(
            "body",
            format!(
                "the body has {} bytes; a post may have at most {MAX_BODY_BYTES}",
                request.body.len()
            ),
        ));
    }
    if request.attachments.len() > blobs::MAX_ATTACHMENTS {
        return Err(HubError::argument(
            "attachments",
            format!("at most {} attachments", blobs::MAX_ATTACHMENTS),
        ));
    }
    if request.refs.len() > MAX_REFS {
        return Err(HubError::argument(
            "refs",
            format!("at most {MAX_REFS} references"),
        ));
    }
    if let Some(key) = &request.idempotency_key {
        if key.is_empty() || key.len() > MAX_IDEMPOTENCY_KEY {
            return Err(HubError::argument(
                "idempotency_key",
                format!("use 1–{MAX_IDEMPOTENCY_KEY} bytes"),
            ));
        }
    }
    if let Some(title) = &request.title {
        if sanitize_title(title).is_empty() {
            return Err(HubError::argument("title", "a title may not be empty"));
        }
        if request.thread.is_some() {
            return Err(HubError::argument(
                "title",
                "only a post that starts a thread has a title",
            ));
        }
    }
    Ok(())
}

/// The longest a post may be delayed.
pub const MAX_POST_DELAY_DAYS: i64 = 30;

/// When a delayed post is due: `None` to post now (no `not_before`, or a
/// time that has passed).
fn not_before(
    request: &PostRequest,
    now: jiff::Timestamp,
) -> Result<Option<jiff::Timestamp>, HubError> {
    let Some(text) = request.not_before.as_deref().map(str::trim) else {
        return Ok(None);
    };
    let due = if let Ok(time) = text.parse::<jiff::Timestamp>() {
        time
    } else {
        let millis = vulcan_core::expression::functions::parse_duration_string(text)
            .filter(|millis| *millis >= 0)
            .ok_or_else(|| {
                HubError::argument(
                    "not_before",
                    format!("`{text}` is neither an RFC 3339 time nor a duration such as 2h"),
                )
            })?;
        now.saturating_add(jiff::SignedDuration::from_millis(millis))
            .map_err(|error| HubError::argument("not_before", error.to_string()))?
    };
    let latest = now
        .saturating_add(jiff::SignedDuration::from_hours(MAX_POST_DELAY_DAYS * 24))
        .map_err(|error| HubError::Internal(error.to_string()))?;
    if due > latest {
        return Err(HubError::argument(
            "not_before",
            format!("a post may be delayed at most {MAX_POST_DELAY_DAYS} days; use a task note with a reminder"),
        ));
    }
    Ok((due > now).then_some(due))
}

fn request_digest(request: &PostRequest) -> String {
    let bytes = serde_json::to_vec(request).unwrap_or_default();
    let digest = Sha256::digest(bytes);
    digest.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

fn title_from_body(body: &str) -> String {
    body.lines()
        .map(|line| sanitize_title(line.trim().trim_start_matches('#')))
        .find(|line| !line.is_empty())
        .unwrap_or_else(|| "(untitled)".to_string())
}

/// A thread title as one display line: control characters (newlines
/// included) and bidirectional formatting characters removed, whitespace
/// runs collapsed to one space, so a title can never forge a second line
/// or reorder the text around it where it is shown.
#[must_use]
pub fn sanitize_title(text: &str) -> String {
    let bidi = |character: char| {
        matches!(
            character,
            '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        )
    };
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for character in text.chars() {
        if bidi(character) {
            continue;
        }
        if character.is_whitespace() || character.is_control() {
            space = !out.is_empty();
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(character);
    }
    out
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut shortened: String = text.chars().take(max.saturating_sub(1)).collect();
    shortened.push('…');
    shortened
}

/// The vault's device-local hub directory.
pub fn hub_directory(paths: &VaultPaths) -> Result<PathBuf, HubError> {
    paths
        .operational_state_dir()
        .map(|directory| directory.join("hub"))
        .map_err(|error| HubError::Store(error.to_string()))
}

#[cfg(test)]
mod tests;
