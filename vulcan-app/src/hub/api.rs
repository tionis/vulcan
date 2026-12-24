//! The hub's JSON API: one transport-neutral surface over the hub core, which
//! the operator web UI and other HTTP clients use. It has no shapes of its
//! own: every response is what the hub core returns.
//!
//! Paths are relative to the API root (`topics`, `threads/<id>`, …).

use serde::Deserialize;
use serde_json::{json, Value};
use vulcan_core::VaultPaths;

use super::{
    BlobDescriptor, Hub, HubCaller, HubError, PostRequest, Priority, SubscribeRequest,
    ThreadStateFilter, DEFAULT_PAGE,
};
use crate::request_log::{LocalRequestLog, RequestQuery};

/// One API request.
#[derive(Debug, Clone, Copy)]
pub struct HubApiRequest<'a> {
    pub method: &'a str,
    /// The path below the API root, without a leading `/`.
    pub path: &'a str,
    /// The raw query string.
    pub query: &'a str,
    pub body: &'a [u8],
    /// The body's `Content-Type`, the default media type of an upload.
    pub content_type: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HubApiResponse {
    pub status: u16,
    pub body: Value,
    /// A file to send as the response instead of `body`.
    pub file: Option<Box<(BlobDescriptor, Vec<u8>)>>,
}

impl HubApiResponse {
    fn ok(body: Value) -> Self {
        Self {
            status: 200,
            body,
            file: None,
        }
    }

    fn error(status: u16, code: &str, message: impl Into<String>) -> Self {
        Self {
            status,
            body: json!({ "error": { "code": code, "message": message.into() } }),
            file: None,
        }
    }

    fn from_hub(error: &HubError) -> Self {
        let status = match error.code() {
            "invalid_argument" => 400,
            "permission_denied" => 403,
            "not_found" => 404,
            "conflict" => 409,
            "rate_limited" => 429,
            _ => 500,
        };
        Self::error(status, error.code(), error.to_string())
    }
}

/// Whether `human` has the hub's `operator` role, which the web UI's
/// request log and grant views need.
#[must_use]
pub fn is_operator(config: &vulcan_core::HubConfig, human: &str) -> bool {
    let member = format!("human:{human}");
    config
        .roles
        .get("operator")
        .is_some_and(|members| members.holds(&member))
}

/// Serves one API request for `caller` in the vault at `paths`. The request
/// The thread of a `POST threads/<id>/make-task`, which
/// [`handle_make_task`] serves: it writes a task note, so it needs the
/// caller's permission guard, which [`handle_hub_api`] does not have.
#[must_use]
pub fn make_task_thread<'p>(method: &str, path: &'p str) -> Option<&'p str> {
    (method == "POST")
        .then(|| path.strip_prefix("threads/")?.strip_suffix("/make-task"))
        .flatten()
        .filter(|thread| !thread.is_empty() && !thread.contains('/'))
}

/// `POST threads/<id>/make-task` (`{"title"?}`): "Make task" on the web. A
/// task note named after the thread is written under `guard` (the
/// caller's profile, `profile_name`) and linked to the thread.
#[must_use]
pub fn handle_make_task(
    paths: &VaultPaths,
    caller: &HubCaller,
    guard: &vulcan_core::ProfilePermissionGuard,
    profile_name: &str,
    thread: &str,
    body: &[u8],
) -> HubApiResponse {
    #[derive(Deserialize, Default)]
    #[serde(deny_unknown_fields)]
    struct Body {
        #[serde(default)]
        title: Option<String>,
    }
    let body: Body = if body.iter().all(u8::is_ascii_whitespace) {
        Body::default()
    } else {
        match serde_json::from_slice(body) {
            Ok(body) => body,
            Err(error) => return HubApiResponse::error(400, "invalid_argument", error.to_string()),
        }
    };
    let config = vulcan_core::load_vault_config(paths).config.hub;
    let made = Hub::open(paths, &config).and_then(|hub| {
        hub.make_thread_task(
            caller,
            guard,
            profile_name,
            thread,
            body.title.as_deref(),
            jiff::Timestamp::now(),
        )
    });
    match made {
        Ok(made) => HubApiResponse::ok(serde_json::to_value(&made).unwrap_or_default()),
        Err(error) => HubApiResponse::from_hub(&error),
    }
}

/// log is device-wide: only pass `request_log` for operators.
#[must_use]
#[allow(clippy::too_many_lines)] // one route table, read top to bottom
pub fn handle_hub_api(
    paths: &VaultPaths,
    caller: &HubCaller,
    request_log: Option<&LocalRequestLog>,
    request: &HubApiRequest<'_>,
) -> HubApiResponse {
    let config = vulcan_core::load_vault_config(paths).config.hub;
    if !config.enabled {
        return HubApiResponse::error(404, "not_found", "this vault has no hub");
    }
    let hub = match Hub::open(paths, &config) {
        Ok(hub) => hub,
        Err(error) => return HubApiResponse::from_hub(&error),
    };
    let query = Query::parse(request.query);
    let now = jiff::Timestamp::now();
    let path = request.path.trim_matches('/');
    let result = match (request.method, path) {
        ("GET", "me") => Ok(json!({
            "human": caller.human,
            "grant": caller.grant_name,
            "session": caller.session,
            "operator": caller.human.as_deref().is_some_and(|human| is_operator(hub.config(), human)),
            "triage": hub.is_triage(caller),
        })),
        ("GET", "topics") => Ok(json!(hub.topics(caller))),
        ("GET", "roles") => Ok(json!(hub.roles(caller))),
        ("GET", "inbox") => hub
            .inbox(
                caller,
                query.number("mark_read_through"),
                query.limit(),
                now,
            )
            .map(|page| to_value(&page)),
        ("GET", "threads") => match query.thread_query() {
            Ok(thread_query) => hub
                .thread_rows(caller, &thread_query, now)
                .map(|list| to_value(&list)),
            Err(response) => return response,
        },
        ("POST", meta) if meta.starts_with("threads/") && meta.ends_with("/meta") => {
            let thread = &meta["threads/".len()..meta.len() - "/meta".len()];
            match parse::<ThreadMetaBody>(request.body) {
                Ok(body) => hub
                    .set_thread_meta(caller, thread, &body.fields, body.dry_run, now)
                    .map(|outcome| to_value(&outcome)),
                Err(response) => return response,
            }
        }
        ("GET", "addresses") => Ok(json!(hub.addresses(caller))),
        ("GET", "inbox/awaiting") => hub
            .awaiting_reply(caller, query.limit(), now)
            .map(|awaiting| to_value(&awaiting)),
        ("GET", "inbox/threads") => hub
            .inbox_threads(
                caller,
                query.limit_or(super::views::DEFAULT_INBOX_THREADS),
                now,
            )
            .map(|threads| to_value(&threads)),
        ("GET", "summary") => hub.summary(caller, now).map(|summary| to_value(&summary)),
        (_, task_path)
            if task_path == "work"
                || task_path.starts_with("tasks/")
                || (task_path.starts_with("threads/") && task_path.ends_with("/task")) =>
        {
            return tasks_api(&hub, caller, request.method, task_path, request.body, now);
        }
        ("GET", tail) if tail.starts_with("threads/") && tail.ends_with("/tail") => hub
            .thread_tail(
                caller,
                &tail["threads/".len()..tail.len() - "/tail".len()],
                query.limit_or(super::views::DEFAULT_TAIL),
                now,
            )
            .map(|tail| to_value(&tail)),
        ("GET", post) if post.starts_with("posts/") => hub
            .post_thread(caller, &post["posts/".len()..], now)
            .map(|page| to_value(&page)),
        ("GET", thread) if thread.starts_with("threads/") => hub
            .thread(
                caller,
                &thread["threads/".len()..],
                query.number("after"),
                query.limit(),
                now,
            )
            .map(|page| to_value(&page)),
        ("POST", read) if read.starts_with("threads/") && read.ends_with("/read") => {
            let thread = &read["threads/".len()..read.len() - "/read".len()];
            let body = if request.body.iter().all(u8::is_ascii_whitespace) {
                Ok(ThreadReadBody::default())
            } else {
                parse::<ThreadReadBody>(request.body)
            };
            match body {
                Ok(body) => hub
                    .mark_thread_read(caller, thread, body.through, now)
                    .map(|read| to_value(&read)),
                Err(response) => return response,
            }
        }
        ("GET", "unread") => hub
            .unread(caller, now)
            .map(|unread| json!({ "unread": unread })),
        ("POST", "post") => match parse::<PostBody>(request.body) {
            Ok(body) => {
                let dry_run = body.dry_run;
                match body.into_request() {
                    Ok(post) if dry_run => hub
                        .check_post(caller, &post, now)
                        .map(|plan| json!({ "dry_run": true, "post": plan })),
                    Ok(post) => hub
                        .post(caller, &post, now)
                        .map(|outcome| to_value(&outcome)),
                    Err(response) => return response,
                }
            }
            Err(response) => return response,
        },
        ("POST", "answer") => match parse::<AnswerBody>(request.body) {
            Ok(body) => hub
                .answer(caller, &body.thread, &body.post, &body.choice, now)
                .map(|outcome| to_value(&outcome)),
            Err(response) => return response,
        },
        ("GET", "subscriptions") => hub
            .subscriptions(caller, now)
            .map(|list| json!({ "subscriptions": list })),
        ("POST", "subscribe") => match parse::<SubscribeBody>(request.body) {
            Ok(body) => hub
                .subscribe(caller, &body.into_request(), now)
                .map(|list| to_value(&list)),
            Err(response) => return response,
        },
        ("GET", "scheduled") => hub.scheduled_posts(caller, now).map(|list| to_value(&list)),
        ("POST", cancel) if cancel.starts_with("scheduled/") && cancel.ends_with("/cancel") => {
            let post = &cancel["scheduled/".len()..cancel.len() - "/cancel".len()];
            hub.cancel_scheduled(caller, post, now)
                .map(|outcome| to_value(&outcome))
        }
        ("GET", "webhooks") => hub
            .operator_webhooks(caller, hub.config(), now)
            .map(|list| json!({ "webhooks": list })),
        ("GET", "feed") => hub
            .feed(
                caller,
                query.number("after").unwrap_or(0),
                query.limit(),
                now,
            )
            .map(|page| to_value(&page)),
        (_, ask_path)
            if ask_path == "capabilities"
                || ask_path == "ask"
                || ask_path == "asks"
                || ask_path.starts_with("asks/") =>
        {
            return asks_api(
                &hub,
                caller,
                request.method,
                ask_path,
                request.body,
                &query,
                now,
            );
        }
        ("POST", "blobs") => return upload(&hub, caller, request, &query, now),
        ("GET", blob) if blob.starts_with("blobs/") => {
            return match hub.blob(caller, &blob["blobs/".len()..]) {
                Ok(file) => HubApiResponse {
                    status: 200,
                    body: Value::Null,
                    file: Some(Box::new(file)),
                },
                Err(error) => HubApiResponse::from_hub(&error),
            };
        }
        ("GET", requests_path)
            if requests_path == "requests" || requests_path.starts_with("requests/") =>
        {
            return requests(request_log, requests_path, &query);
        }
        (
            _,
            "me" | "topics" | "roles" | "addresses" | "summary" | "inbox" | "inbox/threads"
            | "inbox/awaiting" | "unread" | "threads" | "post" | "answer" | "subscriptions"
            | "subscribe" | "feed" | "requests" | "blobs" | "webhooks" | "scheduled",
        ) => {
            return HubApiResponse::error(405, "method_not_allowed", "method not allowed");
        }
        _ => return HubApiResponse::error(404, "not_found", format!("no hub API `{path}`")),
    };
    match result {
        Ok(body) => HubApiResponse::ok(body),
        Err(error) => HubApiResponse::from_hub(&error),
    }
}

/// `GET work`, `GET tasks/<slug>/threads`, `POST tasks/<slug>/log` and
/// `POST threads/<id>/task` (`docs/specs/hub-attention.md` §6.2, §9.2).
fn tasks_api(
    hub: &Hub,
    caller: &HubCaller,
    method: &str,
    path: &str,
    body: &[u8],
    now: jiff::Timestamp,
) -> HubApiResponse {
    let segment = |prefix: &str, suffix: &str| {
        path.strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(suffix))
            .filter(|middle| !middle.is_empty() && !middle.contains('/'))
            .map(|middle| {
                url::form_urlencoded::parse(format!("x={middle}").as_bytes())
                    .next()
                    .map_or_else(String::new, |(_, value)| value.into_owned())
            })
    };
    let result = match (method, path) {
        ("GET", "work") => hub
            .work_summary(caller, now)
            .map(|tasks| json!({ "tasks": tasks })),
        ("GET", _) if segment("tasks/", "/threads").is_some() => {
            let slug = segment("tasks/", "/threads").unwrap_or_default();
            hub.task_threads(caller, &slug, now)
                .map(|threads| to_value(&threads))
        }
        ("POST", _) if segment("tasks/", "/log").is_some() => {
            let slug = segment("tasks/", "/log").unwrap_or_default();
            match parse::<TaskLogBody>(body) {
                Ok(body) => hub
                    .task_log(
                        caller,
                        &crate::tasks::TaskLogRequest {
                            task: slug,
                            text: body.text,
                            dry_run: body.dry_run,
                        },
                        super::tasks::TaskLogPost::when(body.post, body.thread.as_deref()),
                        now,
                    )
                    .map(|outcome| to_value(&outcome)),
                Err(response) => return response,
            }
        }
        ("POST", _) if segment("tasks/", "/post").is_some() => {
            let slug = segment("tasks/", "/post").unwrap_or_default();
            match parse::<TaskPostBody>(body) {
                Ok(body) => hub
                    .task_log_post(caller, &slug, &body.text, body.thread.as_deref(), now)
                    .map(|outcome| json!({ "post": outcome })),
                Err(response) => return response,
            }
        }
        ("POST", _) if segment("threads/", "/task").is_some() => {
            let thread = segment("threads/", "/task").unwrap_or_default();
            match parse::<ThreadTaskBody>(body) {
                Ok(body) => hub
                    .set_thread_task(caller, &thread, body.task.as_deref(), now)
                    .map(|thread| json!({ "thread": thread })),
                Err(response) => return response,
            }
        }
        ("GET", _)
            if path != "work"
                && !path.ends_with("/task")
                && !path.ends_with("/log")
                && !path.ends_with("/post") =>
        {
            return HubApiResponse::error(404, "not_found", format!("no hub API `{path}`"))
        }
        _ => return HubApiResponse::error(405, "method_not_allowed", "method not allowed"),
    };
    match result {
        Ok(body) => HubApiResponse::ok(body),
        Err(error) => HubApiResponse::from_hub(&error),
    }
}

/// `POST tasks/<slug>/log`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskLogBody {
    text: String,
    #[serde(default)]
    post: bool,
    /// The thread to post to when several qualify.
    #[serde(default)]
    thread: Option<String>,
    #[serde(default)]
    dry_run: bool,
}

/// `POST tasks/<slug>/post`: a log line the caller wrote, posted to the
/// task's thread.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskPostBody {
    text: String,
    #[serde(default)]
    thread: Option<String>,
}

/// `POST threads/<id>/task`: `null` clears the reference.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThreadTaskBody {
    task: Option<String>,
}

/// `GET capabilities`, `POST ask`, `GET asks` (`?filter=mine`),
/// `GET asks/<id>` and `POST asks/<id>/answer|retract|withdraw|forward|outcome`
/// (`docs/specs/hub-attention.md` §9.2).
fn asks_api(
    hub: &Hub,
    caller: &HubCaller,
    method: &str,
    path: &str,
    body: &[u8],
    query: &Query,
    now: jiff::Timestamp,
) -> HubApiResponse {
    let result = match (method, path) {
        ("GET", "capabilities") => Ok(to_value(&hub.capabilities())),
        ("POST", "ask") => match parse::<super::AskRequest>(body) {
            Ok(request) => hub
                .ask(caller, &request, now)
                .map(|outcome| to_value(&outcome)),
            Err(response) => return response,
        },
        ("GET", "asks") => {
            let filter = match query.get("filter") {
                None | Some("needs_me") => super::AskFilter::NeedsMe,
                Some("mine") => super::AskFilter::Mine,
                Some(other) => {
                    return HubApiResponse::error(
                        400,
                        "invalid_argument",
                        format!("unknown filter `{other}`: use needs_me or mine"),
                    )
                }
            };
            hub.asks(caller, filter, now).map(|list| to_value(&list))
        }
        ("GET", ask) if ask.starts_with("asks/") && !ask["asks/".len()..].contains('/') => hub
            .ask_detail(caller, &ask["asks/".len()..], now)
            .map(|view| to_value(&view)),
        ("POST", action) if action.starts_with("asks/") => {
            let Some((id, verb)) = action["asks/".len()..].split_once('/') else {
                return HubApiResponse::error(405, "method_not_allowed", "method not allowed");
            };
            match ask_action(hub, caller, id, verb, body, now) {
                Ok(result) => result,
                Err(response) => return response,
            }
        }
        ("GET" | "POST", _) if path.starts_with("asks/") || path == "asks" => {
            return HubApiResponse::error(404, "not_found", format!("no hub API `{path}`"))
        }
        _ => return HubApiResponse::error(405, "method_not_allowed", "method not allowed"),
    };
    match result {
        Ok(body) => HubApiResponse::ok(body),
        Err(error) => HubApiResponse::from_hub(&error),
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AskActionBody {
    choice: Option<String>,
    text: Option<String>,
    reason: Option<String>,
    to: Option<String>,
    outcome: Option<String>,
}

fn ask_action(
    hub: &Hub,
    caller: &HubCaller,
    id: &str,
    verb: &str,
    body: &[u8],
    now: jiff::Timestamp,
) -> Result<Result<Value, HubError>, HubApiResponse> {
    let body: AskActionBody = if body.iter().all(u8::is_ascii_whitespace) {
        AskActionBody::default()
    } else {
        parse(body)?
    };
    Ok(match verb {
        "answer" => hub
            .answer_ask(
                caller,
                id,
                &super::AnswerInput {
                    choice: body.choice,
                    text: body.text,
                },
                now,
            )
            .map(|outcome| to_value(&outcome)),
        "retract" => hub
            .retract_answer(caller, id, now)
            .map(|view| json!({ "ask": view })),
        "withdraw" => hub
            .withdraw_ask(caller, id, body.reason.as_deref(), now)
            .map(|view| json!({ "ask": view })),
        "outcome" => match body.outcome {
            Some(outcome) => hub
                .record_outcome(caller, id, &outcome, body.reason.as_deref(), now)
                .map(|view| json!({ "ask": view })),
            None => Err(HubError::argument("outcome", "give `outcome`")),
        },
        "forward" => match body
            .to
            .as_deref()
            .map(str::parse::<super::address::Address>)
        {
            Some(Ok(to)) => hub
                .forward_ask(caller, id, &to, now)
                .map(|outcome| to_value(&outcome)),
            Some(Err(error)) => Err(HubError::argument("to", error)),
            None => Err(HubError::argument("to", "give `to`")),
        },
        other => {
            return Err(HubApiResponse::error(
                404,
                "not_found",
                format!("no ask action `{other}`"),
            ))
        }
    })
}

fn upload(
    hub: &Hub,
    caller: &HubCaller,
    request: &HubApiRequest<'_>,
    query: &Query,
    now: jiff::Timestamp,
) -> HubApiResponse {
    let media_type = query
        .get("type")
        .or(request.content_type)
        .unwrap_or("application/octet-stream");
    match hub.upload(caller, request.body, media_type, query.get("name"), now) {
        Ok(descriptor) => HubApiResponse::ok(json!({
            "attach": format!("sha256:{}", descriptor.sha256),
            "file": to_value(&descriptor),
        })),
        Err(error) => HubApiResponse::from_hub(&error),
    }
}

fn requests(log: Option<&LocalRequestLog>, path: &str, query: &Query) -> HubApiResponse {
    let Some(log) = log else {
        return HubApiResponse::error(403, "permission_denied", "the request log is for operators");
    };
    if let Some(id) = path.strip_prefix("requests/") {
        return match log.show(id) {
            Ok(Some(record)) => HubApiResponse::ok(to_value(&record)),
            Ok(None) => HubApiResponse::error(404, "not_found", format!("no request `{id}`")),
            Err(error) => HubApiResponse::error(500, "failed", error),
        };
    }
    match log.query(&RequestQuery {
        grant: query.get("grant").map(str::to_string),
        tool: query.get("tool").map(str::to_string),
        outcome: query.get("outcome").map(str::to_string),
        since: query.get("since").map(str::to_string),
        until: query.get("until").map(str::to_string),
        limit: query.limit(),
    }) {
        Ok(records) => HubApiResponse::ok(json!({ "requests": records })),
        Err(error) => HubApiResponse::error(500, "failed", error),
    }
}

fn to_value(value: &impl serde::Serialize) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// `POST threads/<id>/read`: through the thread's newest post unless
/// `through` names an earlier stream position.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThreadReadBody {
    #[serde(default)]
    through: Option<u64>,
}

fn parse<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, HubApiResponse> {
    serde_json::from_slice(body)
        .map_err(|error| HubApiResponse::error(400, "invalid_argument", error.to_string()))
}

struct Query(Vec<(String, String)>);

impl Query {
    fn parse(query: &str) -> Self {
        Self(
            url::form_urlencoded::parse(query.as_bytes())
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect(),
        )
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(name, value)| name == key && !value.is_empty())
            .map(|(_, value)| value.as_str())
    }

    fn number(&self, key: &str) -> Option<u64> {
        self.get(key).and_then(|value| value.parse().ok())
    }

    fn limit(&self) -> usize {
        self.limit_or(DEFAULT_PAGE)
    }

    fn limit_or(&self, default: usize) -> usize {
        self.number("limit")
            .and_then(|limit| usize::try_from(limit).ok())
            .unwrap_or(default)
    }

    fn state(&self) -> Result<ThreadStateFilter, HubApiResponse> {
        match self.get("state") {
            None | Some("open") => Ok(ThreadStateFilter::Open),
            Some("resolved") => Ok(ThreadStateFilter::Resolved),
            Some("all") => Ok(ThreadStateFilter::All),
            Some(other) => Err(HubApiResponse::error(
                400,
                "invalid_argument",
                format!("unknown state `{other}`; use open, resolved or all"),
            )),
        }
    }

    /// `GET threads`: `topic`, `state`, `before`, `limit`, `project`
    /// (`none` for threads without one) and `archived` (`only`, `include`).
    fn thread_query(&self) -> Result<super::ThreadQuery, HubApiResponse> {
        let archived = match self.get("archived") {
            None => super::ArchivedFilter::Exclude,
            Some(text) => text
                .parse()
                .map_err(|error: HubError| HubApiResponse::from_hub(&error))?,
        };
        Ok(super::ThreadQuery {
            topic: self.get("topic").map(str::to_string),
            state: self.state()?,
            before: self.number("before"),
            limit: self.limit(),
            project: self
                .get("project")
                .filter(|project| !project.is_empty())
                .map(str::to_string),
            archived,
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PostBody {
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    thread: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    body: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    expects_reply: bool,
    #[serde(default)]
    priority: Option<Priority>,
    #[serde(default)]
    reply_to: Option<String>,
    #[serde(default)]
    resolve: Option<bool>,
    #[serde(default)]
    refs: Vec<String>,
    #[serde(default)]
    attachments: Vec<String>,
    #[serde(default)]
    choices: Vec<String>,
    #[serde(default)]
    idempotency_key: Option<String>,
    /// Check the post and answer with what it would do, without posting.
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    not_before: Option<String>,
    #[serde(default)]
    task: Option<String>,
    /// A new thread's project.
    #[serde(default)]
    project: Option<String>,
    /// A new thread's type.
    #[serde(default)]
    thread_type: Option<String>,
}

/// `POST threads/<id>/meta` (`docs/specs/hub-rethink.md` §4.1): the keys
/// to change, `null` to clear one.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThreadMetaBody {
    #[serde(deserialize_with = "super::ThreadMetaFields::deserialize_strict")]
    fields: super::ThreadMetaFields,
    #[serde(default)]
    dry_run: bool,
}

/// `POST answer`: a person's tap on one of a question's choices.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AnswerBody {
    thread: String,
    post: String,
    choice: String,
}

impl PostBody {
    fn into_request(self) -> Result<PostRequest, HubApiResponse> {
        Ok(PostRequest {
            to: self
                .to
                .as_deref()
                .map(str::parse)
                .transpose()
                .map_err(|message: String| {
                    HubApiResponse::error(400, "invalid_argument", message)
                })?,
            thread: self.thread,
            kind: self.kind,
            body: self.body,
            title: self.title,
            expects_reply: self.expects_reply,
            priority: self.priority.unwrap_or_default(),
            reply_to: self.reply_to,
            resolve: self.resolve,
            refs: self.refs,
            attachments: self.attachments,
            choices: self.choices,
            answer: None,
            ask: None,
            ask_answer: None,
            composed: false,
            project: self.project,
            thread_type: self.thread_type,
            extra_participants: Vec::new(),
            idempotency_key: self.idempotency_key,
            not_before: self.not_before,
            task: self.task,
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SubscribeBody {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    topics: Vec<String>,
    #[serde(default)]
    threads: Vec<String>,
    #[serde(default)]
    principals: Vec<String>,
    #[serde(default)]
    remove: Option<String>,
    #[serde(default)]
    webhook: Option<super::webhooks::WebhookRequest>,
    #[serde(default)]
    remove_webhook: Option<String>,
}

impl SubscribeBody {
    fn into_request(self) -> SubscribeRequest {
        SubscribeRequest {
            id: self.id,
            paths: self.paths,
            topics: self.topics,
            threads: self.threads,
            principals: self.principals,
            remove: self.remove,
            webhook: self.webhook,
            remove_webhook: self.remove_webhook,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vault(config: &str) -> (tempfile::TempDir, VaultPaths) {
        let temporary = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temporary.path().join(".vulcan")).unwrap();
        std::fs::write(temporary.path().join(".vulcan/config.toml"), config).unwrap();
        let paths = VaultPaths::new(temporary.path());
        (temporary, paths)
    }

    fn call(
        paths: &VaultPaths,
        method: &str,
        path: &str,
        query: &str,
        body: &str,
    ) -> HubApiResponse {
        handle_hub_api(
            paths,
            &HubCaller::human_via("eric", "web"),
            None,
            &HubApiRequest {
                method,
                path,
                query,
                body: body.as_bytes(),
                content_type: Some("application/json"),
            },
        )
    }

    #[test]
    fn what_waits_on_a_reply_is_listed_through_the_api() {
        let (_temporary, paths) =
            vault("[hub]\nenabled = true\n\n[hub.humans.eric]\n\n[hub.humans.anna]\n");
        let anna = HubCaller::human_via("anna", "web");
        // A standup makes no ask, so only this view shows the question.
        let posted = handle_hub_api(
            &paths,
            &anna,
            None,
            &HubApiRequest {
                method: "POST",
                path: "post",
                query: "",
                body: br#"{"to":"human:eric","body":"Blocked on review?","expects_reply":true,"thread_type":"standup"}"#,
                content_type: Some("application/json"),
            },
        );
        assert_eq!(posted.status, 200, "{}", posted.body);
        let awaiting = call(&paths, "GET", "inbox/awaiting", "limit=5", "");
        assert_eq!(awaiting.status, 200, "{}", awaiting.body);
        assert_eq!(awaiting.body["items"][0]["body"], "Blocked on review?");
        assert_eq!(awaiting.body["asks"], serde_json::json!([]));
        assert_eq!(call(&paths, "POST", "inbox/awaiting", "", "").status, 405);
    }

    #[test]
    fn a_thread_is_marked_read_through_the_api() {
        let (_temporary, paths) =
            vault("[hub]\nenabled = true\n\n[hub.humans.eric]\n\n[hub.humans.anna]\n");
        let anna = HubCaller::human_via("anna", "web");
        let mut threads = Vec::new();
        for body in ["Standup", "Later"] {
            let posted = handle_hub_api(
                &paths,
                &anna,
                None,
                &HubApiRequest {
                    method: "POST",
                    path: "post",
                    query: "",
                    body: format!(r#"{{"to":"human:eric","body":"{body}"}}"#).as_bytes(),
                    content_type: Some("application/json"),
                },
            );
            assert_eq!(posted.status, 200, "{}", posted.body);
            threads.push(posted.body["thread"]["id"].as_str().unwrap().to_string());
        }
        assert_eq!(call(&paths, "GET", "unread", "", "").body["unread"], 2);

        let read = call(
            &paths,
            "POST",
            &format!("threads/{}/read", threads[0]),
            "",
            "",
        );
        assert_eq!(read.status, 200, "{}", read.body);
        assert_eq!(read.body["thread"], threads[0].as_str());
        assert_eq!(read.body["unread"], 1);
        let listed = call(&paths, "GET", "inbox/threads", "", "");
        assert_eq!(
            listed.body["threads"][0]["thread"]["id"],
            threads[1].as_str()
        );
        assert_eq!(listed.body["unread"], 1);

        let empty_object = call(
            &paths,
            "POST",
            &format!("threads/{}/read", threads[1]),
            "",
            "{}",
        );
        assert_eq!(empty_object.body["unread"], 0, "{}", empty_object.body);
        let unknown = call(&paths, "POST", "threads/01NOPE/read", "", "");
        assert_eq!(unknown.status, 400, "{}", unknown.body);
        let malformed = call(
            &paths,
            "POST",
            &format!("threads/{}/read", threads[1]),
            "",
            r#"{"through":"x"}"#,
        );
        assert_eq!(malformed.status, 400);
    }

    #[test]
    fn threads_get_a_project_and_type_and_change_through_the_api() {
        let (_temporary, paths) = vault(
            "[hub]\nenabled = true\n\n[hub.topics.general]\ndescription = \"All.\"\n\n\
             [hub.humans.eric]\n\n[hub.roles]\noperator = [\"human:eric\"]\n\n\
             [hub.projects]\nnames = [\"infra\", \"shop\"]\n",
        );
        assert_eq!(call(&paths, "GET", "me", "", "").body["triage"], true);
        assert_eq!(
            call(&paths, "GET", "capabilities", "", "").body["meta"],
            true
        );
        let posted = call(
            &paths,
            "POST",
            "post",
            "",
            r#"{"to":"topic:general","title":"Disk","body":"Full.","project":"INFRA","thread_type":"report"}"#,
        );
        assert_eq!(posted.status, 200, "{}", posted.body);
        assert_eq!(posted.body["thread"]["project"], "infra");
        assert_eq!(posted.body["thread"]["type"], "report");
        let id = posted.body["thread"]["id"].as_str().unwrap().to_string();
        let other = call(
            &paths,
            "POST",
            "post",
            "",
            r#"{"to":"topic:general","title":"Cart","body":"Broken.","project":"nope"}"#,
        );
        assert_eq!(other.status, 200, "{}", other.body);
        assert!(other.body["hints"][0]
            .as_str()
            .unwrap()
            .contains("unknown project"));
        let other_id = other.body["thread"]["id"].as_str().unwrap().to_string();

        let listed = call(&paths, "GET", "threads", "project=infra", "");
        assert_eq!(listed.body["threads"].as_array().unwrap().len(), 1);
        assert_eq!(listed.body["threads"][0]["id"], id.as_str());
        let none = call(&paths, "GET", "threads", "project=none", "");
        assert_eq!(none.body["threads"][0]["id"], other_id.as_str());

        // A dry run reports the change; the call makes it.
        let path = format!("threads/{other_id}/meta");
        // A misspelt key is refused.
        let misspelt = call(&paths, "POST", &path, "", r#"{"fields":{"archive":true}}"#);
        assert_eq!(misspelt.status, 400, "{}", misspelt.body);
        assert!(misspelt.body.to_string().contains("unknown thread field"));
        let dry = call(
            &paths,
            "POST",
            &path,
            "",
            r#"{"fields":{"archived":true,"title":"Cart broken"},"dry_run":true}"#,
        );
        assert_eq!(dry.status, 200, "{}", dry.body);
        assert_eq!(dry.body["dry_run"], true);
        assert_eq!(dry.body["changes"]["title"], "Cart broken");
        assert_eq!(
            call(&paths, "GET", "threads", "", "").body["threads"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let done = call(
            &paths,
            "POST",
            &path,
            "",
            r#"{"fields":{"archived":true,"project":"shop"}}"#,
        );
        assert_eq!(done.status, 200, "{}", done.body);
        assert_eq!(done.body["thread"]["archived"], true);
        let open = call(&paths, "GET", "threads", "", "");
        assert_eq!(open.body["threads"].as_array().unwrap().len(), 1);
        let archived = call(&paths, "GET", "threads", "archived=only", "");
        assert_eq!(archived.body["threads"][0]["id"], other_id.as_str());
        assert_eq!(archived.body["threads"][0]["project"], "shop");
        assert_eq!(
            call(&paths, "GET", "threads", "archived=sometimes", "").status,
            400
        );
        // `null` clears; unknown keys and empty changes are refused.
        let cleared = call(&paths, "POST", &path, "", r#"{"fields":{"project":null}}"#);
        assert_eq!(cleared.status, 200, "{}", cleared.body);
        assert_eq!(cleared.body["changes"]["project"], Value::Null);
        assert_eq!(
            call(&paths, "POST", &path, "", r#"{"fields":{"owner":"x"}}"#).status,
            400
        );
        assert_eq!(
            call(&paths, "POST", &path, "", r#"{"fields":{}}"#).status,
            400
        );
    }

    #[test]
    fn asks_are_made_listed_answered_and_taken_back_through_the_api() {
        let (_temporary, paths) =
            vault("[hub]\nenabled = true\n\n[hub.humans.eric]\n\n[hub.humans.anna]\n");
        let capabilities = call(&paths, "GET", "capabilities", "", "");
        assert_eq!(capabilities.status, 200);
        assert_eq!(capabilities.body["asks"], true);
        assert_eq!(capabilities.body["format"], 2);

        // Anna asks Eric (people may ask too).
        let anna = HubCaller::human_via("anna", "web");
        let asked = handle_hub_api(
            &paths,
            &anna,
            None,
            &HubApiRequest {
                method: "POST",
                path: "ask",
                query: "",
                body: br#"{"to":"human:eric","type":"decision","title":"Lunch","body":"Where?","choices":["Pizza","Sushi"]}"#,
                content_type: Some("application/json"),
            },
        );
        assert_eq!(asked.status, 200, "{}", asked.body);
        let id = asked.body["ask"]["id"].as_str().unwrap().to_string();
        let listed = call(&paths, "GET", "asks", "", "");
        assert_eq!(listed.body["asks"][0]["id"], id.as_str());
        assert_eq!(
            listed.body["asks"][0]["buttons"],
            serde_json::json!(["Pizza", "Sushi"])
        );

        let answered = call(
            &paths,
            "POST",
            &format!("asks/{id}/answer"),
            "",
            r#"{"choice":"sushi"}"#,
        );
        assert_eq!(answered.status, 200, "{}", answered.body);
        assert_eq!(answered.body["ask"]["answer"]["choice"], "Sushi");
        let again = call(
            &paths,
            "POST",
            &format!("asks/{id}/answer"),
            "",
            r#"{"choice":"Pizza"}"#,
        );
        assert_eq!(again.status, 409, "{}", again.body);
        let back = call(&paths, "POST", &format!("asks/{id}/retract"), "", "");
        assert_eq!(back.status, 200, "{}", back.body);
        assert_eq!(back.body["ask"]["state"], "pending");
        let shown = call(&paths, "GET", &format!("asks/{id}"), "", "");
        assert_eq!(shown.body["state"], "pending");
        assert_eq!(
            call(&paths, "POST", &format!("asks/{id}/nope"), "", "").status,
            404
        );
        assert_eq!(call(&paths, "GET", "asks", "filter=odd", "").status, 400);
        assert_eq!(call(&paths, "DELETE", "asks", "", "").status, 405);
        let forwarded = call(
            &paths,
            "POST",
            &format!("asks/{id}/forward"),
            "",
            r#"{"to":"human:anna"}"#,
        );
        // Anna asked it: it never goes back to its asker.
        assert_eq!(forwarded.status, 400, "{}", forwarded.body);
        let mine = handle_hub_api(
            &paths,
            &anna,
            None,
            &HubApiRequest {
                method: "GET",
                path: "asks",
                query: "filter=mine",
                body: b"",
                content_type: None,
            },
        );
        assert_eq!(mine.body["asks"][0]["id"], id.as_str());
    }

    #[test]
    fn delayed_posts_are_listed_and_called_off_through_the_api() {
        let (_temporary, paths) = vault(
            "[hub]\nenabled = true\n\n[hub.topics.general]\ndescription = \"All.\"\n\n\
             [hub.humans.eric]\n",
        );
        let posted = call(
            &paths,
            "POST",
            "post",
            "",
            r#"{"to":"topic:general","title":"Later","body":"Tomorrow","not_before":"1d"}"#,
        );
        assert_eq!(posted.status, 200, "{}", posted.body);
        let id = posted.body["post"]["id"].as_str().unwrap().to_string();
        assert!(posted.body["not_before"].is_string());
        let listed = call(&paths, "GET", "scheduled", "", "");
        assert_eq!(listed.body["scheduled"][0]["post"]["id"], id.as_str());
        assert_eq!(listed.body["scheduled"][0]["thread"]["title"], "Later");

        let cancelled = call(&paths, "POST", &format!("scheduled/{id}/cancel"), "", "{}");
        assert_eq!(cancelled.status, 200, "{}", cancelled.body);
        assert_eq!(cancelled.body["replayed"], false);
        assert_eq!(
            call(&paths, "GET", "scheduled", "", "").body["scheduled"],
            serde_json::json!([])
        );
        assert_eq!(
            call(&paths, "POST", "scheduled/01NOSUCHPOST/cancel", "", "{}").status,
            404
        );
        assert_eq!(call(&paths, "POST", "scheduled", "", "{}").status, 405);
    }

    #[test]
    fn operators_list_webhooks_by_host_without_secrets() {
        let (_temporary, paths) = vault(
            "[hub]\nenabled = true\n\n[hub.humans.eric]\n\n[hub.humans.ana]\n\n\
             [hub.roles]\noperator = [\"human:eric\"]\n\n\
             [hub.webhooks]\nallowed_hosts = [\"hooks.example.test\"]\n",
        );
        let config = vulcan_core::load_vault_config(&paths).config.hub;
        let hub = Hub::open(&paths, &config).unwrap();
        let agent = HubCaller {
            grant_key: "01AGENT".to_string(),
            grant_name: "sprites".to_string(),
            session: Some("worker-1".to_string()),
            human: None,
            access: vulcan_core::HubGrant::from_config(
                &vulcan_core::HubPermissionConfig::post_all(),
            ),
            read_paths: None,
            read_profiles: Vec::new(),
            read_hooked: false,
        };
        hub.register_webhook(
            &agent,
            &crate::hub::webhooks::WebhookRequest {
                url: "https://hooks.example.test/private-path-token".to_string(),
                secret: "a-doorbell-secret-0123".to_string(),
                ttl: None,
            },
            jiff::Timestamp::now(),
        )
        .unwrap();
        let listed = call(&paths, "GET", "webhooks", "", "");
        assert_eq!(listed.status, 200, "{}", listed.body);
        let webhook = &listed.body["webhooks"][0];
        assert_eq!(webhook["grant"], "sprites");
        assert_eq!(webhook["session"], "worker-1");
        assert_eq!(webhook["host"], "hooks.example.test");
        let text = listed.body.to_string();
        assert!(!text.contains("private-path-token") && !text.contains("doorbell-secret"));

        let request = HubApiRequest {
            method: "GET",
            path: "webhooks",
            query: "",
            body: b"",
            content_type: None,
        };
        for caller in [HubCaller::human_via("ana", "web"), agent] {
            assert_eq!(handle_hub_api(&paths, &caller, None, &request).status, 403);
        }
    }

    #[test]
    fn the_api_answers_with_hub_shapes_and_http_statuses() {
        let (_temporary, paths) = vault(
            "[hub]\nenabled = true\n\n[hub.topics.general]\ndescription = \"All.\"\n\n\
             [hub.humans.eric]\n\n[hub.roles]\noperator = [\"human:eric\"]\n\n\
             [hub.roles.dispatcher]\nholders = [\"grant:hub-sprite\"]\ndescription = \"Dev work.\"\n",
        );
        let roles = call(&paths, "GET", "roles", "", "");
        assert_eq!(
            roles.body,
            json!([{"name": "dispatcher", "description": "Dev work."}, {"name": "operator"}])
        );
        assert_eq!(call(&paths, "POST", "roles", "", "").status, 405);
        let me = call(&paths, "GET", "me", "", "");
        assert_eq!(me.body["human"], "eric");
        assert_eq!(me.body["operator"], true);
        let posted = call(
            &paths,
            "POST",
            "post",
            "",
            r#"{"to":"topic:general","title":"T","body":"Hi"}"#,
        );
        assert_eq!(posted.status, 200, "{}", posted.body);
        let thread = posted.body["thread"]["id"].as_str().unwrap();
        let page = call(&paths, "GET", &format!("threads/{thread}"), "", "");
        assert_eq!(page.body["posts"][0]["body"], "Hi");
        let checked = call(
            &paths,
            "POST",
            "post",
            "",
            &format!(r#"{{"thread":"{thread}","body":"Not yet","dry_run":true}}"#),
        );
        assert_eq!(checked.status, 200, "{}", checked.body);
        assert_eq!(checked.body["dry_run"], true);
        assert_eq!(checked.body["post"]["starts_thread"], false);
        let page = call(&paths, "GET", &format!("threads/{thread}"), "", "");
        assert_eq!(
            page.body["posts"].as_array().unwrap().len(),
            1,
            "a dry run posts nothing"
        );
        assert_eq!(call(&paths, "GET", "unread", "", "").body["unread"], 0);
        assert_eq!(call(&paths, "POST", "unread", "", "").status, 405);
        assert_eq!(
            call(&paths, "GET", "threads", "state=bogus", "").status,
            400
        );
        assert_eq!(call(&paths, "GET", "threads/nope", "", "").status, 400);
        assert_eq!(call(&paths, "POST", "topics", "", "").status, 405);
        assert_eq!(call(&paths, "POST", "post", "", "{").status, 400);
        assert_eq!(call(&paths, "GET", "requests", "", "").status, 403);
        assert_eq!(call(&paths, "GET", "unknown", "", "").status, 404);

        // Files: upload, attach, fetch.
        let uploaded = call(
            &paths,
            "POST",
            "blobs",
            "type=text/plain&name=a.txt",
            "file body",
        );
        assert_eq!(uploaded.status, 200, "{}", uploaded.body);
        let attach = uploaded.body["attach"].as_str().unwrap().to_string();
        let posted = call(
            &paths,
            "POST",
            "post",
            "",
            &format!(r#"{{"thread":"{thread}","body":"See file","attachments":["{attach}"]}}"#),
        );
        assert_eq!(posted.status, 200, "{}", posted.body);
        assert_eq!(posted.body["post"]["attachments"][0]["name"], "a.txt");
        let hash = &attach["sha256:".len()..];
        let fetched = call(&paths, "GET", &format!("blobs/{hash}"), "", "");
        let (descriptor, bytes) = *fetched.file.unwrap();
        assert_eq!(bytes, b"file body");
        assert_eq!(descriptor.media_type, "text/plain");
        assert_eq!(
            call(&paths, "GET", &format!("blobs/{}", "0".repeat(64)), "", "").status,
            404
        );
        let missing = call(
            &paths,
            "POST",
            "post",
            "",
            &format!(
                r#"{{"thread":"{thread}","body":"x","attachments":["sha256:{}"]}}"#,
                "0".repeat(64)
            ),
        );
        assert_eq!(missing.status, 400);
    }

    #[test]
    fn the_shared_views_are_served_read_only() {
        let (_temporary, paths) = vault(
            "[hub]\nenabled = true\n\n[hub.topics.general]\ndescription = \"All.\"\n\n\
             [hub.humans.eric]\n\n[hub.roles]\noperator = [\"human:eric\"]\n\n\
             [hub.roles.dispatcher]\nholders = [\"grant:hub-sprite\"]\ndescription = \"Dev work.\"\n",
        );
        let posted = call(
            &paths,
            "POST",
            "post",
            "",
            r#"{"to":"topic:general","title":"T","body":"Hi"}"#,
        );
        assert_eq!(posted.status, 200, "{}", posted.body);
        let thread = posted.body["thread"]["id"].as_str().unwrap();
        let addresses = call(&paths, "GET", "addresses", "", "").body;
        assert_eq!(addresses[0]["address"], "@dispatcher");
        assert_eq!(addresses[0]["description"], "Dev work.");
        assert_eq!(addresses[2]["address"], "topic:general");
        assert_eq!(
            call(&paths, "GET", "summary", "", "").body,
            json!({"unread": 0, "questions": 0, "scheduled": 0})
        );
        let threads = call(&paths, "GET", "inbox/threads", "", "");
        assert_eq!(threads.status, 200, "{}", threads.body);
        assert_eq!(threads.body["threads"], json!([]));
        assert_eq!(call(&paths, "POST", "inbox/threads", "", "").status, 405);
        let tail = call(
            &paths,
            "GET",
            &format!("threads/{thread}/tail"),
            "limit=1",
            "",
        );
        assert_eq!(tail.status, 200, "{}", tail.body);
        assert_eq!(tail.body["posts"][0]["body"], "Hi");
        assert_eq!(tail.body["earlier"], 0);
    }

    #[test]
    fn a_vault_without_a_hub_has_no_api() {
        let (_temporary, paths) = vault("");
        assert_eq!(call(&paths, "GET", "topics", "", "").status, 404);
    }

    #[test]
    fn task_references_and_logs_go_through_the_api() {
        let (temporary, paths) = vault(
            "[hub]\nenabled = true\n\n[hub.humans.eric]\n\n[hub.topics.coordination]\ndescription = \"C\"\n",
        );
        std::fs::create_dir_all(temporary.path().join("TaskNotes/Tasks")).unwrap();
        std::fs::write(
            temporary.path().join("TaskNotes/Tasks/Ship it.md"),
            "---\ntitle: Ship it\nstatus: open\ntags: [task]\nid: ship it+1\n---\n",
        )
        .unwrap();
        vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
        let posted = call(
            &paths,
            "POST",
            "post",
            "",
            r#"{"to":"topic:coordination","body":"Shipping","task":"ship it+1"}"#,
        );
        assert_eq!(posted.status, 200, "{}", posted.body);
        assert_eq!(posted.body["thread"]["task"]["state"], "linked");
        assert_eq!(posted.body["thread"]["task"]["title"], "Ship it");
        let thread = posted.body["thread"]["id"].as_str().unwrap().to_string();
        let work = call(&paths, "GET", "work", "", "");
        assert_eq!(work.body["tasks"][0]["slug"], "ship it+1");
        assert_eq!(work.body["tasks"][0]["threads"], 1);
        // Slugs travel percent-encoded, spaces and plus signs included.
        let listed = call(&paths, "GET", "tasks/ship%20it%2B1/threads", "", "");
        assert_eq!(listed.status, 200, "{}", listed.body);
        assert_eq!(listed.body["threads"][0]["thread"]["id"], thread.as_str());
        let cleared = call(
            &paths,
            "POST",
            &format!("threads/{thread}/task"),
            "",
            r#"{"task":null}"#,
        );
        assert_eq!(cleared.status, 200, "{}", cleared.body);
        assert!(cleared.body["thread"].get("task").is_none());
        let set = call(
            &paths,
            "POST",
            &format!("threads/{thread}/task"),
            "",
            r#"{"task":"ship it+1"}"#,
        );
        assert_eq!(set.body["thread"]["task"]["state"], "linked");
        let logged = call(
            &paths,
            "POST",
            "tasks/ship%20it%2B1/log",
            "",
            r#"{"text":"Released","post":true}"#,
        );
        assert_eq!(logged.status, 200, "{}", logged.body);
        assert_eq!(logged.body["post"]["thread"]["id"], thread.as_str());
        let note =
            std::fs::read_to_string(temporary.path().join("TaskNotes/Tasks/Ship it.md")).unwrap();
        assert!(note.contains("## Log\n- "), "{note}");
        assert!(note.contains(": Released"), "{note}");
        assert_eq!(
            call(&paths, "GET", "tasks/ship%20it%2B1/log", "", "").status,
            405
        );
        assert_eq!(call(&paths, "GET", "tasks/a/b/threads", "", "").status, 404);
    }
}
