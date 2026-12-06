//! The hub's JSON API: one transport-neutral surface over the hub core, which
//! the operator web UI and other HTTP clients use. It has no shapes of its
//! own: every response is what the hub core returns.
//!
//! Paths are relative to the API root (`topics`, `threads/<id>`, …).

use serde::Deserialize;
use serde_json::{json, Value};
use vulcan_core::VaultPaths;

use super::{
    Hub, HubCaller, HubError, PostRequest, Priority, SubscribeRequest, ThreadStateFilter,
    DEFAULT_PAGE,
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
}

#[derive(Debug, Clone, PartialEq)]
pub struct HubApiResponse {
    pub status: u16,
    pub body: Value,
}

impl HubApiResponse {
    fn ok(body: Value) -> Self {
        Self { status: 200, body }
    }

    fn error(status: u16, code: &str, message: impl Into<String>) -> Self {
        Self {
            status,
            body: json!({ "error": { "code": code, "message": message.into() } }),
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
        .is_some_and(|members| members.contains(&member))
}

/// Serves one API request for `caller` in the vault at `paths`. The request
/// log is device-wide: only pass `request_log` for operators.
#[must_use]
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
        })),
        ("GET", "topics") => Ok(json!(hub.topics(caller))),
        ("GET", "inbox") => hub
            .inbox(
                caller,
                query.number("mark_read_through"),
                query.limit(),
                now,
            )
            .map(|page| to_value(&page)),
        ("GET", "threads") => match query.state() {
            Ok(state) => hub
                .threads(
                    caller,
                    query.get("topic"),
                    state,
                    query.number("before"),
                    query.limit(),
                    now,
                )
                .map(|list| to_value(&list)),
            Err(response) => return response,
        },
        ("GET", thread) if thread.starts_with("threads/") => hub
            .thread(
                caller,
                &thread["threads/".len()..],
                query.number("after"),
                query.limit(),
                now,
            )
            .map(|page| to_value(&page)),
        ("POST", "post") => match parse::<PostBody>(request.body) {
            Ok(body) => match body.into_request() {
                Ok(post) => hub
                    .post(caller, &post, now)
                    .map(|outcome| to_value(&outcome)),
                Err(response) => return response,
            },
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
        ("GET", "feed") => hub
            .feed(
                caller,
                query.number("after").unwrap_or(0),
                query.limit(),
                now,
            )
            .map(|page| to_value(&page)),
        ("GET", requests_path)
            if requests_path == "requests" || requests_path.starts_with("requests/") =>
        {
            return requests(request_log, requests_path, &query);
        }
        (
            _,
            "me" | "topics" | "inbox" | "threads" | "post" | "subscriptions" | "subscribe" | "feed"
            | "requests",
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
        limit: query.limit(),
    }) {
        Ok(records) => HubApiResponse::ok(json!({ "requests": records })),
        Err(error) => HubApiResponse::error(500, "failed", error),
    }
}

fn to_value(value: &impl serde::Serialize) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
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
        self.number("limit")
            .and_then(|limit| usize::try_from(limit).ok())
            .unwrap_or(DEFAULT_PAGE)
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
    idempotency_key: Option<String>,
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
            idempotency_key: self.idempotency_key,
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
            },
        )
    }

    #[test]
    fn the_api_answers_with_hub_shapes_and_http_statuses() {
        let (_temporary, paths) = vault(
            "[hub]\nenabled = true\n\n[hub.topics.general]\ndescription = \"All.\"\n\n\
             [hub.humans.eric]\n\n[hub.roles]\noperator = [\"human:eric\"]\n",
        );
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
        assert_eq!(
            call(&paths, "GET", "threads", "state=bogus", "").status,
            400
        );
        assert_eq!(call(&paths, "GET", "threads/nope", "", "").status, 400);
        assert_eq!(call(&paths, "POST", "topics", "", "").status, 405);
        assert_eq!(call(&paths, "POST", "post", "", "{").status, 400);
        assert_eq!(call(&paths, "GET", "requests", "", "").status, 403);
        assert_eq!(call(&paths, "GET", "unknown", "", "").status, 404);
    }

    #[test]
    fn a_vault_without_a_hub_has_no_api() {
        let (_temporary, paths) = vault("");
        assert_eq!(call(&paths, "GET", "topics", "", "").status, 404);
    }
}
