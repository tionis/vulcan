//! A hub on a Vulcan MCP listener, used through its JSON API
//! (`<endpoint>/hub/api`, see [`super::api`]) with a bearer token.
//!
//! `vulcan hub`, the hub tools of a local `vulcan mcp`, and `vulcan hub
//! channel` use it when `--remote` or `[hub.remote]` is set. The remote
//! stamps every post's sender from the token, so a client cannot post as
//! anyone else; the session label a client sends stays self-declared, as it
//! is everywhere. Files go to the remote's blob store.

use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use super::{
    AddressView, BlobDescriptor, FeedPage, HubError, HubSummary, InboxPage, InboxThreads,
    PostOutcome, PostPlan, PostRequest, RoleView, SubscribeRequest, SubscriptionList, ThreadList,
    ThreadPage, ThreadStateFilter, ThreadTail, TopicView,
};

/// A remote hub's endpoint URL, refused unless it is HTTPS or HTTP to a
/// loopback address.
pub(crate) fn check_endpoint(endpoint: &str) -> Result<url::Url, HubError> {
    let url = url::Url::parse(endpoint)
        .map_err(|error| HubError::Config(format!("remote hub URL `{endpoint}`: {error}")))?;
    let loopback = url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    });
    if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
        return Err(HubError::Config(
            "a remote hub must use HTTPS (or HTTP to a loopback address)".to_string(),
        ));
    }
    Ok(url)
}

/// How long one request may take by default.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);

/// A remote hub: where it is and the token that names the caller.
#[derive(Debug, Clone)]
pub struct RemoteHub {
    #[cfg(feature = "web")]
    client: reqwest::blocking::Client,
    api: String,
    token: String,
    vault_query: Option<String>,
    label: String,
}

/// One request body.
#[cfg_attr(not(feature = "web"), allow(dead_code))]
enum Body<'a> {
    None,
    Json(Value),
    Bytes(&'a [u8], &'a str),
}

impl RemoteHub {
    /// `endpoint` is the MCP endpoint URL (such as `https://host/mcp`);
    /// `vault` selects a vault on a named remote. Only HTTPS is accepted,
    /// or HTTP to a loopback address.
    pub fn new(endpoint: &str, token: String, vault: Option<String>) -> Result<Self, HubError> {
        Self::with_timeout(endpoint, token, vault, DEFAULT_TIMEOUT)
    }

    /// [`Self::new`] with a timeout for each request.
    pub fn with_timeout(
        endpoint: &str,
        token: String,
        vault: Option<String>,
        timeout: Duration,
    ) -> Result<Self, HubError> {
        let url = check_endpoint(endpoint)?;
        if token.trim().is_empty() {
            return Err(HubError::Config(
                "the remote hub's bearer token is empty".to_string(),
            ));
        }
        let label = vault
            .clone()
            .or_else(|| url.host_str().map(str::to_string))
            .unwrap_or_else(|| "remote".to_string());
        #[cfg(not(feature = "web"))]
        {
            drop((timeout, label, token, vault));
            Err(HubError::Config(
                "this build has no HTTP client (the `web` feature), so it cannot reach a remote hub"
                    .to_string(),
            ))
        }
        #[cfg(feature = "web")]
        {
            let client = reqwest::blocking::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(timeout)
                .build()
                .map_err(|error| HubError::Internal(error.to_string()))?;
            Ok(Self {
                client,
                api: format!("{}/hub/api", endpoint.trim_end_matches('/')),
                token,
                vault_query: vault,
                label,
            })
        }
    }

    /// The remote hub `[hub.remote]` names, with the token read from its
    /// file (`token_file`) or environment variable (`token_env`).
    pub fn from_config(remote: &vulcan_core::HubRemoteConfig) -> Result<Self, HubError> {
        let token = match &remote.token_file {
            Some(path) => {
                super::pairing::token_from_file(&super::pairing::expand_token_file(path))?
            }
            None => token_from_env(&remote.token_env)?,
        };
        Self::new(&remote.url, token, remote.vault.clone())
    }

    /// The remote hub at `url`, with the token read from `token_env`.
    pub fn from_parts(url: &str, token_env: &str, vault: Option<String>) -> Result<Self, HubError> {
        let token = token_from_env(token_env)?;
        Self::new(url, token, vault)
    }

    /// This hub with another timeout for each request.
    #[must_use]
    pub fn timeout(self, timeout: Duration) -> Self {
        #[cfg(feature = "web")]
        {
            let client = reqwest::blocking::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(timeout)
                .build()
                .unwrap_or_else(|_| self.client.clone());
            Self { client, ..self }
        }
        #[cfg(not(feature = "web"))]
        {
            let _ = timeout;
            self
        }
    }

    /// The remote vault's name, or the host's.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Which hub this is, for keys kept on this device: the API URL and the
    /// selected vault. Never includes the token.
    #[must_use]
    pub fn identity(&self) -> String {
        format!(
            "{}|{}",
            self.api,
            self.vault_query.as_deref().unwrap_or_default()
        )
    }

    /// A BLAKE3 fingerprint of the bearer token, for hubs that do not
    /// report who the caller is.
    #[must_use]
    pub fn token_fingerprint(&self) -> String {
        blake3::hash(self.token.as_bytes()).to_hex()[..32].to_string()
    }

    /// The topics the caller may read.
    pub fn topics(&self, session: Option<&str>) -> Result<Vec<TopicView>, HubError> {
        self.get("topics", &[], session)
    }

    /// The roles the caller may address. A hub too old to list them has
    /// none to show.
    pub fn roles(&self, session: Option<&str>) -> Result<Vec<RoleView>, HubError> {
        match self.get("roles", &[], session) {
            Err(HubError::NotFound(_)) => Ok(Vec::new()),
            other => other,
        }
    }

    /// What the caller may post to. A hub too old to list addresses gives
    /// its roles and topics.
    pub fn addresses(&self, session: Option<&str>) -> Result<Vec<AddressView>, HubError> {
        match self.get("addresses", &[], session) {
            Err(HubError::NotFound(_)) => Ok(super::views::addresses_from(
                self.roles(session)?,
                self.topics(session)?,
            )),
            other => other,
        }
    }

    /// The caller's unread posts grouped by thread.
    pub fn inbox_threads(
        &self,
        session: Option<&str>,
        limit: usize,
    ) -> Result<InboxThreads, HubError> {
        self.get("inbox/threads", &[("limit", limit.to_string())], session)
    }

    /// The newest posts of one thread.
    pub fn thread_tail(
        &self,
        session: Option<&str>,
        thread: &str,
        limit: usize,
    ) -> Result<ThreadTail, HubError> {
        let path = format!("threads/{thread}/tail");
        self.get(&path, &[("limit", limit.to_string())], session)
    }

    /// Unread posts, open questions and scheduled posts.
    pub fn summary(&self, session: Option<&str>) -> Result<HubSummary, HubError> {
        self.get("summary", &[], session)
    }

    /// The caller's unread items, marking those through `mark_read_through`
    /// read first.
    pub fn inbox(
        &self,
        session: Option<&str>,
        mark_read_through: Option<u64>,
        limit: usize,
    ) -> Result<InboxPage, HubError> {
        let mut query = vec![("limit", limit.to_string())];
        if let Some(position) = mark_read_through {
            query.push(("mark_read_through", position.to_string()));
        }
        self.get("inbox", &query, session)
    }

    /// Posts and asks waiting on the caller's reply.
    pub fn awaiting_reply(
        &self,
        session: Option<&str>,
        limit: usize,
    ) -> Result<super::AwaitingReply, HubError> {
        self.get("inbox/awaiting", &[("limit", limit.to_string())], session)
    }

    /// How many items are unread for the caller.
    pub fn unread(&self, session: Option<&str>) -> Result<u64, HubError> {
        let value: Value = self.get("unread", &[], session)?;
        value["unread"]
            .as_u64()
            .ok_or_else(|| HubError::Internal("the remote hub sent no unread count".to_string()))
    }

    /// One thread's posts after `after`.
    pub fn thread(
        &self,
        session: Option<&str>,
        id: &str,
        after: Option<u64>,
        limit: usize,
    ) -> Result<ThreadPage, HubError> {
        let mut query = vec![("limit", limit.to_string())];
        if let Some(after) = after {
            query.push(("after", after.to_string()));
        }
        let id: String = url::form_urlencoded::byte_serialize(id.as_bytes()).collect();
        self.get(&format!("threads/{id}"), &query, session)
    }

    /// The threads the caller may read, newest first.
    pub fn threads(
        &self,
        session: Option<&str>,
        topic: Option<&str>,
        state: ThreadStateFilter,
        before: Option<u64>,
        limit: usize,
    ) -> Result<ThreadList, HubError> {
        let state = match state {
            ThreadStateFilter::Open => "open",
            ThreadStateFilter::Resolved => "resolved",
            ThreadStateFilter::All => "all",
        };
        let mut query = vec![("limit", limit.to_string()), ("state", state.to_string())];
        if let Some(topic) = topic {
            query.push(("topic", topic.to_string()));
        }
        if let Some(before) = before {
            query.push(("before", before.to_string()));
        }
        self.get("threads", &query, session)
    }

    /// Posts `request`; the remote stamps the sender.
    pub fn post(
        &self,
        session: Option<&str>,
        request: &PostRequest,
    ) -> Result<PostOutcome, HubError> {
        if request.project.is_some() || request.thread_type.is_some() {
            self.require_meta()?;
        }
        self.send(
            "POST",
            "post",
            &[],
            session,
            Body::Json(post_body(request, false)),
        )
    }

    /// A person's tap on one of a question's choices.
    pub fn answer(
        &self,
        session: Option<&str>,
        thread: &str,
        post: &str,
        choice: &str,
    ) -> Result<PostOutcome, HubError> {
        self.send(
            "POST",
            "answer",
            &[],
            session,
            Body::Json(json!({ "thread": thread, "post": post, "choice": choice })),
        )
    }

    /// What the remote hub supports; `None` from one that predates
    /// `GET capabilities` (and so has no asks).
    pub fn capabilities(&self) -> Result<Option<super::HubCapabilities>, HubError> {
        match self.get("capabilities", &[], None) {
            Ok(capabilities) => Ok(Some(capabilities)),
            Err(HubError::NotFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Refuses thread metadata a remote hub too old to know it would refuse
    /// with an unhelpful unknown-field error.
    fn require_meta(&self) -> Result<(), HubError> {
        match self.capabilities()? {
            Some(capabilities) if capabilities.meta => Ok(()),
            _ => Err(HubError::Invalid(
                "the remote hub does not take thread projects, types or changes yet (no `meta` capability); update Vulcan there"
                    .to_string(),
            )),
        }
    }

    /// Changes a thread's project, type, title, archive or pin.
    pub fn set_thread_meta(
        &self,
        session: Option<&str>,
        thread: &str,
        fields: &super::ThreadMetaFields,
        dry_run: bool,
    ) -> Result<super::ThreadMetaOutcome, HubError> {
        self.require_meta()?;
        self.send(
            "POST",
            &format!("threads/{}/meta", escape(thread)),
            &[],
            session,
            Body::Json(json!({ "fields": fields, "dry_run": dry_run })),
        )
    }

    /// Threads matching `query` (`GET threads`). The project and archive
    /// filters need a remote with the `meta` capability.
    pub fn thread_rows(
        &self,
        session: Option<&str>,
        thread_query: &super::ThreadQuery,
    ) -> Result<ThreadList, HubError> {
        let state = match thread_query.state {
            ThreadStateFilter::Open => "open",
            ThreadStateFilter::Resolved => "resolved",
            ThreadStateFilter::All => "all",
        };
        let mut query = vec![
            ("limit", thread_query.limit.to_string()),
            ("state", state.to_string()),
        ];
        if let Some(topic) = &thread_query.topic {
            query.push(("topic", topic.clone()));
        }
        if let Some(before) = thread_query.before {
            query.push(("before", before.to_string()));
        }
        let archived = match thread_query.archived {
            super::ArchivedFilter::Exclude => None,
            super::ArchivedFilter::Only => Some("only"),
            super::ArchivedFilter::Include => Some("include"),
        };
        if thread_query.project.is_some() || archived.is_some() {
            self.require_meta()?;
        }
        if let Some(project) = &thread_query.project {
            query.push(("project", project.clone()));
        }
        if let Some(archived) = archived {
            query.push(("archived", archived.to_string()));
        }
        self.get("threads", &query, session)
    }

    /// Asks something of a person, role or grant.
    pub fn ask(
        &self,
        session: Option<&str>,
        request: &super::AskRequest,
    ) -> Result<super::AskOutcome, HubError> {
        if request.project.is_some() || request.thread_type.is_some() {
            self.require_meta()?;
        }
        let body =
            serde_json::to_value(request).map_err(|error| HubError::Internal(error.to_string()))?;
        self.send("POST", "ask", &[], session, Body::Json(body))
    }

    /// Asks waiting for the caller (`mine = false`) or the caller's own.
    pub fn asks(&self, session: Option<&str>, mine: bool) -> Result<super::AskList, HubError> {
        let filter = if mine { "mine" } else { "needs_me" };
        self.get("asks", &[("filter", filter.to_string())], session)
    }

    /// One ask.
    pub fn ask_detail(&self, session: Option<&str>, id: &str) -> Result<super::AskView, HubError> {
        self.get(&format!("asks/{}", escape(id)), &[], session)
    }

    /// The threads that reference task `slug`, with their asks.
    pub fn task_threads(
        &self,
        session: Option<&str>,
        slug: &str,
    ) -> Result<super::TaskThreads, HubError> {
        self.get(&format!("tasks/{}/threads", escape(slug)), &[], session)
    }

    /// Sets or clears a thread's task reference.
    pub fn set_thread_task(
        &self,
        session: Option<&str>,
        thread: &str,
        task: Option<&str>,
    ) -> Result<super::ThreadView, HubError> {
        let value: serde_json::Value = self.send(
            "POST",
            &format!("threads/{}/task", escape(thread)),
            &[],
            session,
            Body::Json(serde_json::json!({ "task": task })),
        )?;
        serde_json::from_value(value["thread"].clone())
            .map_err(|error| HubError::Internal(error.to_string()))
    }

    /// Posts a log line about `slug` to its thread (`POST tasks/<slug>/post`).
    pub fn task_log_post(
        &self,
        session: Option<&str>,
        slug: &str,
        text: &str,
        thread: Option<&str>,
    ) -> Result<Option<PostOutcome>, HubError> {
        let value: serde_json::Value = self.send(
            "POST",
            &format!("tasks/{}/post", escape(slug)),
            &[],
            session,
            Body::Json(serde_json::json!({ "text": text, "thread": thread })),
        )?;
        serde_json::from_value(value["post"].clone())
            .map_err(|error| HubError::Internal(error.to_string()))
    }

    /// Answers an ask.
    pub fn answer_ask(
        &self,
        session: Option<&str>,
        id: &str,
        answer: &super::AnswerInput,
    ) -> Result<super::AskOutcome, HubError> {
        let body =
            serde_json::to_value(answer).map_err(|error| HubError::Internal(error.to_string()))?;
        self.send(
            "POST",
            &format!("asks/{}/answer", escape(id)),
            &[],
            session,
            Body::Json(body),
        )
    }

    /// `retract`, `withdraw`, `forward` or `outcome` on an ask; `body` holds
    /// `reason`, `to` or `outcome`.
    pub fn ask_action(
        &self,
        session: Option<&str>,
        id: &str,
        action: &str,
        body: Value,
    ) -> Result<Value, HubError> {
        self.send(
            "POST",
            &format!("asks/{}/{action}", escape(id)),
            &[],
            session,
            Body::Json(body),
        )
    }

    /// What `request` would do, without posting.
    pub fn check_post(
        &self,
        session: Option<&str>,
        request: &PostRequest,
    ) -> Result<PostPlan, HubError> {
        let mut value: Value = self.send(
            "POST",
            "post",
            &[],
            session,
            Body::Json(post_body(request, true)),
        )?;
        serde_json::from_value(value["post"].take()).map_err(|error| {
            HubError::Internal(format!(
                "the remote hub answered a dry run without a plan: {error}"
            ))
        })
    }

    /// The caller's delayed posts not yet delivered.
    pub fn scheduled(
        &self,
        session: Option<&str>,
    ) -> Result<super::scheduled::ScheduledList, HubError> {
        self.get("scheduled", &[], session)
    }

    /// Calls off one of the caller's delayed posts.
    pub fn cancel_scheduled(
        &self,
        session: Option<&str>,
        post: &str,
    ) -> Result<PostOutcome, HubError> {
        let post = url::form_urlencoded::byte_serialize(post.as_bytes()).collect::<String>();
        self.send(
            "POST",
            &format!("scheduled/{post}/cancel"),
            &[],
            session,
            Body::Json(json!({})),
        )
    }

    /// Adds, replaces or removes one of the caller's subscriptions.
    pub fn subscribe(
        &self,
        session: Option<&str>,
        request: &SubscribeRequest,
    ) -> Result<SubscriptionList, HubError> {
        let body = json!({
            "id": request.id,
            "paths": request.paths,
            "topics": request.topics,
            "threads": request.threads,
            "principals": request.principals,
            "remove": request.remove,
            "webhook": request.webhook,
            "remove_webhook": request.remove_webhook,
        });
        self.send("POST", "subscribe", &[], session, Body::Json(body))
    }

    /// Stores a file in the remote's blob store, to attach to a post there.
    pub fn upload(
        &self,
        session: Option<&str>,
        bytes: &[u8],
        media_type: &str,
        name: Option<&str>,
    ) -> Result<BlobDescriptor, HubError> {
        let mut query = vec![("type", media_type.to_string())];
        if let Some(name) = name {
            query.push(("name", name.to_string()));
        }
        let mut value: Value = self.send(
            "POST",
            "blobs",
            &query,
            session,
            Body::Bytes(bytes, media_type),
        )?;
        serde_json::from_value(value["file"].take()).map_err(|error| {
            HubError::Internal(format!(
                "the remote hub answered an upload without a file: {error}"
            ))
        })
    }

    /// The caller's feed after `after`.
    pub fn feed(
        &self,
        session: Option<&str>,
        after: u64,
        limit: usize,
    ) -> Result<FeedPage, HubError> {
        self.get(
            "feed",
            &[("after", after.to_string()), ("limit", limit.to_string())],
            session,
        )
    }

    fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
        session: Option<&str>,
    ) -> Result<T, HubError> {
        self.send("GET", path, query, session, Body::None)
    }

    fn url(&self, path: &str, query: &[(&str, String)], session: Option<&str>) -> String {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        for (key, value) in query {
            serializer.append_pair(key, value);
        }
        if let Some(vault) = &self.vault_query {
            serializer.append_pair("vault", vault);
        }
        if let Some(session) = session {
            serializer.append_pair("session", session);
        }
        format!("{}/{path}?{}", self.api, serializer.finish())
    }

    #[cfg(feature = "web")]
    fn send<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, String)],
        session: Option<&str>,
        body: Body<'_>,
    ) -> Result<T, HubError> {
        let url = self.url(path, query, session);
        let request = match method {
            "POST" => self.client.post(url),
            _ => self.client.get(url),
        }
        .bearer_auth(&self.token);
        let request = match body {
            Body::None => request,
            Body::Json(value) => request.json(&value),
            Body::Bytes(bytes, media_type) => request
                .header(reqwest::header::CONTENT_TYPE, media_type)
                .body(bytes.to_vec()),
        };
        let response = request
            .send()
            .map_err(|error| HubError::Store(format!("remote hub: {error}")))?;
        let status = response.status();
        let text = response
            .text()
            .map_err(|error| HubError::Store(format!("remote hub: {error}")))?;
        let value: Value = serde_json::from_str(&text).map_err(|_| {
            HubError::Store(format!(
                "remote hub answered {status} without JSON: {}",
                text.chars().take(200).collect::<String>()
            ))
        })?;
        if !status.is_success() {
            return Err(remote_error(status.as_u16(), &value));
        }
        serde_json::from_value(value)
            .map_err(|error| HubError::Internal(format!("remote hub `{path}`: {error}")))
    }

    #[cfg(not(feature = "web"))]
    fn send<T: DeserializeOwned>(
        &self,
        _method: &str,
        path: &str,
        query: &[(&str, String)],
        session: Option<&str>,
        _body: Body<'_>,
    ) -> Result<T, HubError> {
        let _ = (&self.token, self.url(path, query, session));
        Err(HubError::Config(
            "this build cannot reach a remote hub".to_string(),
        ))
    }
}

fn escape(segment: &str) -> String {
    url::form_urlencoded::byte_serialize(segment.as_bytes()).collect()
}

/// The bearer token in `variable`.
pub fn token_from_env(variable: &str) -> Result<String, HubError> {
    match std::env::var(variable) {
        Ok(token) if !token.trim().is_empty() => Ok(token.trim().to_string()),
        _ => Err(HubError::Config(format!(
            "the remote hub's token variable `{variable}` is not set"
        ))),
    }
}

/// A post as the hub API takes it.
fn post_body(request: &PostRequest, dry_run: bool) -> Value {
    let mut body = json!({
        "to": request.to.as_ref().map(ToString::to_string),
        "thread": request.thread,
        "title": request.title,
        "body": request.body,
        "kind": request.kind,
        "expects_reply": request.expects_reply,
        "priority": request.priority,
        "reply_to": request.reply_to,
        "resolve": request.resolve,
        "refs": request.refs,
        "attachments": request.attachments,
        "choices": request.choices,
        "idempotency_key": request.idempotency_key,
        "not_before": request.not_before,
    });
    // Sent only when set, so a hub without the `meta` capability never
    // sees them.
    if let Some(project) = &request.project {
        body["project"] = json!(project);
    }
    if let Some(thread_type) = &request.thread_type {
        body["thread_type"] = json!(thread_type);
    }
    if dry_run {
        body["dry_run"] = json!(true);
    }
    body
}

/// The hub error an API error answer stands for.
#[cfg_attr(not(feature = "web"), allow(dead_code))]
fn remote_error(status: u16, value: &Value) -> HubError {
    let message = value["error"]["message"]
        .as_str()
        .map_or_else(|| format!("remote hub answered {status}"), str::to_string);
    match value["error"]["code"].as_str() {
        Some("invalid_argument") => HubError::Invalid(message),
        Some("permission_denied") => HubError::PermissionDenied(message),
        Some("not_found") => HubError::NotFound(message),
        Some("conflict") => HubError::Conflict(message),
        Some("rate_limited") => HubError::RateLimited {
            message,
            retry_after: String::new(),
        },
        _ if status == 401 => {
            HubError::PermissionDenied(format!("the remote hub refused the token: {message}"))
        }
        _ => HubError::Store(format!("remote hub: {message}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_hub_needs_https_or_loopback_and_a_token() {
        assert!(RemoteHub::new("http://hub.example/mcp", "t".into(), None).is_err());
        assert!(RemoteHub::new("not a url", "t".into(), None).is_err());
        assert!(RemoteHub::new("https://hub.example/mcp", " ".into(), None).is_err());
        #[cfg(feature = "web")]
        {
            let hub = RemoteHub::new("http://127.0.0.1:9/mcp/", "t".into(), None).unwrap();
            assert_eq!(hub.label(), "127.0.0.1");
            assert_eq!(
                hub.url("threads/x", &[("limit", "5".into())], Some("s1")),
                "http://127.0.0.1:9/mcp/hub/api/threads/x?limit=5&session=s1"
            );
            let named = RemoteHub::new(
                "https://hub.example/mcp",
                "t".into(),
                Some("grimoire".into()),
            )
            .unwrap();
            assert_eq!(named.label(), "grimoire");
            assert!(named
                .url("inbox", &[], None)
                .ends_with("inbox?vault=grimoire"));
        }
    }

    #[test]
    fn thread_metadata_is_sent_only_when_set() {
        let plain = post_body(
            &PostRequest {
                to: Some("topic:general".parse().unwrap()),
                body: "Hi".to_string(),
                ..PostRequest::default()
            },
            false,
        );
        assert!(plain.get("project").is_none() && plain.get("thread_type").is_none());
        let typed = post_body(
            &PostRequest {
                to: Some("topic:general".parse().unwrap()),
                body: "Hi".to_string(),
                project: Some("infra".to_string()),
                thread_type: Some("report".to_string()),
                ..PostRequest::default()
            },
            true,
        );
        assert_eq!(typed["project"], "infra");
        assert_eq!(typed["thread_type"], "report");
        assert_eq!(typed["dry_run"], true);
    }

    #[test]
    fn api_errors_keep_their_codes() {
        let error = remote_error(
            429,
            &json!({"error": {"code": "rate_limited", "message": "slow down"}}),
        );
        assert_eq!(error.code(), "rate_limited");
        assert_eq!(error.to_string(), "slow down");
        assert_eq!(
            remote_error(401, &json!({"error": {"message": "no"}})).code(),
            "permission_denied"
        );
        assert_eq!(remote_error(502, &json!({})).code(), "failed");
    }

    #[test]
    fn a_missing_token_variable_is_named() {
        let error = token_from_env("VULCAN_TEST_SURELY_UNSET_HUB_TOKEN").unwrap_err();
        assert!(error
            .to_string()
            .contains("VULCAN_TEST_SURELY_UNSET_HUB_TOKEN"));
    }
}
