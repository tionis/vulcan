//! One way to call a hub, local or remote: the CLI and the hub tools of a
//! local MCP server use [`HubClient`] so that `[hub.remote]` (or
//! `--remote`) changes where a call goes and nothing else.

use serde_json::{json, Value};

use super::address::Address;
use super::{
    AddressView, AnswerInput, AskFilter, AskList, AskOutcome, AskRequest, AskView, BlobDescriptor,
    Hub, HubCaller, HubError, HubSummary, InboxPage, InboxThreads, PostOutcome, PostPlan,
    PostRequest, RemoteHub, RoleView, SubscribeRequest, SubscriptionList, ThreadList, ThreadPage,
    ThreadStateFilter, ThreadTail, TopicView,
};

/// A hub and who calls it.
pub enum HubClient {
    /// This device's hub, called as `caller`.
    Local { hub: Box<Hub>, caller: HubCaller },
    /// A hub on a Vulcan MCP listener: the token names the caller, and
    /// `session` is the self-declared session label.
    Remote {
        hub: RemoteHub,
        session: Option<String>,
    },
}

impl HubClient {
    /// Asks something of a person, role or grant.
    pub fn ask(&self, request: &AskRequest) -> Result<AskOutcome, HubError> {
        match self {
            Self::Local { hub, caller } => hub.ask(caller, request, jiff::Timestamp::now()),
            Self::Remote { hub, session } => hub.ask(session.as_deref(), request),
        }
    }

    /// Asks waiting for the caller, or (`mine`) the caller's own.
    pub fn asks(&self, mine: bool) -> Result<AskList, HubError> {
        match self {
            Self::Local { hub, caller } => hub.asks(
                caller,
                if mine {
                    AskFilter::Mine
                } else {
                    AskFilter::NeedsMe
                },
                jiff::Timestamp::now(),
            ),
            Self::Remote { hub, session } => hub.asks(session.as_deref(), mine),
        }
    }

    pub fn ask_detail(&self, id: &str) -> Result<AskView, HubError> {
        match self {
            Self::Local { hub, caller } => hub.ask_detail(caller, id, jiff::Timestamp::now()),
            Self::Remote { hub, session } => hub.ask_detail(session.as_deref(), id),
        }
    }

    pub fn answer_ask(&self, id: &str, answer: &AnswerInput) -> Result<AskOutcome, HubError> {
        match self {
            Self::Local { hub, caller } => {
                hub.answer_ask(caller, id, answer, jiff::Timestamp::now())
            }
            Self::Remote { hub, session } => hub.answer_ask(session.as_deref(), id, answer),
        }
    }

    /// Takes the caller's answer back within its 5 seconds.
    pub fn retract_answer(&self, id: &str) -> Result<AskView, HubError> {
        match self {
            Self::Local { hub, caller } => hub.retract_answer(caller, id, jiff::Timestamp::now()),
            Self::Remote { hub, session } => {
                ask_of(hub.ask_action(session.as_deref(), id, "retract", json!({}))?)
            }
        }
    }

    /// Withdraws the caller's ask (or records `not_applied` on an answered
    /// one).
    pub fn withdraw_ask(&self, id: &str, reason: Option<&str>) -> Result<AskView, HubError> {
        match self {
            Self::Local { hub, caller } => {
                hub.withdraw_ask(caller, id, reason, jiff::Timestamp::now())
            }
            Self::Remote { hub, session } => ask_of(hub.ask_action(
                session.as_deref(),
                id,
                "withdraw",
                json!({ "reason": reason }),
            )?),
        }
    }

    /// Records what the caller did with an answer.
    pub fn record_outcome(
        &self,
        id: &str,
        outcome: &str,
        reason: Option<&str>,
    ) -> Result<AskView, HubError> {
        match self {
            Self::Local { hub, caller } => {
                hub.record_outcome(caller, id, outcome, reason, jiff::Timestamp::now())
            }
            Self::Remote { hub, session } => ask_of(hub.ask_action(
                session.as_deref(),
                id,
                "outcome",
                json!({ "outcome": outcome, "reason": reason }),
            )?),
        }
    }

    /// Forwards an ask to another address.
    pub fn forward_ask(&self, id: &str, to: &Address) -> Result<AskOutcome, HubError> {
        match self {
            Self::Local { hub, caller } => hub.forward_ask(caller, id, to, jiff::Timestamp::now()),
            Self::Remote { hub, session } => {
                let value = hub.ask_action(
                    session.as_deref(),
                    id,
                    "forward",
                    json!({ "to": to.to_string() }),
                )?;
                serde_json::from_value(value)
                    .map_err(|error| HubError::Internal(format!("remote hub: {error}")))
            }
        }
    }

    /// Whether calls go to a remote hub.
    #[must_use]
    pub fn is_remote(&self) -> bool {
        matches!(self, Self::Remote { .. })
    }

    pub fn topics(&self) -> Result<Vec<TopicView>, HubError> {
        match self {
            Self::Local { hub, caller } => Ok(hub.topics(caller)),
            Self::Remote { hub, session } => hub.topics(session.as_deref()),
        }
    }

    pub fn roles(&self) -> Result<Vec<RoleView>, HubError> {
        match self {
            Self::Local { hub, caller } => Ok(hub.roles(caller)),
            Self::Remote { hub, session } => hub.roles(session.as_deref()),
        }
    }

    /// Roles, topics and people the caller may post to.
    pub fn addresses(&self) -> Result<Vec<AddressView>, HubError> {
        match self {
            Self::Local { hub, caller } => Ok(hub.addresses(caller)),
            Self::Remote { hub, session } => hub.addresses(session.as_deref()),
        }
    }

    /// The caller's unread posts grouped by thread; marks nothing read.
    pub fn inbox_threads(&self, limit: usize) -> Result<InboxThreads, HubError> {
        match self {
            Self::Local { hub, caller } => hub.inbox_threads(caller, limit, jiff::Timestamp::now()),
            Self::Remote { hub, session } => hub.inbox_threads(session.as_deref(), limit),
        }
    }

    /// The newest `limit` posts of a thread.
    pub fn thread_tail(&self, thread: &str, limit: usize) -> Result<ThreadTail, HubError> {
        match self {
            Self::Local { hub, caller } => {
                hub.thread_tail(caller, thread, limit, jiff::Timestamp::now())
            }
            Self::Remote { hub, session } => hub.thread_tail(session.as_deref(), thread, limit),
        }
    }

    /// Unread posts, open questions and scheduled posts.
    pub fn summary(&self) -> Result<HubSummary, HubError> {
        match self {
            Self::Local { hub, caller } => hub.summary(caller, jiff::Timestamp::now()),
            Self::Remote { hub, session } => hub.summary(session.as_deref()),
        }
    }

    pub fn inbox(
        &self,
        mark_read_through: Option<u64>,
        limit: usize,
    ) -> Result<InboxPage, HubError> {
        match self {
            Self::Local { hub, caller } => {
                hub.inbox(caller, mark_read_through, limit, jiff::Timestamp::now())
            }
            Self::Remote { hub, session } => {
                hub.inbox(session.as_deref(), mark_read_through, limit)
            }
        }
    }

    /// The caller's delayed posts not yet delivered (everyone's, for an
    /// operator).
    pub fn scheduled(&self) -> Result<super::scheduled::ScheduledList, HubError> {
        match self {
            Self::Local { hub, caller } => hub.scheduled_posts(caller, jiff::Timestamp::now()),
            Self::Remote { hub, session } => hub.scheduled(session.as_deref()),
        }
    }

    /// Calls off a delayed post.
    pub fn cancel_scheduled(&self, post: &str) -> Result<PostOutcome, HubError> {
        match self {
            Self::Local { hub, caller } => {
                hub.cancel_scheduled(caller, post, jiff::Timestamp::now())
            }
            Self::Remote { hub, session } => hub.cancel_scheduled(session.as_deref(), post),
        }
    }

    /// The caller's feed after `after`: what wakes it, as by a doorbell or
    /// channel; reads nothing.
    pub fn feed(&self, after: u64, limit: usize) -> Result<super::FeedPage, HubError> {
        match self {
            Self::Local { hub, caller } => hub.feed(caller, after, limit, jiff::Timestamp::now()),
            Self::Remote { hub, session } => hub.feed(session.as_deref(), after, limit),
        }
    }

    /// Open `expects_reply` posts and asks waiting on the caller's reply,
    /// read or not; marks nothing read.
    pub fn awaiting_reply(&self, limit: usize) -> Result<super::AwaitingReply, HubError> {
        match self {
            Self::Local { hub, caller } => {
                hub.awaiting_reply(caller, limit, jiff::Timestamp::now())
            }
            Self::Remote { hub, session } => hub.awaiting_reply(session.as_deref(), limit),
        }
    }

    pub fn unread(&self) -> Result<u64, HubError> {
        match self {
            Self::Local { hub, caller } => hub.unread(caller, jiff::Timestamp::now()),
            Self::Remote { hub, session } => hub.unread(session.as_deref()),
        }
    }

    pub fn thread(
        &self,
        id: &str,
        after: Option<u64>,
        limit: usize,
    ) -> Result<ThreadPage, HubError> {
        match self {
            Self::Local { hub, caller } => {
                hub.thread(caller, id, after, limit, jiff::Timestamp::now())
            }
            Self::Remote { hub, session } => hub.thread(session.as_deref(), id, after, limit),
        }
    }

    pub fn threads(
        &self,
        topic: Option<&str>,
        state: ThreadStateFilter,
        before: Option<u64>,
        limit: usize,
    ) -> Result<ThreadList, HubError> {
        match self {
            Self::Local { hub, caller } => {
                hub.threads(caller, topic, state, before, limit, jiff::Timestamp::now())
            }
            Self::Remote { hub, session } => {
                hub.threads(session.as_deref(), topic, state, before, limit)
            }
        }
    }

    /// Threads matching `query`: by project and archive as well.
    pub fn thread_rows(&self, query: &super::ThreadQuery) -> Result<ThreadList, HubError> {
        match self {
            Self::Local { hub, caller } => hub.thread_rows(caller, query, jiff::Timestamp::now()),
            Self::Remote { hub, session } => hub.thread_rows(session.as_deref(), query),
        }
    }

    /// Changes a thread's project, type, title, archive or pin
    /// (`docs/specs/hub-rethink.md` §4.1).
    pub fn set_thread_meta(
        &self,
        thread: &str,
        fields: &super::ThreadMetaFields,
        dry_run: bool,
    ) -> Result<super::ThreadMetaOutcome, HubError> {
        match self {
            Self::Local { hub, caller } => {
                hub.set_thread_meta(caller, thread, fields, dry_run, jiff::Timestamp::now())
            }
            Self::Remote { hub, session } => {
                hub.set_thread_meta(session.as_deref(), thread, fields, dry_run)
            }
        }
    }

    pub fn post(&self, request: &PostRequest) -> Result<PostOutcome, HubError> {
        match self {
            Self::Local { hub, caller } => hub.post(caller, request, jiff::Timestamp::now()),
            Self::Remote { hub, session } => hub.post(session.as_deref(), request),
        }
    }

    /// The threads that reference task `slug`, newest first, with asks.
    pub fn task_threads(&self, slug: &str) -> Result<super::TaskThreads, HubError> {
        match self {
            Self::Local { hub, caller } => hub.task_threads(caller, slug, jiff::Timestamp::now()),
            Self::Remote { hub, session } => hub.task_threads(session.as_deref(), slug),
        }
    }

    /// Sets (or with `None` clears) a thread's task reference.
    pub fn set_thread_task(
        &self,
        thread: &str,
        task: Option<&str>,
    ) -> Result<super::ThreadView, HubError> {
        match self {
            Self::Local { hub, caller } => {
                hub.set_thread_task(caller, thread, task, jiff::Timestamp::now())
            }
            Self::Remote { hub, session } => hub.set_thread_task(session.as_deref(), thread, task),
        }
    }

    /// The thread a log line about `slug` would be posted to
    /// ([`Hub::task_post_target`](super::Hub::task_post_target)): checked
    /// before the line is written, so a call that must name a thread writes
    /// nothing.
    pub fn task_post_target(
        &self,
        slug: &str,
        thread: Option<&str>,
    ) -> Result<Option<super::ThreadView>, HubError> {
        super::tasks::pick_log_thread(self.task_threads(slug)?, slug, thread)
    }

    /// Posts `text` as a log line to the task's thread; `None` when no
    /// thread qualifies. The hub picks the thread again.
    pub fn post_task_log(
        &self,
        slug: &str,
        text: &str,
        thread: Option<&str>,
    ) -> Result<Option<PostOutcome>, HubError> {
        match self {
            Self::Local { hub, caller } => {
                hub.task_log_post(caller, slug, text, thread, jiff::Timestamp::now())
            }
            Self::Remote { hub, session } => {
                hub.task_log_post(session.as_deref(), slug, text, thread)
            }
        }
    }

    /// A person's tap on one of a question's choices.
    pub fn answer(&self, thread: &str, post: &str, choice: &str) -> Result<PostOutcome, HubError> {
        match self {
            Self::Local { hub, caller } => {
                hub.answer(caller, thread, post, choice, jiff::Timestamp::now())
            }
            Self::Remote { hub, session } => hub.answer(session.as_deref(), thread, post, choice),
        }
    }

    pub fn check_post(&self, request: &PostRequest) -> Result<PostPlan, HubError> {
        match self {
            Self::Local { hub, caller } => hub.check_post(caller, request, jiff::Timestamp::now()),
            Self::Remote { hub, session } => hub.check_post(session.as_deref(), request),
        }
    }

    pub fn subscribe(&self, request: &SubscribeRequest) -> Result<SubscriptionList, HubError> {
        match self {
            Self::Local { hub, caller } => hub.subscribe(caller, request, jiff::Timestamp::now()),
            Self::Remote { hub, session } => hub.subscribe(session.as_deref(), request),
        }
    }

    pub fn upload(
        &self,
        bytes: &[u8],
        media_type: &str,
        name: Option<&str>,
    ) -> Result<BlobDescriptor, HubError> {
        match self {
            Self::Local { hub, caller } => {
                hub.upload(caller, bytes, media_type, name, jiff::Timestamp::now())
            }
            Self::Remote { hub, session } => {
                hub.upload(session.as_deref(), bytes, media_type, name)
            }
        }
    }
}

/// The ask of an API answer `{"ask": …}`.
fn ask_of(mut value: Value) -> Result<AskView, HubError> {
    serde_json::from_value(value["ask"].take())
        .map_err(|error| HubError::Internal(format!("remote hub: {error}")))
}
