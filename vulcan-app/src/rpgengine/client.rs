//! The blocking HTTP client for rpg-engine's sync API, `/v1/sync` or
//! `/v2/sync`.
//!
//! v2 is read into the same model as v1, so the engines need not tell them
//! apart: a feed over every wiki of the token is narrowed to the route's,
//! its cursor comes from `GET /cursor`, tombstones (pages a vault deleted)
//! read as deletes, `{wiki, page}` references as page ids, and files go up
//! wiki by wiki.

use super::{
    file_hash, is_valid_id, normalize_base_url, page_ref, By, Canonical, Capabilities, CreatePage,
    FeedPage, FeedResult, Listing, Page, PageEntry, PageResult, Refusal, RpgEngineApi, RpgError,
    UpdatePage, Wiki, WriteDiagnostic, WriteResult, Written, API_VERSION, API_VERSION_2,
};
use crate::http_retry::{exponential_backoff, retry_after_delay};
use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::header::CONTENT_LENGTH;
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::Read;
use std::thread;
use std::time::{Duration, Instant};

/// Limits for one client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RpgEngineClientOptions {
    pub timeout: Duration,
    pub max_retries: u32,
    /// The largest response body accepted.
    pub max_response_bytes: u64,
    /// Reads a minute the client keeps to; the server's own limit (600)
    /// when the capability document gives none.
    pub reads_per_minute: u32,
    /// Writes a minute the client keeps to; rpg-engine's (120) when the
    /// capability document gives none.
    pub writes_per_minute: u32,
    /// Writes the server lets through at once before pacing them at
    /// `writes_per_minute`; rpg-engine's (10) when the capability document
    /// gives none.
    pub write_burst: u32,
    /// The API version spoken: 1 (`/v1/sync`) or 2 (`/v2/sync`).
    pub api_version: u32,
}

impl Default for RpgEngineClientOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            max_retries: 3,
            max_response_bytes: 16 * 1024 * 1024,
            reads_per_minute: 600,
            writes_per_minute: 120,
            write_burst: 10,
            api_version: API_VERSION,
        }
    }
}

/// A sync API at `base_url`, authenticated with an integration token.
pub struct HttpRpgEngineClient {
    client: Client,
    base_url: String,
    token: String,
    options: RpgEngineClientOptions,
    /// When the reads of the last minute were sent, to stay inside the
    /// server's read budget instead of meeting its 429s.
    sent: RefCell<VecDeque<Instant>>,
    /// The writes' own budget: a bucket of `write_burst` refilled at
    /// `writes_per_minute`, as the server keeps it.
    written: RefCell<WriteBucket>,
}

impl std::fmt::Debug for HttpRpgEngineClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HttpRpgEngineClient")
            .field("base_url", &self.base_url)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

/// The error body the API sends (`{error, params, message}`).
#[derive(serde::Deserialize)]
struct ErrorBody {
    #[serde(default)]
    error: String,
}

impl HttpRpgEngineClient {
    /// A client for `base_url`.
    ///
    /// # Errors
    ///
    /// When the URL is unusable, the token is empty, or the HTTP client
    /// cannot be built.
    pub fn new(
        base_url: &str,
        token: String,
        options: RpgEngineClientOptions,
    ) -> Result<Self, RpgError> {
        let base_url = normalize_base_url(base_url).map_err(RpgError::Protocol)?;
        if token.trim().is_empty() {
            return Err(RpgError::Unauthorized);
        }
        if options.api_version != API_VERSION && options.api_version != API_VERSION_2 {
            return Err(RpgError::Incompatible(format!(
                "API version {} is not one this Vulcan speaks ({API_VERSION} or {API_VERSION_2})",
                options.api_version
            )));
        }
        let client = Client::builder()
            .timeout(options.timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| RpgError::Transport("failed to build the HTTP client".to_string()))?;
        Ok(Self {
            client,
            base_url,
            token,
            options: RpgEngineClientOptions {
                max_retries: options.max_retries.min(10),
                reads_per_minute: options.reads_per_minute.max(1),
                writes_per_minute: options.writes_per_minute.max(1),
                write_burst: options.write_burst.max(1),
                ..options
            },
            sent: RefCell::new(VecDeque::new()),
            written: RefCell::new(WriteBucket::full(options.write_burst.max(1))),
        })
    }

    /// Keeps to `writes_per_minute` from now on.
    pub fn set_writes_per_minute(&mut self, writes_per_minute: u32) {
        self.options.writes_per_minute = writes_per_minute.max(1);
    }

    /// Sends at most `write_burst` writes at once from now on.
    pub fn set_write_burst(&mut self, write_burst: u32) {
        self.options.write_burst = write_burst.max(1);
        let mut bucket = self.written.borrow_mut();
        bucket.tokens = bucket.tokens.min(f64::from(self.options.write_burst));
    }

    /// The normalized base URL, which identifies the server in route state.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Keeps to `reads_per_minute` from now on, such as the limit the
    /// capability document announced.
    pub fn set_reads_per_minute(&mut self, reads_per_minute: u32) {
        self.options.reads_per_minute = reads_per_minute.max(1);
    }

    fn url(&self, path: &str) -> String {
        format!("{}/v{}/sync{path}", self.base_url, self.options.api_version)
    }

    fn v2(&self) -> bool {
        self.options.api_version == API_VERSION_2
    }

    /// v2's cursor at now for every wiki of the token (`GET /cursor`).
    fn cursor_now(&self) -> Result<String, RpgError> {
        #[derive(serde::Deserialize)]
        struct Cursor {
            cursor: String,
        }
        let response = self.get("cursor read", &self.url("/cursor"), true)?;
        if !response.status().is_success() {
            return Err(status_error("cursor read", response.status()));
        }
        let cursor: Cursor = self.json("cursor", response)?;
        if cursor.cursor.is_empty() {
            return Err(RpgError::Protocol(
                "rpg-engine answered the cursor read without a cursor".to_string(),
            ));
        }
        Ok(cursor.cursor)
    }

    /// Where a file of a page goes up or is checked: v1 per page, v2 per
    /// wiki.
    fn file_url(&self, wiki: &str, id: &str, rest: &str) -> Result<String, RpgError> {
        if self.v2() {
            checked_id("wiki", wiki)?;
            Ok(self.url(&format!("/wikis/{wiki}/files{rest}")))
        } else {
            Ok(self.url(&Self::page_url(wiki, id, &format!("/files{rest}"))?))
        }
    }

    /// Waits until one more read fits in the last minute's budget.
    fn pace(&self) {
        pace_window(&self.sent, self.options.reads_per_minute);
    }

    /// Sends what `build` makes, retrying rate limits, server errors, and
    /// connection failures with backoff (`Retry-After` when given). Writes
    /// keep to their own budget; retrying them is safe because each carries
    /// an `Idempotency-Key`, so a write the server already did replays.
    fn send(
        &self,
        operation: &str,
        write: bool,
        build: impl Fn() -> RequestBuilder,
    ) -> Result<Response, RpgError> {
        let mut attempt = 0;
        loop {
            if write {
                let wait = self.written.borrow_mut().take(
                    Instant::now(),
                    self.options.writes_per_minute,
                    self.options.write_burst,
                );
                thread::sleep(wait);
            } else {
                self.pace();
            }
            let retry_delay = match build().send() {
                Ok(response)
                    if attempt < self.options.max_retries
                        && (response.status() == StatusCode::TOO_MANY_REQUESTS
                            || response.status().is_server_error()) =>
                {
                    retry_after_delay(response.headers())
                        .unwrap_or_else(|| exponential_backoff(attempt))
                }
                Ok(response) => return Ok(response),
                Err(error)
                    if attempt < self.options.max_retries
                        && (error.is_timeout() || error.is_connect()) =>
                {
                    exponential_backoff(attempt)
                }
                Err(error) => return Err(transport_error(operation, &error)),
            };
            thread::sleep(retry_delay);
            attempt += 1;
        }
    }

    /// A write: `method` on `url` with a JSON `body` (or raw `bytes`),
    /// `If-Match` when given, and an `Idempotency-Key` made from the whole
    /// request, so the same request is the same key and a retry replays.
    fn write(
        &self,
        operation: &str,
        method: &Method,
        url: &str,
        if_match: Option<&str>,
        body: WriteBody<'_>,
    ) -> Result<Response, RpgError> {
        let (bytes, content_type): (Vec<u8>, &str) = match body {
            WriteBody::None => (Vec::new(), ""),
            WriteBody::Json(value) => (
                serde_json::to_vec(value).map_err(|_| {
                    RpgError::Protocol(format!("the {operation} request could not be encoded"))
                })?,
                "application/json; charset=utf-8",
            ),
            WriteBody::Bytes(bytes) => (bytes.to_vec(), "application/octet-stream"),
            WriteBody::Text(text) => (text.as_bytes().to_vec(), "application/json; charset=utf-8"),
        };
        let mut hasher = blake3::Hasher::new();
        hasher.update(method.as_str().as_bytes());
        hasher.update(b"\n");
        hasher.update(url.as_bytes());
        hasher.update(b"\n");
        hasher.update(if_match.unwrap_or("").as_bytes());
        hasher.update(b"\n");
        hasher.update(&bytes);
        let key = hasher.finalize().to_hex().to_string();
        // Dry runs and canonicalisation change nothing: rpg-engine counts
        // them as reads.
        let budgeted = !(url.contains("dry_run=1") || url.ends_with("/canonical"));
        self.send(operation, budgeted, || {
            let mut request = self
                .client
                .request(method.clone(), url)
                .bearer_auth(&self.token)
                .header("Accept", "application/json")
                .header("Idempotency-Key", &key);
            if let Some(rev) = if_match {
                request = request.header("If-Match", format!("\"{rev}\""));
            }
            if !content_type.is_empty() {
                request = request
                    .header("Content-Type", content_type)
                    .body(bytes.clone());
            }
            request
        })
    }

    /// A write's answer as a [`WriteResult`]; `None` for a success whose
    /// body is not a page (a delete).
    fn write_result(
        &self,
        operation: &str,
        response: Response,
        page_answer: bool,
    ) -> Result<Option<WriteResult>, RpgError> {
        let status = response.status();
        if status.is_success() {
            if !page_answer {
                return Ok(None);
            }
            let written: Written = self.json(operation, response)?;
            return Ok(Some(WriteResult::Written(Box::new(written))));
        }
        if status == StatusCode::UNAUTHORIZED {
            return Err(RpgError::Unauthorized);
        }
        if status.is_redirection()
            || (status.is_server_error() && status != StatusCode::SERVICE_UNAVAILABLE)
        {
            return Err(status_error(operation, status));
        }
        let bytes = bounded_body(response, self.options.max_response_bytes)?;
        let body: RefusalBody = serde_json::from_slice(&bytes).unwrap_or_default();
        // A 503 still busy after the retries is an error, except when a
        // split update's narrowing landed first (`sync.busy` with
        // `partial`): its page as it is now must reach the route state.
        if status.is_server_error() && !body.partial {
            return Err(status_error(operation, status));
        }
        if status == StatusCode::PRECONDITION_FAILED {
            return Ok(Some(WriteResult::Stale {
                rev: body.params.rev.unwrap_or_default(),
                hash: body.params.hash.unwrap_or_default(),
                modified: body.params.modified,
                by: body.params.by,
            }));
        }
        let partial = if body.partial {
            serde_json::from_slice::<Written>(&bytes).ok().map(Box::new)
        } else {
            None
        };
        Ok(Some(WriteResult::Refused(Box::new(Refusal {
            status: status.as_u16(),
            code: if body.error.is_empty() {
                format!("http.{}", status.as_u16())
            } else {
                body.error
            },
            message: body.message.chars().take(500).collect(),
            pages: body.params.pages,
            replaced_by: body.params.replaced_by,
            field: body.params.field,
            diagnostics: body
                .diagnostics
                .into_iter()
                .chain(body.params.diagnostics.into_iter().map(|mut diagnostic| {
                    diagnostic.fatal |= diagnostic.severity.as_deref() == Some("error");
                    diagnostic
                }))
                .collect(),
            partial,
        }))))
    }

    fn page_url(wiki: &str, id: &str, rest: &str) -> Result<String, RpgError> {
        checked_id("wiki", wiki)?;
        checked_id("page", id)?;
        Ok(format!("/wikis/{wiki}/pages/{id}{rest}"))
    }

    fn get(&self, operation: &str, url: &str, authorized: bool) -> Result<Response, RpgError> {
        self.send(operation, false, || {
            let request = self
                .client
                .request(Method::GET, url)
                .header("Accept", "application/json");
            if authorized {
                request.bearer_auth(&self.token)
            } else {
                request
            }
        })
    }

    fn json<T: DeserializeOwned>(
        &self,
        operation: &str,
        response: Response,
    ) -> Result<T, RpgError> {
        let bytes = bounded_body(response, self.options.max_response_bytes)?;
        serde_json::from_slice(&bytes).map_err(|_| {
            RpgError::Protocol(format!(
                "rpg-engine returned a malformed {operation} answer"
            ))
        })
    }

    /// The `error` code of a refusal, if its body says one.
    fn error_code(response: Response) -> String {
        bounded_body(response, 64 * 1024)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<ErrorBody>(&bytes).ok())
            .map_or_else(String::new, |body| body.error)
    }
}

/// What a write sends.
#[derive(Clone, Copy)]
enum WriteBody<'a> {
    None,
    Json(&'a serde_json::Value),
    Bytes(&'a [u8]),
    /// JSON already encoded, so ordered `props` keep their order.
    Text(&'a str),
}

/// `body` encoded with `props` spliced in as its first key, verbatim: a
/// JSON value would sort the props' keys, and their order is part of them.
fn encode_with_props(
    operation: &str,
    body: &serde_json::Value,
    props: Option<&str>,
) -> Result<String, RpgError> {
    let encoded = serde_json::to_string(body)
        .map_err(|_| RpgError::Protocol(format!("the {operation} request could not be encoded")))?;
    let Some(props) = props else {
        return Ok(encoded);
    };
    if serde_json::from_str::<serde_json::Value>(props)
        .ok()
        .is_none_or(|value| !value.is_object())
    {
        return Err(RpgError::Protocol(format!(
            "the {operation} request's props are not a JSON object"
        )));
    }
    let rest = encoded
        .strip_prefix('{')
        .ok_or_else(|| RpgError::Protocol(format!("the {operation} request is not an object")))?;
    Ok(if rest == "}" {
        format!("{{\"props\":{props}}}")
    } else {
        format!("{{\"props\":{props},{rest}")
    })
}

/// A refusal's body: `{error, params, message}`, plus a strict refusal's
/// `diagnostics` and a tighten-first update's `partial`.
#[derive(serde::Deserialize, Default)]
struct RefusalBody {
    #[serde(default)]
    error: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    params: RefusalParams,
    #[serde(default)]
    diagnostics: Vec<WriteDiagnostic>,
    #[serde(default)]
    partial: bool,
}

#[derive(serde::Deserialize, Default)]
struct RefusalParams {
    #[serde(default)]
    rev: Option<String>,
    #[serde(default)]
    hash: Option<String>,
    #[serde(default)]
    modified: Option<String>,
    #[serde(default)]
    by: Option<By>,
    /// rpg-engine's params are flat scalars, so it joins page ids with
    /// commas (`{"pages": "a,b"}`); a list is taken too.
    #[serde(default, deserialize_with = "page_list")]
    pages: Vec<String>,
    #[serde(default, deserialize_with = "page_ref")]
    replaced_by: Option<String>,
    /// Read leniently: a server's other refusals may shape it otherwise.
    #[serde(default)]
    field: Option<String>,
    /// v2's props refusals (`props.invalid`, …) list their diagnostics
    /// here.
    #[serde(default)]
    diagnostics: Vec<WriteDiagnostic>,
}

fn page_list<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Pages {
        Joined(String),
        List(Vec<String>),
    }
    Ok(
        match <Option<Pages> as serde::Deserialize>::deserialize(deserializer)? {
            None => Vec::new(),
            Some(Pages::List(pages)) => pages,
            Some(Pages::Joined(joined)) => joined
                .split(',')
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(ToString::to_string)
                .collect(),
        },
    )
}

/// Waits until one more request fits in the last minute's `limit`.
/// A token bucket: `burst` writes at once, refilled at `per_minute`.
#[derive(Debug)]
struct WriteBucket {
    tokens: f64,
    at: Option<Instant>,
}

impl WriteBucket {
    fn full(burst: u32) -> Self {
        Self {
            tokens: f64::from(burst),
            at: None,
        }
    }

    /// Takes one write at `now`, returning how long to wait before sending
    /// it.
    fn take(&mut self, now: Instant, per_minute: u32, burst: u32) -> Duration {
        let rate = f64::from(per_minute.max(1)) / 60.0;
        let burst = f64::from(burst.max(1));
        if let Some(at) = self.at {
            let elapsed = now.saturating_duration_since(at).as_secs_f64();
            self.tokens = (self.tokens + elapsed * rate).min(burst);
        }
        self.tokens -= 1.0;
        if self.tokens >= 0.0 {
            self.at = Some(now);
            Duration::ZERO
        } else {
            // Owe the missing part; the bucket is empty when the wait ends.
            let wait = Duration::from_secs_f64(-self.tokens / rate);
            self.tokens = 0.0;
            self.at = Some(now + wait);
            wait
        }
    }
}

fn pace_window(window: &RefCell<VecDeque<Instant>>, limit: u32) {
    let minute = Duration::from_secs(60);
    let mut sent = window.borrow_mut();
    let now = Instant::now();
    while sent
        .front()
        .is_some_and(|first| now.duration_since(*first) >= minute)
    {
        sent.pop_front();
    }
    if sent.len() >= limit as usize {
        if let Some(first) = sent.front().copied() {
            thread::sleep(minute.saturating_sub(now.duration_since(first)));
        }
        sent.pop_front();
    }
    sent.push_back(Instant::now());
}

fn to_json<T: serde::Serialize>(operation: &str, value: &T) -> Result<serde_json::Value, RpgError> {
    serde_json::to_value(value)
        .map_err(|_| RpgError::Protocol(format!("the {operation} request could not be encoded")))
}

fn checked_file_hash(hash: &str) -> Result<(), RpgError> {
    let hex = hash.strip_prefix("blake3:").unwrap_or("");
    if hex.len() == 64
        && hex
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        Ok(())
    } else {
        Err(RpgError::Protocol(format!(
            "`{}` is not an rpg-engine file hash",
            hash.escape_debug()
        )))
    }
}

fn transport_error(operation: &str, error: &reqwest::Error) -> RpgError {
    let reason = if error.is_timeout() {
        "timed out"
    } else if error.is_connect() {
        "could not connect"
    } else if error.is_redirect() {
        "was redirected, which the connector does not follow"
    } else {
        "failed"
    };
    RpgError::Transport(format!("rpg-engine {operation} {reason}"))
}

/// Maps a non-success status to an error. Bodies are never echoed.
fn status_error(operation: &str, status: StatusCode) -> RpgError {
    match status {
        StatusCode::UNAUTHORIZED => RpgError::Unauthorized,
        StatusCode::FORBIDDEN => RpgError::Forbidden,
        StatusCode::NOT_FOUND => RpgError::NotFound,
        status if status.is_redirection() => RpgError::Protocol(format!(
            "rpg-engine {operation} answered {status}: check `base_url`"
        )),
        status => RpgError::Transport(format!("rpg-engine {operation} returned {status}")),
    }
}

/// Reads at most `limit` bytes of `response`, refusing anything longer.
fn bounded_body(response: Response, limit: u64) -> Result<Vec<u8>, RpgError> {
    if response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|length| length > limit)
    {
        return Err(RpgError::TooLarge { limit });
    }
    let mut bytes = Vec::new();
    response
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| RpgError::Transport("rpg-engine response body failed".to_string()))?;
    if bytes.len() as u64 > limit {
        return Err(RpgError::TooLarge { limit });
    }
    Ok(bytes)
}

/// Percent-encodes an opaque query value (a cursor or `after`).
fn encode_query(value: &str) -> String {
    value.bytes().fold(String::new(), |mut encoded, byte| {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(encoded, "%{byte:02X}");
        }
        encoded
    })
}

fn checked_id(kind: &str, id: &str) -> Result<(), RpgError> {
    if is_valid_id(id) {
        Ok(())
    } else {
        Err(RpgError::Protocol(format!(
            "`{}` is not a valid rpg-engine {kind} id",
            id.escape_debug()
        )))
    }
}

/// Whether a v2 entry is a tombstone.
fn is_tombstone(entry: &PageEntry) -> bool {
    entry.state.as_deref() == Some("tombstone")
}

/// A v2 feed page as v1's for one wiki: other wikis' events dropped, a
/// `tombstone` (a vault's delete: the page narrowed and frozen) read as a
/// `delete`, and the narrowing `audience` before it kept as it is.
fn narrow_v2_feed(page: &mut FeedPage, wiki: &str) {
    page.events
        .retain(|event| event.wiki.as_deref().is_none_or(|of| of == wiki));
    for event in &mut page.events {
        if event.kind == "tombstone" || event.entry.as_ref().is_some_and(is_tombstone) {
            event.kind = "delete".to_string();
            event.entry = None;
        }
    }
}

impl RpgEngineApi for HttpRpgEngineClient {
    fn capabilities(&self) -> Result<Capabilities, RpgError> {
        let response = self.get("capability check", &self.url(""), true)?;
        if !response.status().is_success() {
            return Err(status_error("capability check", response.status()));
        }
        self.json("capability", response)
    }

    fn wiki(&self, wiki: &str) -> Result<Wiki, RpgError> {
        checked_id("wiki", wiki)?;
        // v2's wiki document has no cursor: take one before reading it, so
        // it predates what the document shows.
        let cursor = if self.v2() {
            Some(self.cursor_now()?)
        } else {
            None
        };
        let response = self.get("wiki read", &self.url(&format!("/wikis/{wiki}")), true)?;
        if !response.status().is_success() {
            return Err(status_error("wiki read", response.status()));
        }
        let mut document: Wiki = self.json("wiki", response)?;
        if let Some(cursor) = cursor {
            document.cursor = cursor;
        }
        if document.cursor.is_empty() {
            return Err(RpgError::Protocol(
                "rpg-engine answered the wiki read without a cursor".to_string(),
            ));
        }
        Ok(document)
    }

    fn list_pages(&self, wiki: &str, after: Option<&str>, limit: u32) -> Result<Listing, RpgError> {
        checked_id("wiki", wiki)?;
        let mut url = self.url(&format!(
            "/wikis/{wiki}/pages?limit={}",
            limit.clamp(1, 500)
        ));
        if let Some(after) = after {
            url.push_str("&after=");
            url.push_str(&encode_query(after));
        }
        // v2's listing has no cursor: the first page's comes from
        // `GET /cursor`, taken before it, so changes made while listing are
        // replayed from the feed.
        let cursor = if self.v2() && after.is_none() {
            Some(self.cursor_now()?)
        } else {
            None
        };
        let response = self.get("listing", &url, true)?;
        if !response.status().is_success() {
            return Err(status_error("listing", response.status()));
        }
        let mut listing: Listing = self.json("listing", response)?;
        if let Some(cursor) = cursor {
            listing.cursor = cursor;
        }
        // A tombstone is a page a vault deleted: read as gone, as v1's
        // trash is.
        listing.pages.retain(|entry| !is_tombstone(entry));
        Ok(listing)
    }

    fn page(&self, wiki: &str, id: &str) -> Result<PageResult, RpgError> {
        checked_id("wiki", wiki)?;
        checked_id("page", id)?;
        let response = self.get(
            "page read",
            &self.url(&format!("/wikis/{wiki}/pages/{id}")),
            true,
        )?;
        match response.status() {
            status if status.is_success() => {
                #[derive(serde::Deserialize)]
                struct Props {
                    #[serde(default)]
                    props: Option<vulcan_core::interchange_props::PropObject>,
                }
                let bytes = bounded_body(response, self.options.max_response_bytes)?;
                let mut page: Page = serde_json::from_slice(&bytes).map_err(|_| {
                    RpgError::Protocol("rpg-engine returned a malformed page answer".into())
                })?;
                page.props = serde_json::from_slice::<Props>(&bytes)
                    .map_err(|_| {
                        RpgError::Protocol(
                            "rpg-engine returned props that are not an object".into(),
                        )
                    })?
                    .props
                    .map(|props| props.to_json());
                if page.entry.id != id {
                    return Err(RpgError::Protocol(format!(
                        "rpg-engine answered page `{id}` with another page"
                    )));
                }
                if is_tombstone(&page.entry) {
                    return Ok(PageResult::Missing);
                }
                Ok(PageResult::Found(Box::new(page)))
            }
            StatusCode::NOT_FOUND => Ok(PageResult::Missing),
            StatusCode::GONE => {
                #[derive(serde::Deserialize, Default)]
                struct Params {
                    #[serde(default, deserialize_with = "page_ref")]
                    replaced_by: Option<String>,
                }
                #[derive(serde::Deserialize)]
                struct Replaced {
                    #[serde(default)]
                    params: Params,
                }
                let bytes = bounded_body(response, 64 * 1024)?;
                let replaced_by = serde_json::from_slice::<Replaced>(&bytes)
                    .ok()
                    .and_then(|body| body.params.replaced_by)
                    .unwrap_or_default();
                Ok(PageResult::Replaced { replaced_by })
            }
            status => Err(status_error("page read", status)),
        }
    }

    fn changes(&self, wiki: &str, cursor: &str, limit: u32) -> Result<FeedResult, RpgError> {
        checked_id("wiki", wiki)?;
        let url = if self.v2() {
            self.url(&format!(
                "/changes?cursor={}&limit={}",
                encode_query(cursor),
                limit.clamp(1, 1000)
            ))
        } else {
            self.url(&format!(
                "/wikis/{wiki}/changes?cursor={}&limit={}",
                encode_query(cursor),
                limit.clamp(1, 1000)
            ))
        };
        let response = self.get("feed read", &url, true)?;
        match response.status() {
            status if status.is_success() => {
                let mut page: FeedPage = self.json("feed", response)?;
                if page.cursor.is_empty() {
                    return Err(RpgError::Protocol(
                        "rpg-engine answered the feed without a cursor".to_string(),
                    ));
                }
                if self.v2() {
                    narrow_v2_feed(&mut page, wiki);
                }
                Ok(FeedResult::Events(page))
            }
            StatusCode::GONE => Ok(FeedResult::Resync),
            StatusCode::BAD_REQUEST => {
                if Self::error_code(response) == "sync.invalid" {
                    Err(RpgError::InvalidCursor)
                } else {
                    Err(RpgError::Protocol(
                        "rpg-engine refused the feed request (400)".to_string(),
                    ))
                }
            }
            status => Err(status_error("feed read", status)),
        }
    }

    fn create_page(
        &self,
        wiki: &str,
        page: &CreatePage,
        dry_run: bool,
    ) -> Result<WriteResult, RpgError> {
        checked_id("wiki", wiki)?;
        checked_id("page", &page.id)?;
        let mut url = self.url(&format!("/wikis/{wiki}/pages"));
        if dry_run {
            url.push_str("?dry_run=1");
        }
        let body = to_json("create", page)?;
        let body = encode_with_props("create", &body, page.props.as_deref())?;
        let response = self.write("create", &Method::POST, &url, None, WriteBody::Text(&body))?;
        self.write_result("create", response, true)?
            .ok_or_else(|| RpgError::Protocol("rpg-engine answered a create without a page".into()))
    }

    fn update_page(
        &self,
        wiki: &str,
        id: &str,
        if_match: &str,
        update: &UpdatePage,
        dry_run: bool,
    ) -> Result<WriteResult, RpgError> {
        checked_id("revision", if_match)?;
        let mut url = self.url(&Self::page_url(wiki, id, "")?);
        if dry_run {
            url.push_str("?dry_run=1");
        }
        let mut body = to_json("update", update)?;
        if self.v2() {
            let mut base = serde_json::Map::new();
            if let Some(hash) = update.base_hash.as_deref() {
                base.insert("hash".into(), hash.into());
            }
            if update.props.is_some() {
                base.insert(
                    "props_hash".into(),
                    update
                        .base_props_hash
                        .as_deref()
                        .map_or(serde_json::Value::Null, Into::into),
                );
            }
            if !base.is_empty() {
                body["base"] = serde_json::Value::Object(base);
            }
        } else if update.props.is_some() {
            return Err(RpgError::Incompatible(
                "props are written over `/v2/sync` only".into(),
            ));
        }
        let body = encode_with_props("update", &body, update.props.as_deref())?;
        let response = self.write(
            "update",
            &Method::PUT,
            &url,
            Some(if_match),
            WriteBody::Text(&body),
        )?;
        self.write_result("update", response, true)?.ok_or_else(|| {
            RpgError::Protocol("rpg-engine answered an update without a page".into())
        })
    }

    fn set_note_name(
        &self,
        wiki: &str,
        id: &str,
        note_name: &str,
        base: Option<&str>,
        if_match: &str,
    ) -> Result<WriteResult, RpgError> {
        if !self.v2() {
            return Err(RpgError::Incompatible(
                "note names are written over `/v2/sync` only".into(),
            ));
        }
        let url = self.url(&Self::page_url(wiki, id, "/note_name")?);
        let mut body = serde_json::json!({ "note_name": note_name });
        let if_match = if let Some(base) = base.filter(|base| !base.is_empty()) {
            body["base"] = serde_json::json!({ "note_name": base });
            None
        } else {
            checked_id("revision", if_match)?;
            Some(if_match)
        };
        let response = self.write(
            "note name",
            &Method::PUT,
            &url,
            if_match,
            WriteBody::Json(&body),
        )?;
        self.write_result("note name", response, true)?
            .ok_or_else(|| {
                RpgError::Protocol("rpg-engine answered a note name without a page".into())
            })
    }

    fn delete_page(
        &self,
        wiki: &str,
        id: &str,
        if_match: &str,
    ) -> Result<Option<WriteResult>, RpgError> {
        checked_id("revision", if_match)?;
        let url = self.url(&Self::page_url(wiki, id, "")?);
        let response = self.write(
            "delete",
            &Method::DELETE,
            &url,
            Some(if_match),
            WriteBody::None,
        )?;
        self.write_result("delete", response, false)
    }

    fn set_mode(
        &self,
        wiki: &str,
        id: &str,
        if_match: &str,
        mode: &str,
    ) -> Result<WriteResult, RpgError> {
        checked_id("revision", if_match)?;
        let url = self.url(&Self::page_url(wiki, id, "/mode")?);
        let body = serde_json::json!({ "mode": mode });
        let response = self.write(
            "mode change",
            &Method::PUT,
            &url,
            Some(if_match),
            WriteBody::Json(&body),
        )?;
        self.write_result("mode change", response, true)?
            .ok_or_else(|| {
                RpgError::Protocol("rpg-engine answered a mode change without a page".into())
            })
    }

    fn detach(&self, wiki: &str, id: &str, if_match: &str) -> Result<WriteResult, RpgError> {
        checked_id("revision", if_match)?;
        let url = self.url(&Self::page_url(wiki, id, "/binding")?);
        let response = self.write(
            "detach",
            &Method::DELETE,
            &url,
            Some(if_match),
            WriteBody::None,
        )?;
        self.write_result("detach", response, true)?
            .ok_or_else(|| RpgError::Protocol("rpg-engine answered a detach without a page".into()))
    }

    fn canonical(
        &self,
        wiki: &str,
        markdown: &str,
        parent: Option<&str>,
        audience: Option<&str>,
    ) -> Result<Canonical, RpgError> {
        checked_id("wiki", wiki)?;
        let url = self.url(&format!("/wikis/{wiki}/canonical"));
        let mut body = serde_json::json!({ "markdown": markdown });
        if let Some(parent) = parent {
            checked_id("page", parent)?;
            body["parent"] = parent.into();
        }
        if let Some(audience) = audience {
            body["audience"] = audience.into();
        }
        let response = self.write(
            "canonicalisation",
            &Method::POST,
            &url,
            None,
            WriteBody::Json(&body),
        )?;
        if !response.status().is_success() {
            let status = response.status();
            let code = Self::error_code(response);
            return Err(if code.is_empty() {
                status_error("canonicalisation", status)
            } else {
                RpgError::Protocol(format!("rpg-engine refused the canonicalisation: {code}"))
            });
        }
        self.json("canonicalisation", response)
    }

    fn files_missing(
        &self,
        wiki: &str,
        id: &str,
        hashes: &[String],
    ) -> Result<Vec<String>, RpgError> {
        #[derive(serde::Deserialize)]
        struct Missing {
            #[serde(default)]
            missing: Vec<String>,
        }
        for hash in hashes {
            checked_file_hash(hash)?;
        }
        let url = self.file_url(wiki, id, "/missing")?;
        let body = serde_json::json!({ "hashes": hashes });
        let response = self.write(
            "file check",
            &Method::POST,
            &url,
            None,
            WriteBody::Json(&body),
        )?;
        if !response.status().is_success() {
            return Err(status_error("file check", response.status()));
        }
        let missing: Missing = self.json("file check", response)?;
        Ok(missing.missing)
    }

    fn put_file(&self, wiki: &str, id: &str, hash: &str, bytes: &[u8]) -> Result<(), RpgError> {
        checked_file_hash(hash)?;
        if file_hash(bytes) != hash {
            return Err(RpgError::Protocol(format!(
                "the bytes of `{hash}` changed before they were uploaded"
            )));
        }
        let url = self.file_url(wiki, id, &format!("/{hash}"))?;
        let response = self.write(
            "file upload",
            &Method::PUT,
            &url,
            None,
            WriteBody::Bytes(bytes),
        )?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        let code = Self::error_code(response);
        Err(if code.is_empty() {
            status_error("file upload", status)
        } else {
            RpgError::Protocol(format!(
                "rpg-engine refused the upload of `{hash}` ({status}): {code}"
            ))
        })
    }

    fn get_file(&self, wiki: &str, id: &str, hash: &str) -> Result<Option<Vec<u8>>, RpgError> {
        checked_file_hash(hash)?;
        let url = self.url(&Self::page_url(wiki, id, &format!("/files/{hash}"))?);
        let response = self.send("file read", false, || {
            self.client
                .request(Method::GET, &url)
                .bearer_auth(&self.token)
        })?;
        match response.status() {
            status if status.is_success() => {
                let bytes = bounded_body(response, self.options.max_response_bytes)?;
                if file_hash(&bytes) != hash {
                    return Err(RpgError::Protocol(format!(
                        "rpg-engine answered `{hash}` with other bytes"
                    )));
                }
                Ok(Some(bytes))
            }
            StatusCode::NOT_FOUND => Ok(None),
            status => Err(status_error("file read", status)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// Answers each connection with the next canned response and records
    /// the request lines and authorization headers.
    fn serve(responses: Vec<String>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        thread::spawn(move || {
            for response in responses {
                let (stream, _) = listener.accept().expect("accept");
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut request = String::new();
                let mut length = 0_usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if let Some(value) = lower.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                    if ["GET", "PUT", "POST", "DELETE"]
                        .iter()
                        .any(|method| line.starts_with(method))
                        || lower.starts_with("authorization")
                        || lower.starts_with("if-match")
                        || lower.starts_with("idempotency-key")
                    {
                        request.push_str(line.trim_end());
                        request.push('|');
                    }
                }
                let mut body = vec![0_u8; length];
                let _ = reader.read_exact(&mut body);
                request.push_str(&String::from_utf8_lossy(&body));
                seen.lock().unwrap().push(request);
                let mut stream = stream;
                stream.write_all(response.as_bytes()).expect("response");
            }
        });
        (format!("http://{address}"), requests)
    }

    fn answer(status: &str, body: &str, extra: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n{extra}\r\n{body}",
            body.len()
        )
    }

    fn client(url: &str) -> HttpRpgEngineClient {
        HttpRpgEngineClient::new(
            url,
            "secret-token".to_string(),
            RpgEngineClientOptions {
                timeout: Duration::from_secs(5),
                max_retries: 2,
                ..RpgEngineClientOptions::default()
            },
        )
        .expect("client")
    }

    #[test]
    fn reads_send_the_bearer_token_and_parse_the_listing() {
        let listing = r#"{"pages":[{"id":"p1","parent":"s1","shelf":"people","title":"T","type":"article",
            "order":"a0","audience":"inherit","readers":"all","rev":"rA","hash":"sha256:aa","mode":null,
            "integration":null,"declined":null,"conflict":null,"modified":"2026-12-03T10:00:00Z",
            "by":{"user":null,"integration":null},"files":[],"files_missing":0}],"next":"cDE","cursor":"k1"}"#;
        let (url, requests) = serve(vec![answer("200 OK", listing, "")]);
        let listing = client(&url)
            .list_pages("w1", Some("a b"), 2)
            .expect("listing");
        assert_eq!(listing.pages[0].title, "T");
        assert_eq!(listing.next.as_deref(), Some("cDE"));
        let seen = requests.lock().unwrap();
        assert!(
            seen[0].starts_with("GET /v1/sync/wikis/w1/pages?limit=2&after=a%20b HTTP/1.1|"),
            "{}",
            seen[0]
        );
        assert!(seen[0].contains("Bearer secret-token"), "{}", seen[0]);
    }

    #[test]
    fn a_rate_limit_is_retried_after_the_servers_delay() {
        let wiki = r#"{"id":"w1","name":"W","kind":null,"home":{"kind":"campaign","id":"c"},
            "shelves":[{"id":"s1","role":"people","title":"People","audience":"inherit","readers":"all"}],
            "cursor":"k0"}"#;
        let (url, requests) = serve(vec![
            answer("429 Too Many Requests", "{}", "retry-after: 0\r\n"),
            answer("200 OK", wiki, ""),
        ]);
        let wiki = client(&url).wiki("w1").expect("wiki");
        assert_eq!(wiki.shelves[0].title, "People");
        assert_eq!(requests.lock().unwrap().len(), 2);
    }

    #[test]
    fn feed_answers_map_to_events_resync_and_invalid_cursor() {
        let (url, _) = serve(vec![
            answer(
                "200 OK",
                r#"{"events":[{"at":"t","page":"p1","kind":"removed"}],"cursor":"k2","more":false}"#,
                "",
            ),
            answer(
                "410 Gone",
                r#"{"error":"sync.resync","params":{},"message":"list again"}"#,
                "",
            ),
            answer(
                "400 Bad Request",
                r#"{"error":"sync.invalid","params":{"field":"cursor"},"message":"no"}"#,
                "",
            ),
        ]);
        let client = client(&url);
        match client.changes("w1", "k1", 500).expect("feed") {
            FeedResult::Events(page) => {
                assert_eq!(page.events[0].kind, "removed");
                assert_eq!(page.cursor, "k2");
            }
            FeedResult::Resync => panic!("events expected"),
        }
        assert_eq!(client.changes("w1", "k1", 500), Ok(FeedResult::Resync));
        assert_eq!(
            client.changes("w1", "bad", 500),
            Err(RpgError::InvalidCursor)
        );
    }

    #[test]
    fn page_reads_map_404_and_410_and_refuse_unsafe_ids() {
        let (url, _) = serve(vec![
            answer("404 Not Found", r#"{"error":"not_found"}"#, ""),
            answer(
                "410 Gone",
                r#"{"error":"sync.replaced","params":{"replaced_by":"p9"}}"#,
                "",
            ),
            answer("401 Unauthorized", "{}", ""),
        ]);
        let client = client(&url);
        assert_eq!(client.page("w1", "p1"), Ok(PageResult::Missing));
        assert_eq!(
            client.page("w1", "p2"),
            Ok(PageResult::Replaced {
                replaced_by: "p9".to_string()
            })
        );
        assert_eq!(client.page("w1", "p3"), Err(RpgError::Unauthorized));
        assert!(matches!(
            client.page("w1", "../x"),
            Err(RpgError::Protocol(_))
        ));
    }

    fn client_v2(url: &str) -> HttpRpgEngineClient {
        HttpRpgEngineClient::new(
            url,
            "secret-token".to_string(),
            RpgEngineClientOptions {
                timeout: Duration::from_secs(5),
                max_retries: 2,
                api_version: 2,
                ..RpgEngineClientOptions::default()
            },
        )
        .expect("client")
    }

    /// A v2 entry as rpg-engine 17p serves it (`sync:seed`, 2026-12-26).
    fn v2_entry(id: &str, state: &str) -> String {
        format!(
            r#"{{"id":"{id}","wiki":"w1","parent":"s1","shelf":"people","title":"T","type":"article",
            "order":"V","audience":"inherit","readers":"all","state":"{state}","rev":"rA",
            "hash":"sha256:aa","mode":"vault","integration":"int_1","declined":null,"conflict":null,
            "modified":"2026-12-26T13:09:52.105Z","by":{{"user":"gm","integration":"int_1"}},
            "files":[],"files_missing":0}}"#
        )
    }

    #[test]
    fn v2_lists_from_a_cursor_taken_first_and_reads_tombstones_as_gone() {
        let listing = format!(
            r#"{{"pages":[{},{}],"next":null}}"#,
            v2_entry("p1", "live"),
            v2_entry("p2", "tombstone")
        );
        let wiki = r#"{"id":"w1","name":"W","kind":"campaign","home":{"kind":"campaign","id":"c"},
            "world":"wd","typed":true,
            "shelves":[{"id":"s1","role":"people","title":"People","audience":"inherit","readers":"all"}]}"#;
        let (url, requests) = serve(vec![
            answer("200 OK", r#"{"cursor":"K0"}"#, ""),
            answer("200 OK", &listing, ""),
            answer("200 OK", r#"{"cursor":"K1"}"#, ""),
            answer("200 OK", wiki, ""),
            answer(
                "200 OK",
                &v2_entry("p2", "tombstone")
                    .replace("\"files\":[]", "\"markdown\":\"x\",\"files\":[]"),
                "",
            ),
        ]);
        let client = client_v2(&url);
        let listing = client.list_pages("w1", None, 200).expect("listing");
        assert_eq!(listing.cursor, "K0");
        assert_eq!(
            listing
                .pages
                .iter()
                .map(|page| page.id.as_str())
                .collect::<Vec<_>>(),
            ["p1"]
        );
        let wiki = client.wiki("w1").expect("wiki");
        assert_eq!(wiki.cursor, "K1");
        assert_eq!(wiki.shelves[0].role, "people");
        assert_eq!(client.page("w1", "p2"), Ok(PageResult::Missing));
        let seen = requests.lock().unwrap();
        assert!(
            seen[0].starts_with("GET /v2/sync/cursor HTTP/1.1|"),
            "{}",
            seen[0]
        );
        assert!(
            seen[1].starts_with("GET /v2/sync/wikis/w1/pages?limit=200 HTTP/1.1|"),
            "{}",
            seen[1]
        );
        assert!(
            seen[3].starts_with("GET /v2/sync/wikis/w1 HTTP/1.1|"),
            "{}",
            seen[3]
        );
    }

    #[test]
    fn v2_narrows_the_feed_to_the_routes_wiki_and_reads_tombstones_as_deletes() {
        let feed = format!(
            r#"{{"events":[
              {{"at":"t","wiki":"w1","page":"p1","kind":"create","rev":"rA","hash":"sha256:aa","entry":{}}},
              {{"at":"t","wiki":"w2","page":"q1","kind":"create","rev":"rB","hash":"sha256:bb"}},
              {{"at":"t","wiki":"w1","page":"p3","kind":"delete","replaced_by":{{"wiki":"w1","page":"p4"}}}},
              {{"at":"t","wiki":"w1","page":"p4","kind":"audience","audience":"restricted","readers":"restricted"}},
              {{"at":"t","wiki":"w1","page":"p4","kind":"tombstone","rev":"rC","hash":"sha256:cc","entry":{}}}
            ],"cursor":"K2","more":false,"out_of_scope":[]}}"#,
            v2_entry("p1", "live"),
            v2_entry("p4", "tombstone")
        );
        let (url, requests) = serve(vec![
            answer("200 OK", &feed, ""),
            answer(
                "410 Gone",
                r#"{"error":"sync.replaced","params":{"replaced_by":{"wiki":"w1","page":"p9"}}}"#,
                "",
            ),
        ]);
        let client = client_v2(&url);
        let FeedResult::Events(page) = client.changes("w1", "K 1", 500).expect("feed") else {
            panic!("events expected");
        };
        assert_eq!(
            page.events
                .iter()
                .map(|event| (event.page.as_str(), event.kind.as_str()))
                .collect::<Vec<_>>(),
            [
                ("p1", "create"),
                ("p3", "delete"),
                ("p4", "audience"),
                ("p4", "delete")
            ]
        );
        assert_eq!(page.events[1].replaced_by.as_deref(), Some("p4"));
        assert!(page.events[3].entry.is_none());
        assert_eq!(
            client.page("w1", "p8"),
            Ok(PageResult::Replaced {
                replaced_by: "p9".to_string()
            })
        );
        let seen = requests.lock().unwrap();
        assert!(
            seen[0].starts_with("GET /v2/sync/changes?cursor=K%201&limit=500 HTTP/1.1|"),
            "{}",
            seen[0]
        );
    }

    #[test]
    fn v2_files_go_up_wiki_by_wiki_and_writes_carry_if_match() {
        let bytes = b"hello";
        let hash = file_hash(bytes);
        let (url, requests) = serve(vec![
            answer("200 OK", &format!(r#"{{"missing":["{hash}"]}}"#), ""),
            answer("200 OK", r#"{"ok":true}"#, ""),
            answer(
                "412 Precondition Failed",
                r#"{"error":"sync.stale","params":{"moved":["rev"],"rev":"rB","hash":"sha256:bb",
                  "props_hash":null,"meta":{"title":"T","type":"article"},"note_name":null,
                  "place":{"parent":"s1","order":"V"},"modified":"m","by":{"user":"gm","integration":"int_1"}},
                  "message":"The page changed since that revision."}"#,
                "",
            ),
        ]);
        let client = client_v2(&url);
        assert_eq!(
            client.files_missing("w1", "p1", std::slice::from_ref(&hash)),
            Ok(vec![hash.clone()])
        );
        client.put_file("w1", "p1", &hash, bytes).expect("upload");
        let update = UpdatePage {
            markdown: Some("x".to_string()),
            base_hash: Some("sha256:aa".to_string()),
            ..UpdatePage::default()
        };
        assert!(matches!(
            client.update_page("w1", "p1", "rA", &update, false),
            Ok(WriteResult::Stale { ref rev, ref hash, .. }) if rev == "rB" && hash == "sha256:bb"
        ));
        let seen = requests.lock().unwrap();
        assert!(
            seen[0].starts_with("POST /v2/sync/wikis/w1/files/missing HTTP/1.1|"),
            "{}",
            seen[0]
        );
        assert!(
            seen[1].starts_with(&format!("PUT /v2/sync/wikis/w1/files/{hash} HTTP/1.1|")),
            "{}",
            seen[1]
        );
        assert!(
            seen[2].starts_with("PUT /v2/sync/wikis/w1/pages/p1 HTTP/1.1|"),
            "{}",
            seen[2]
        );
        assert!(
            seen[2].to_ascii_lowercase().contains("if-match: \"ra\""),
            "{}",
            seen[2]
        );
        assert!(
            seen[2].contains(r#""base":{"hash":"sha256:aa"}"#),
            "{}",
            seen[2]
        );
    }

    #[test]
    fn v2_props_keep_their_order_and_are_written_against_their_hash() {
        let written = format!(
            r#"{{"page":{},"markdown":"x\n","diagnostics":[],"minted":{{"0193a000-0000-7000-8000-00000000e001":"01a2b2d0-0000-7000-8000-00000000e001"}}}}"#,
            v2_entry("p1", "live")
        );
        let (url, requests) = serve(vec![
            answer("201 Created", &written, ""),
            answer("200 OK", &written, ""),
            answer(
                "422 Unprocessable Entity",
                r#"{"error":"props.invalid","params":{"diagnostics":[{"code":"key.required","severity":"error","entity":"e","path":["universe"],"related":[],"params":{"key":"universe"}},{"code":"key.unknown","severity":"warning","path":["home",0]}]},"message":"The props are not valid."}"#,
                "",
            ),
            answer("200 OK", &written, ""),
        ]);
        let client = client_v2(&url);
        let props = r#"{"type":"npc","id":"0193a000-0000-7000-8000-00000000e001","canon":"table","name":"Hralf","tags":["audience/players"]}"#;
        let created = client
            .create_page(
                "w1",
                &CreatePage {
                    props: Some(props.to_string()),
                    note_name: Some("Hralf".to_string()),
                    ..create()
                },
                false,
            )
            .expect("create");
        let WriteResult::Written(created) = created else {
            panic!("{created:?}");
        };
        assert_eq!(
            created
                .minted
                .get("0193a000-0000-7000-8000-00000000e001")
                .map(String::as_str),
            Some("01a2b2d0-0000-7000-8000-00000000e001")
        );
        let first_write = UpdatePage {
            props: Some(props.to_string()),
            ..UpdatePage::default()
        };
        client
            .update_page("w1", "p1", "rA", &first_write, false)
            .expect("update");
        let refused = client
            .update_page(
                "w1",
                "p1",
                "rA",
                &UpdatePage {
                    base_props_hash: Some("sha256:cc".to_string()),
                    ..first_write.clone()
                },
                false,
            )
            .expect("refusal");
        let WriteResult::Refused(refused) = refused else {
            panic!("{refused:?}");
        };
        assert_eq!(refused.code, "props.invalid");
        assert!(refused.diagnostics[0].fatal);
        assert_eq!(refused.diagnostics[0].props_path(), "universe");
        assert!(!refused.diagnostics[1].fatal);
        assert_eq!(refused.diagnostics[1].props_path(), "home[0]");
        client
            .set_note_name("w1", "p1", "Hralf (Fährmann)", Some("Hralf"), "rA")
            .expect("rename");
        let seen = requests.lock().unwrap();
        // Props go out byte for byte, keys in the note's order.
        assert!(
            seen[0].contains(&format!(r#"{{"props":{props},"#)),
            "{}",
            seen[0]
        );
        assert!(seen[0].contains(r#""note_name":"Hralf""#), "{}", seen[0]);
        // A first props write to a page without props names `null`.
        assert!(
            seen[1].contains(r#""base":{"props_hash":null}"#),
            "{}",
            seen[1]
        );
        assert!(
            seen[2].contains(r#""base":{"props_hash":"sha256:cc"}"#),
            "{}",
            seen[2]
        );
        assert!(
            seen[3].starts_with("PUT /v2/sync/wikis/w1/pages/p1/note_name HTTP/1.1|"),
            "{}",
            seen[3]
        );
        assert!(
            seen[3].contains(r#""base":{"note_name":"Hralf"}"#),
            "{}",
            seen[3]
        );
        assert!(
            !seen[3].to_ascii_lowercase().contains("if-match"),
            "{}",
            seen[3]
        );
    }

    #[test]
    fn props_and_note_names_are_not_written_over_v1() {
        let client = client("http://127.0.0.1:9");
        let update = UpdatePage {
            props: Some("{}".to_string()),
            ..UpdatePage::default()
        };
        assert!(matches!(
            client.update_page("w1", "p1", "rA", &update, false),
            Err(RpgError::Incompatible(_))
        ));
        assert!(matches!(
            client.set_note_name("w1", "p1", "N", None, "rA"),
            Err(RpgError::Incompatible(_))
        ));
    }

    #[test]
    fn an_unknown_api_version_is_refused_up_front() {
        assert!(matches!(
            HttpRpgEngineClient::new(
                "https://rpg.example",
                "t".to_string(),
                RpgEngineClientOptions {
                    api_version: 3,
                    ..RpgEngineClientOptions::default()
                },
            ),
            Err(RpgError::Incompatible(_))
        ));
    }

    #[test]
    fn an_empty_token_or_bad_url_is_refused_up_front() {
        assert_eq!(
            HttpRpgEngineClient::new(
                "https://x",
                " ".to_string(),
                RpgEngineClientOptions::default()
            )
            .unwrap_err(),
            RpgError::Unauthorized
        );
        assert!(HttpRpgEngineClient::new(
            "ftp://x",
            "t".to_string(),
            RpgEngineClientOptions::default()
        )
        .is_err());
    }

    const ENTRY: &str = r#"{"id":"0193b000-0000-7000-8000-000000000001","parent":"s1","shelf":"people",
        "title":"T","type":"article","order":"a0","audience":"inherit","readers":"all",
        "rev":"rB","hash":"sha256:bb","mode":"vault","integration":"int_1","declined":null,
        "modified":"t","by":{"user":"u","integration":"int_1"},"files":[],"files_missing":0}"#;

    fn create() -> CreatePage {
        CreatePage {
            id: "0193b000-0000-7000-8000-000000000001".to_string(),
            parent: "s1".to_string(),
            title: "T".to_string(),
            page_type: None,
            audience: "inherit".to_string(),
            mode: "vault".to_string(),
            markdown: "Body.\n".to_string(),
            files: Vec::new(),
            strict: true,
            allow: vec!["link.forward".to_string()],
            replaces: None,
            props: None,
            note_name: None,
        }
    }

    #[test]
    fn creates_send_an_idempotency_key_that_repeats_with_the_request() {
        let body = format!(
            r#"{{"page":{ENTRY},"markdown":"Body.\n","diagnostics":[{{"code":"link.forward","text":"x","line":1}}]}}"#
        );
        let (url, requests) = serve(vec![
            answer("201 Created", &body, ""),
            answer(
                "200 OK",
                &format!(r#"{{"page":{ENTRY},"markdown":"Body.\n","replayed":true}}"#),
                "",
            ),
        ]);
        let client = client(&url);
        let WriteResult::Written(first) = client.create_page("w1", &create(), false).unwrap()
        else {
            panic!("written expected");
        };
        assert_eq!(first.page.rev, "rB");
        assert_eq!(first.diagnostics[0].code, "link.forward");
        let WriteResult::Written(again) = client.create_page("w1", &create(), false).unwrap()
        else {
            panic!("written expected");
        };
        assert!(again.replayed);
        let seen = requests.lock().unwrap();
        assert!(
            seen[0].starts_with("POST /v1/sync/wikis/w1/pages HTTP/1.1|"),
            "{}",
            seen[0]
        );
        assert!(seen[0].contains(r#""audience":"inherit""#), "{}", seen[0]);
        assert!(
            seen[0].contains(r#""allow":["link.forward"]"#),
            "{}",
            seen[0]
        );
        let key = |request: &str| {
            request
                .split('|')
                .find(|part| part.to_ascii_lowercase().starts_with("idempotency-key"))
                .map(ToString::to_string)
        };
        assert!(key(&seen[0]).is_some());
        assert_eq!(key(&seen[0]), key(&seen[1]));
    }

    #[test]
    fn a_busy_server_after_a_landed_narrowing_hands_back_the_page() {
        let busy = format!(
            r#"{{"error":"sync.busy","params":{{"seconds":5}},"message":"busy","partial":true,"page":{ENTRY},"markdown":"Old.\n"}}"#
        );
        // Every attempt (the first and two retries) is still busy.
        let (url, requests) = serve(vec![
            answer("503 Service Unavailable", &busy, "retry-after: 0\r\n"),
            answer("503 Service Unavailable", &busy, "retry-after: 0\r\n"),
            answer("503 Service Unavailable", &busy, "retry-after: 0\r\n"),
            answer("503 Service Unavailable", "{}", "retry-after: 0\r\n"),
            answer("503 Service Unavailable", "{}", "retry-after: 0\r\n"),
            answer("503 Service Unavailable", "{}", "retry-after: 0\r\n"),
        ]);
        let client = client(&url);
        let update = UpdatePage {
            markdown: Some("New.\n".to_string()),
            audience: Some("restricted".to_string()),
            ..UpdatePage::default()
        };
        let id = "0193b000-0000-7000-8000-000000000001";
        let WriteResult::Refused(refusal) =
            client.update_page("w1", id, "rA", &update, false).unwrap()
        else {
            panic!("refusal expected");
        };
        assert_eq!(refusal.code, "sync.busy");
        assert_eq!(
            refusal.partial.as_ref().map(|page| page.page.rev.as_str()),
            Some("rB")
        );
        // Without a narrowing that landed, a server still busy is an error.
        assert!(client.update_page("w1", id, "rA", &update, false).is_err());
        let seen = requests.lock().unwrap();
        assert_eq!(seen.len(), 6);
        // Every retry carried the same key and the original If-Match.
        let key = |request: &str| {
            request
                .split('|')
                .find(|line| line.starts_with("idempotency-key:"))
                .map(str::to_string)
        };
        assert!(key(&seen[0]).is_some());
        assert_eq!(key(&seen[0]), key(&seen[2]));
        assert!(seen[2].contains("if-match: \"rA\"|"), "{}", seen[2]);
    }

    #[test]
    fn updates_carry_if_match_and_map_stale_and_refusals() {
        let (url, requests) = serve(vec![
            answer(
                "412 Precondition Failed",
                r#"{"error":"sync.stale","params":{"rev":"rC","hash":"sha256:cc","modified":"t","by":{"user":"u","integration":null}}}"#,
                "",
            ),
            answer(
                "409 Conflict",
                r#"{"error":"sync.widen","params":{"pages":"p1,p2"},"message":"replace instead"}"#,
                "",
            ),
            answer(
                "422 Unprocessable Entity",
                &format!(
                    r#"{{"error":"sync.diagnostics","params":{{"count":1}},"partial":true,"page":{ENTRY},"markdown":"x\n","diagnostics":[{{"code":"embed.note","text":"y","fatal":true}}]}}"#
                ),
                "",
            ),
        ]);
        let client = client(&url);
        let update = UpdatePage {
            markdown: Some("New.\n".to_string()),
            strict: true,
            ..UpdatePage::default()
        };
        let id = "0193b000-0000-7000-8000-000000000001";
        assert_eq!(
            client.update_page("w1", id, "rB", &update, false).unwrap(),
            WriteResult::Stale {
                rev: "rC".to_string(),
                hash: "sha256:cc".to_string(),
                modified: Some("t".to_string()),
                by: Some(By {
                    user: Some("u".to_string()),
                    integration: None
                }),
            }
        );
        let WriteResult::Refused(widen) =
            client.update_page("w1", id, "rB", &update, false).unwrap()
        else {
            panic!("refusal expected");
        };
        assert_eq!(widen.code, "sync.widen");
        assert_eq!(widen.pages, ["p1", "p2"]);
        let WriteResult::Refused(strict) =
            client.update_page("w1", id, "rB", &update, false).unwrap()
        else {
            panic!("refusal expected");
        };
        assert!(strict.diagnostics[0].fatal);
        assert_eq!(
            strict.partial.as_ref().map(|page| page.page.rev.as_str()),
            Some("rB")
        );
        let seen = requests.lock().unwrap();
        assert!(seen[0].starts_with(&format!("PUT /v1/sync/wikis/w1/pages/{id} HTTP/1.1|")));
        assert!(seen[0].contains("if-match: \"rB\"|"), "{}", seen[0]);
    }

    #[test]
    fn files_are_checked_uploaded_and_read_by_their_blake3() {
        let bytes = b"map bytes";
        let hash = file_hash(bytes);
        let id = "0193b000-0000-7000-8000-000000000001";
        let (url, requests) = serve(vec![
            answer("200 OK", &format!(r#"{{"missing":["{hash}"]}}"#), ""),
            answer("200 OK", r#"{"ok":true}"#, ""),
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/octet-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\nmap bytes",
                bytes.len()
            ),
            answer("404 Not Found", r#"{"error":"notFound"}"#, ""),
        ]);
        let client = client(&url);
        assert_eq!(
            client
                .files_missing("w1", id, std::slice::from_ref(&hash))
                .unwrap(),
            vec![hash.clone()]
        );
        client.put_file("w1", id, &hash, bytes).unwrap();
        assert_eq!(
            client.get_file("w1", id, &hash).unwrap(),
            Some(bytes.to_vec())
        );
        assert_eq!(client.get_file("w1", id, &hash).unwrap(), None);
        assert!(client.put_file("w1", id, &hash, b"other").is_err());
        assert!(client.put_file("w1", id, "md5:x", bytes).is_err());
        let seen = requests.lock().unwrap();
        assert!(seen[1].starts_with(&format!(
            "PUT /v1/sync/wikis/w1/pages/{id}/files/{hash} HTTP/1.1|"
        )));
        assert!(seen[1].ends_with("map bytes"), "{}", seen[1]);
    }

    #[test]
    fn deletes_answer_nothing_and_modes_answer_the_page() {
        let id = "0193b000-0000-7000-8000-000000000001";
        let (url, requests) = serve(vec![
            answer("200 OK", &format!(r#"{{"id":"{id}","deleted":true}}"#), ""),
            answer("200 OK", &format!(r#"{{"page":{ENTRY}}}"#), ""),
            answer("409 Conflict", r#"{"error":"sync.detached"}"#, ""),
        ]);
        let client = client(&url);
        assert_eq!(client.delete_page("w1", id, "rB").unwrap(), None);
        let WriteResult::Written(mode) = client.set_mode("w1", id, "rB", "vault").unwrap() else {
            panic!("written expected");
        };
        assert_eq!(mode.page.mode.as_deref(), Some("vault"));
        let WriteResult::Refused(refused) = client.detach("w1", id, "rB").unwrap() else {
            panic!("refusal expected");
        };
        assert_eq!(refused.code, "sync.detached");
        let seen = requests.lock().unwrap();
        assert!(seen[0].starts_with(&format!("DELETE /v1/sync/wikis/w1/pages/{id} HTTP/1.1|")));
        assert!(seen[1].ends_with(r#"{"mode":"vault"}"#), "{}", seen[1]);
        assert!(seen[2].starts_with(&format!(
            "DELETE /v1/sync/wikis/w1/pages/{id}/binding HTTP/1.1|"
        )));
    }

    #[test]
    fn the_write_bucket_allows_a_burst_then_paces_at_the_rate() {
        let start = Instant::now();
        let mut bucket = WriteBucket::full(10);
        for _ in 0..10 {
            assert_eq!(bucket.take(start, 120, 10), Duration::ZERO);
        }
        // The eleventh waits half a second at 2 a second, and the one after
        // that another half.
        let wait = bucket.take(start, 120, 10);
        assert!((wait.as_secs_f64() - 0.5).abs() < 1e-6, "{wait:?}");
        let later = start + wait;
        let next = bucket.take(later, 120, 10);
        assert!((next.as_secs_f64() - 0.5).abs() < 1e-6, "{next:?}");
        // After a long pause the bucket is full again, never more.
        let rested = later + next + Duration::from_secs(60);
        for _ in 0..10 {
            assert_eq!(bucket.take(rested, 120, 10), Duration::ZERO);
        }
        assert!(bucket.take(rested, 120, 10) > Duration::ZERO);
    }

    #[test]
    fn the_read_budget_paces_requests() {
        let mut client = client("http://127.0.0.1:9");
        client.set_reads_per_minute(2);
        client.pace();
        client.pace();
        assert_eq!(client.sent.borrow().len(), 2);
        // A third read within the minute would wait; pretend the first one
        // is old instead of sleeping.
        if let Some(old) = Instant::now().checked_sub(Duration::from_secs(61)) {
            client.sent.borrow_mut()[0] = old;
        } else {
            return;
        }
        let started = Instant::now();
        client.pace();
        // A wait would last most of a minute; seconds of scheduling delay
        // on a loaded runner are not one.
        assert!(started.elapsed() < Duration::from_secs(20));
        assert_eq!(client.sent.borrow().len(), 2);
    }
}
