//! One way to call a hub, local or remote: the CLI and the hub tools of a
//! local MCP server use [`HubClient`] so that `[hub.remote]` (or
//! `--remote`) changes where a call goes and nothing else.

use super::{
    AddressView, BlobDescriptor, Hub, HubCaller, HubError, HubSummary, InboxPage, InboxThreads,
    PostOutcome, PostPlan, PostRequest, RemoteHub, RoleView, SubscribeRequest, SubscriptionList,
    ThreadList, ThreadPage, ThreadStateFilter, ThreadTail, TopicView,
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

    pub fn post(&self, request: &PostRequest) -> Result<PostOutcome, HubError> {
        match self {
            Self::Local { hub, caller } => hub.post(caller, request, jiff::Timestamp::now()),
            Self::Remote { hub, session } => hub.post(session.as_deref(), request),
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
