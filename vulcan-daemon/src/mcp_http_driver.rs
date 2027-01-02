//! One shared HTTP session/route adapter for direct, foreground, and resident MCP.
//! The host supplies only resolved listener state and protocol-core construction.

use crate::http_policy::mcp_host_allowed;
use crate::mcp_execution::{process_http_request_with_timeout, HostedMcpExecution, McpRequestCore};
use crate::mcp_http_auth::McpHttpAuthError;
#[cfg(feature = "oauth")]
use crate::mcp_http_auth::McpOAuthMode;
use crate::mcp_http_codec::{write_mcp_http_sse_event, write_mcp_http_sse_keepalive};
use crate::mcp_http_codec::{McpHttpRequest, McpHttpResponse};
use crate::mcp_http_host::{McpHttpHost, McpHttpProtocolConfig};
use crate::mcp_http_routes::{
    accepts_event_stream, dispatch_mcp_http_request, modern_payload, McpHttpRoute,
    McpHttpRouteHandler, McpHttpRouteOptions,
};
#[cfg(feature = "oauth")]
use crate::mcp_oauth_authorize::IndieAuthExchange;
use crate::mcp_session::mcp_notification_scope;
use crate::mcp_session::{
    McpCancellationError, McpHttpSession, McpSessionAuthority, ResolvedMcpSession,
    SessionAdmissionError, SessionLookupError, SessionResolutionError,
};
use crate::mcp_sse::{serve_mcp_sse, McpSseEnd};
use crate::mcp_transport::McpHttpConnection;
use serde_json::Value;
use std::io;
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};
use vulcan_app::mcp_core::{
    listen_request, requested_modern_version, subscription_acknowledged, subscription_closed,
    subscription_notification, MCP_HEADER_MISMATCH,
};
use vulcan_app::mcp_dispatch::{jsonrpc_error, request_id, McpHttpProcessResult};
use vulcan_app::mcp_operations::{McpOperationLookup, McpOwnedOperations};
use vulcan_app::mcp_progress::McpNotifier;
#[cfg(feature = "oauth")]
use vulcan_app::mcp_protocol::MCP_OAUTH_SCOPE;

pub type McpHttpCoreFactory<C> = fn(McpHttpProtocolConfig) -> Result<C, String>;

/// Borrows one listener's actual authority and session stores; never creates a
/// parallel dispatcher or authorization state. Factory and exchange callbacks
/// are trusted host code, not values selectable by remote client requests.
pub struct McpHttpDriver<'a, C: McpRequestCore> {
    pub inner: &'a McpHttpHost<C>,
    pub hosted: Option<&'a HostedMcpExecution>,
    pub core_factory: McpHttpCoreFactory<C>,
    #[cfg(feature = "oauth")]
    pub indieauth_exchange: IndieAuthExchange,
}

impl<C: McpRequestCore> Deref for McpHttpDriver<'_, C> {
    type Target = McpHttpHost<C>;
    fn deref(&self) -> &Self::Target {
        self.inner
    }
}

#[must_use]
pub fn session_admission_response(error: SessionAdmissionError) -> McpHttpResponse {
    match error {
        SessionAdmissionError::Capacity => {
            let mut response = mcp_http_json_error_response(
                503,
                "MCP session limit reached; close unused sessions or retry later",
                Value::Null,
            );
            response
                .extra_headers
                .push(("Retry-After".to_string(), "60".to_string()));
            response
        }
        SessionAdmissionError::DuplicateId => {
            mcp_http_json_error_response(500, "MCP session ID collision", Value::Null)
        }
    }
}
pub fn authorized_mcp_http_session<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    session_id: &str,
    authority: &McpSessionAuthority,
    touch: bool,
) -> Result<Arc<McpHttpSession<C>>, McpHttpResponse> {
    context
        .sessions
        .authorized(session_id, authority, touch)
        .map_err(session_lookup_response)
}

fn session_lookup_response(error: SessionLookupError) -> McpHttpResponse {
    match error {
        SessionLookupError::Missing => {
            mcp_http_json_error_response(404, "unknown Mcp-Session-Id", Value::Null)
        }
        SessionLookupError::AuthorityMismatch => mcp_http_json_error_response(
            403,
            "MCP session authority does not match this request",
            Value::Null,
        ),
    }
}
pub fn handle_mcp_http_connection<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    stream: &mut McpHttpConnection,
) -> io::Result<()> {
    if let Some(host) = request.headers.get("host") {
        if !mcp_host_allowed(host, context.bind_addr, context.public_url()) {
            return stream.respond(mcp_http_json_error_response(
                421,
                format!("this listener does not serve the host `{host}`"),
                Value::Null,
            ));
        }
    }
    #[cfg(feature = "oauth")]
    let oauth_enabled = context.oauth.is_some();
    #[cfg(not(feature = "oauth"))]
    let oauth_enabled = false;
    #[cfg(feature = "oauth")]
    let local_oauth = context.oauth.is_some();
    #[cfg(not(feature = "oauth"))]
    let local_oauth = false;
    #[cfg(feature = "oauth")]
    let named_remote = context.named_runtime.is_some();
    #[cfg(not(feature = "oauth"))]
    let named_remote = false;
    dispatch_mcp_http_request(
        request,
        stream,
        &McpHttpRouteOptions {
            endpoint: &context.endpoint,
            oauth_enabled,
            local_oauth,
            named_remote,
        },
        context,
    )
}
impl<C: McpRequestCore> McpHttpRouteHandler for McpHttpDriver<'_, C> {
    type Authority = McpSessionAuthority;

    fn oauth(&self, request: &McpHttpRequest, route: McpHttpRoute<'_>) -> McpHttpResponse {
        #[cfg(feature = "oauth")]
        {
            if route == McpHttpRoute::LocalOAuthIndieAuthCallback && request.method == "GET" {
                let params = crate::mcp_oauth_routes::parse_oauth_params(&request.query);
                if let Some(response) = crate::hub_web::finish_web_sign_in(self, request, &params) {
                    return response;
                }
            }
            handle_mcp_oauth_route(self, request, route)
        }
        #[cfg(not(feature = "oauth"))]
        {
            let _ = (request, route);
            mcp_http_json_error_response(404, "Not Found", Value::Null)
        }
    }

    fn authenticate(&self, request: &McpHttpRequest) -> Result<Self::Authority, McpHttpResponse> {
        authenticate_mcp_http_request(self, request)
    }

    fn authorize_scope(
        &self,
        authority: &Self::Authority,
        required: &str,
    ) -> Result<(), McpHttpResponse> {
        if authority.allows_scope(required) {
            Ok(())
        } else {
            Err(insufficient_scope_response(self, required))
        }
    }

    fn operation_status(&self, authority: &Self::Authority, operation_id: &str) -> McpHttpResponse {
        #[cfg(feature = "oauth")]
        {
            handle_named_mcp_operation_status(self, authority, operation_id)
        }
        #[cfg(not(feature = "oauth"))]
        {
            let _ = (authority, operation_id);
            mcp_http_json_error_response(404, "Not Found", Value::Null)
        }
    }

    fn post(
        &self,
        request: &McpHttpRequest,
        authority: &Self::Authority,
        payload: &Value,
    ) -> McpHttpResponse {
        handle_mcp_http_post(self, request, authority, payload)
    }

    fn sse(
        &self,
        request: &McpHttpRequest,
        authority: &Self::Authority,
        stream: &mut McpHttpConnection,
    ) -> io::Result<()> {
        handle_mcp_http_sse(self, request, authority, stream)
    }

    fn listen(
        &self,
        request: &McpHttpRequest,
        authority: &Self::Authority,
        payload: &Value,
        stream: &mut McpHttpConnection,
    ) -> io::Result<()> {
        handle_mcp_http_listen(self, request, authority, payload, stream)
    }

    fn delete(&self, request: &McpHttpRequest, authority: &Self::Authority) -> McpHttpResponse {
        handle_mcp_http_delete(self, request, authority)
    }

    fn hub_web(&self, request: &McpHttpRequest, rest: &str) -> McpHttpResponse {
        crate::hub_web::handle_hub_web(self, request, rest)
    }

    fn pair(&self, request: &McpHttpRequest, rest: &str) -> McpHttpResponse {
        #[cfg(feature = "oauth")]
        {
            crate::hub_pairing::http::handle_pair(self, request, rest)
        }
        #[cfg(not(feature = "oauth"))]
        {
            let _ = (request, rest);
            mcp_http_json_error_response(404, "Not Found", Value::Null)
        }
    }

    fn notify_ingress(&self, request: &McpHttpRequest, vault: &str) -> McpHttpResponse {
        crate::notify_ingress::handle_notify_ingress(self, request, vault)
    }

    fn web_app(
        &self,
        request: &McpHttpRequest,
        rest: &str,
        stream: &mut McpHttpConnection,
    ) -> io::Result<()> {
        if rest == "/collab" {
            return crate::collab_ws::handle_collab(self, request, stream);
        }
        if rest == "/live" {
            return crate::web_app_api::handle_web_app_live(
                self,
                request,
                stream,
                crate::web_app_api::LIVE_TIMING,
                |_| true,
            );
        }
        let response = match rest.strip_prefix("/api/") {
            Some(path) => crate::web_app_api::handle_web_app_api(self, request, path),
            None => crate::hub_web::json_error(404, "not_found", "not found"),
        };
        stream.respond(response)
    }

    fn hub_events(
        &self,
        request: &McpHttpRequest,
        authority: &Self::Authority,
        stream: &mut McpHttpConnection,
    ) -> io::Result<()> {
        handle_hub_events(
            self,
            request,
            authority,
            stream,
            HUB_EVENTS_POLL_INTERVAL,
            LISTEN_KEEPALIVE_INTERVAL,
        )
    }

    fn post_with_progress(
        &self,
        request: &McpHttpRequest,
        authority: &Self::Authority,
        payload: &Value,
        stream: &mut McpHttpConnection,
    ) -> io::Result<()> {
        handle_mcp_http_post_with_progress(self, request, authority, payload, stream)
    }
}
#[cfg(feature = "oauth")]
#[must_use]
pub fn handle_named_mcp_operation_status<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    authority: &McpSessionAuthority,
    operation_id: &str,
) -> McpHttpResponse {
    if !authority.allows_scope(MCP_OAUTH_SCOPE) {
        return insufficient_scope_response(context, MCP_OAUTH_SCOPE);
    }
    let not_found = || mcp_http_json_error_response(404, "Not Found", Value::Null);
    let (Some(hosted), Some(named)) = (context.hosted.as_ref(), context.named_runtime.as_ref())
    else {
        return not_found();
    };
    let Some(report) = crate::mcp_hosted::named_mcp_operation_status(
        &hosted.executor.ledger(),
        named,
        authority,
        operation_id,
    ) else {
        return not_found();
    };
    McpHttpResponse {
        status: 200,
        content_type: Some("application/json"),
        body: serde_json::to_vec(&report).expect("operation status should serialize"),
        extra_headers: vec![
            ("Cache-Control".to_string(), "no-store".to_string()),
            ("Vary".to_string(), "Authorization".to_string()),
        ],
    }
}

#[must_use]
pub fn handle_mcp_http_post<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    authority: &McpSessionAuthority,
    payload: &Value,
) -> McpHttpResponse {
    serve_mcp_http_post(context, request, authority, payload, None)
}

/// A POST, with progress delivered through `notifier` while it is served.
fn serve_mcp_http_post<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    authority: &McpSessionAuthority,
    payload: &Value,
    notifier: Option<McpNotifier>,
) -> McpHttpResponse {
    if requested_modern_version(payload).is_some() {
        return serve_modern_mcp_http_post(context, request, authority, payload, notifier);
    }
    let resolved = match resolve_mcp_http_session(context, request, payload, authority) {
        Ok(resolved) => resolved,
        Err(response) => return response,
    };
    let session = Arc::clone(&resolved.session);

    if payload.get("method").and_then(Value::as_str) == Some("notifications/cancelled") {
        return handle_mcp_cancellation_notification(payload, &session);
    }

    let Some(active_request) = session.start_request(request_id(payload).as_ref()) else {
        return mcp_http_json_error_response(
            409,
            "MCP request ID is already active in this session",
            Value::Null,
        );
    };

    let result = {
        let mut core = session
            .core
            .lock()
            .expect("mcp core lock should not be poisoned");
        process_http_request_with_timeout(
            &mut *core,
            payload.clone(),
            context.request_timeout,
            context.inner,
            request,
            authority,
            &active_request.cancellation(),
            context.hosted,
            notifier,
        )
    };

    drop(active_request);
    context.sessions.finish_http_post(resolved, result)
}

/// A 2026-07-28 request: served on its own, without a session. The protocol
/// core is built for this request's authority and dropped after it.
#[must_use]
pub fn handle_modern_mcp_http_post<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    authority: &McpSessionAuthority,
    payload: &Value,
) -> McpHttpResponse {
    serve_modern_mcp_http_post(context, request, authority, payload, None)
}

fn serve_modern_mcp_http_post<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    authority: &McpSessionAuthority,
    payload: &Value,
    notifier: Option<McpNotifier>,
) -> McpHttpResponse {
    if let Some(mismatch) = modern_header_mismatch(request, payload) {
        let id = request_id(payload).unwrap_or(Value::Null);
        return mcp_http_json_response(
            400,
            &jsonrpc_error(id, MCP_HEADER_MISMATCH, mismatch, None),
        );
    }
    let mut core = match create_mcp_http_core(context, authority) {
        Ok(core) => core,
        Err(response) => return response,
    };
    let result = process_http_request_with_timeout(
        &mut core,
        payload.clone(),
        context.request_timeout,
        context.inner,
        request,
        authority,
        // A modern request has no session to cancel it through: closing its
        // stream before the response arrives is the cancellation.
        &request.cancellation,
        context.hosted,
        notifier,
    );
    modern_http_response(result)
}

/// How often the connection thread looks for progress while a call runs.
const PROGRESS_RELAY_INTERVAL: Duration = Duration::from_millis(50);
/// A modern call still running after this is answered with an event stream,
/// whose keepalive comments find a client that has gone.
const DEPARTURE_PROBE_AFTER: Duration = Duration::from_secs(1);
/// How often a call's event stream carries a keepalive comment.
const DEPARTURE_PROBE_INTERVAL: Duration = Duration::from_secs(2);

/// A tool call that asked for progress. The call runs on its own thread
/// while this one relays its progress: the first notification turns the
/// response into an event stream, and the response is its last event. A
/// call that reports nothing is answered as an ordinary POST. Progress ends
/// with the call's response, also when the call becomes a task.
pub fn handle_mcp_http_post_with_progress<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    authority: &McpSessionAuthority,
    payload: &Value,
    stream: &mut McpHttpConnection,
) -> io::Result<()> {
    let (sender, receiver) = mpsc::channel::<Value>();
    let open = Arc::new(AtomicBool::new(true));
    let notifier = {
        let open = Arc::clone(&open);
        let sender = Mutex::new(sender);
        McpNotifier(Arc::new(move |message| {
            if open.load(Ordering::Acquire) {
                let _ = sender
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .send(message);
            }
        }))
    };
    let mut streaming = false;
    // A modern call has no session to be cancelled through: a client that
    // leaves is noticed when a write to its stream fails, and cancels it.
    let probe = modern_payload(payload) && accepts_event_stream(request);
    let started = Instant::now();
    let mut last_write = started;
    let response = thread::scope(|scope| -> io::Result<McpHttpResponse> {
        let call = scope.spawn(|| {
            let response =
                serve_mcp_http_post(context, request, authority, payload, Some(notifier));
            open.store(false, Ordering::Release);
            response
        });
        let relayed = (|| -> io::Result<()> {
            loop {
                match receiver.recv_timeout(PROGRESS_RELAY_INTERVAL) {
                    Ok(message) => {
                        if !streaming {
                            stream.start_event_stream()?;
                            streaming = true;
                        }
                        write_mcp_http_sse_event(stream, &message)?;
                        last_write = Instant::now();
                    }
                    Err(error) if !call.is_finished() => {
                        // A core that does not keep the notifier closes the
                        // channel at once; the call still runs.
                        if error == mpsc::RecvTimeoutError::Disconnected {
                            thread::sleep(PROGRESS_RELAY_INTERVAL);
                        }
                        let due = if streaming {
                            last_write.elapsed() >= DEPARTURE_PROBE_INTERVAL
                        } else {
                            started.elapsed() >= DEPARTURE_PROBE_AFTER
                        };
                        if probe && due {
                            if !streaming {
                                stream.start_event_stream()?;
                                streaming = true;
                            }
                            std::io::Write::write_all(stream, b": keepalive\n\n")?;
                            last_write = Instant::now();
                        }
                    }
                    Err(_) => break,
                }
            }
            // What the call reported before it was answered still goes out.
            while let Ok(message) = receiver.try_recv() {
                if !streaming {
                    stream.start_event_stream()?;
                    streaming = true;
                }
                write_mcp_http_sse_event(stream, &message)?;
            }
            Ok(())
        })();
        if let Err(error) = relayed {
            // The client has gone: stop the call where it can stop.
            request.cancellation.cancel();
            let _ = call.join();
            return Err(error);
        }
        Ok(call.join().expect("MCP progress call should not panic"))
    })?;
    if !streaming {
        return stream.respond(response);
    }
    match serde_json::from_slice::<Value>(&response.body) {
        Ok(message) => write_mcp_http_sse_event(stream, &message),
        Err(_) => Ok(()),
    }
}

/// How often a hub event stream looks for new items.
const HUB_EVENTS_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// Most hub events read per poll.
const HUB_EVENTS_BATCH: usize = 100;

/// `GET <endpoint>/events`: the bearer grant's hub inbox items as server-sent
/// events, each with the stream sequence as its id, so a client resumes with
/// `Last-Event-ID` (or `?cursor=`). Without either it starts at the hub's
/// end. `?session=<label>` reads as that session. It runs until the client
/// leaves or the grant stops being valid, when it ends with a `closed`
/// event.
pub fn handle_hub_events<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    authority: &McpSessionAuthority,
    stream: &mut McpHttpConnection,
    poll_interval: Duration,
    keepalive_interval: Duration,
) -> io::Result<()> {
    let mut cursor: Option<u64> = None;
    let mut session: Option<String> = None;
    for (key, value) in url::form_urlencoded::parse(request.query.as_bytes()) {
        match key.as_ref() {
            "cursor" => cursor = value.parse().ok(),
            "session" => session = Some(value.into_owned()),
            _ => {}
        }
    }
    if let Some(last) = request.headers.get("last-event-id") {
        if let Ok(last) = last.trim().parse() {
            cursor = Some(last);
        }
    }
    let mut core = match create_mcp_http_core(context, authority) {
        Ok(core) => core,
        Err(response) => return stream.respond(response),
    };
    let fetch =
        |core: &C, cursor: Option<u64>| core.hub_feed(session.as_deref(), cursor, HUB_EVENTS_BATCH);
    let mut page = match fetch(&core, cursor) {
        None => {
            return stream.respond(mcp_http_json_error_response(
                404,
                "this vault has no hub",
                Value::Null,
            ))
        }
        Some(Err(error)) => {
            let status = match error.code() {
                "permission_denied" => 403,
                "invalid_argument" => 400,
                _ => 500,
            };
            return stream.respond(mcp_http_json_error_response(
                status,
                error.to_string(),
                Value::Null,
            ));
        }
        Some(Ok(page)) => page,
    };
    if !stream.start_waiting_event_stream()? {
        return Ok(());
    }
    let mut quiet = Duration::ZERO;
    loop {
        for event in &page.events {
            write_hub_sse_event(stream, event)?;
        }
        let sent = !page.events.is_empty();
        let more = page.has_more;
        cursor = Some(page.next);
        if !more {
            // The backlog is out; from here on the stream only waits.
            stream.leave_request_limit();
            thread::sleep(poll_interval);
            quiet = if sent {
                Duration::ZERO
            } else {
                quiet + poll_interval
            };
            let valid = authenticate_mcp_http_request(context, request)
                .is_ok_and(|current| authority.matches(&current))
                && core.attenuate_profile().is_ok();
            if !valid {
                return write_hub_sse_closed(stream, "the connection's grant is no longer valid");
            }
            if quiet >= keepalive_interval {
                write_mcp_http_sse_keepalive(stream)?;
                quiet = Duration::ZERO;
            }
        }
        page = match fetch(&core, cursor) {
            Some(Ok(page)) => page,
            Some(Err(error)) => return write_hub_sse_closed(stream, &error.to_string()),
            None => return write_hub_sse_closed(stream, "the vault's hub was disabled"),
        };
    }
}

fn write_hub_sse_event(
    stream: &mut impl io::Write,
    event: &vulcan_app::hub::FeedEvent,
) -> io::Result<()> {
    let data = serde_json::to_string(&event.data).map_err(io::Error::other)?;
    // One frame, one write: each write is a chunk of its own.
    let frame = format!(
        "id: {}\nevent: {}\ndata: {data}\n\n",
        event.position, event.kind
    );
    stream.write_all(frame.as_bytes())?;
    stream.flush()
}

fn write_hub_sse_closed(stream: &mut impl io::Write, reason: &str) -> io::Result<()> {
    let frame = format!(
        "event: closed\ndata: {}\n\n",
        serde_json::json!({ "reason": reason })
    );
    stream.write_all(frame.as_bytes())?;
    stream.flush()
}

/// How often a subscription stream looks for list changes.
const LISTEN_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// How often the change watcher looks at sessions with a GET stream.
const LIST_WATCH_INTERVAL: Duration = Duration::from_secs(2);
/// A comment line at least this often keeps proxies from closing an idle
/// stream, and finds a client that has gone.
const LISTEN_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

/// `subscriptions/listen`: an event stream that acknowledges what it will
/// deliver, then carries the list changes the client asked for, each tagged
/// with the subscription's id. It runs until the client closes it, or until
/// the authority it was opened under is no longer valid, when it ends with a
/// response to the listen request.
pub fn handle_mcp_http_listen<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    authority: &McpSessionAuthority,
    payload: &Value,
    stream: &mut McpHttpConnection,
) -> io::Result<()> {
    handle_mcp_http_listen_with_timing(
        context,
        request,
        authority,
        payload,
        stream,
        LISTEN_POLL_INTERVAL,
        LISTEN_KEEPALIVE_INTERVAL,
    )
}

fn handle_mcp_http_listen_with_timing<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    authority: &McpSessionAuthority,
    payload: &Value,
    stream: &mut McpHttpConnection,
    poll_interval: Duration,
    keepalive_interval: Duration,
) -> io::Result<()> {
    let id = request_id(payload).unwrap_or(Value::Null);
    if let Some(mismatch) = modern_header_mismatch(request, payload) {
        return stream.respond(mcp_http_json_response(
            400,
            &jsonrpc_error(id, MCP_HEADER_MISMATCH, mismatch, None),
        ));
    }
    let filter = match listen_request(payload.get("params")) {
        Ok(filter) => filter,
        Err(error) => {
            return stream.respond(modern_http_response(Err(error.into_jsonrpc_error(id))));
        }
    };
    let mut core = match create_mcp_http_core(context, authority) {
        Ok(core) => core,
        Err(response) => return stream.respond(response),
    };
    if !stream.start_waiting_event_stream()? {
        return Ok(());
    }
    stream.leave_request_limit();
    write_mcp_http_sse_event(stream, &subscription_acknowledged(&id, filter))?;
    let mut quiet = Duration::ZERO;
    loop {
        thread::sleep(poll_interval);
        let valid = authenticate_mcp_http_request(context, request)
            .is_ok_and(|current| authority.matches(&current))
            && core.attenuate_profile().is_ok();
        if !valid {
            return write_mcp_http_sse_event(stream, &subscription_closed(&id));
        }
        let mut sent = false;
        for notification in core.list_changes() {
            let permitted = mcp_notification_scope(&notification)
                .is_none_or(|scope| authority.allows_scope(scope));
            if permitted && filter.wants(&notification) {
                write_mcp_http_sse_event(stream, &subscription_notification(&id, notification))?;
                sent = true;
            }
        }
        quiet = if sent {
            Duration::ZERO
        } else {
            quiet + poll_interval
        };
        if quiet >= keepalive_interval {
            write_mcp_http_sse_keepalive(stream)?;
            quiet = Duration::ZERO;
        }
    }
}

/// The routing headers of a modern request must agree with its body: the
/// body is authoritative, and a contradiction is refused rather than guessed.
fn modern_header_mismatch(request: &McpHttpRequest, payload: &Value) -> Option<String> {
    let version = requested_modern_version(payload).and_then(Value::as_str);
    if let Some(header) = request.headers.get("mcp-protocol-version") {
        if Some(header.as_str()) != version {
            return Some(format!(
                "the MCP-Protocol-Version header `{header}` does not match the protocol version in `_meta`"
            ));
        }
    }
    let method = payload.get("method").and_then(Value::as_str);
    if let Some(header) = request.headers.get("mcp-method") {
        if Some(header.as_str()) != method {
            return Some(format!(
                "the Mcp-Method header `{header}` does not match the request's method"
            ));
        }
    }
    if let Some(header) = request.headers.get("mcp-name") {
        let params = payload.get("params");
        let name = match method {
            Some("tools/call" | "prompts/get") => params.and_then(|params| params.get("name")),
            Some("resources/read") => params.and_then(|params| params.get("uri")),
            _ => None,
        }
        .and_then(Value::as_str);
        if Some(header.as_str()) != name {
            return Some(format!(
                "the Mcp-Name header `{header}` does not match the request's name or URI"
            ));
        }
    }
    None
}

/// HTTP status for a modern response: errors in the request itself are 400,
/// an unknown method 404, and anything the server answered 200.
fn modern_http_response(result: Result<McpHttpProcessResult, Value>) -> McpHttpResponse {
    let message = match result {
        Ok(result) if result.accepted_notification => {
            return McpHttpResponse {
                status: 202,
                content_type: None,
                body: Vec::new(),
                extra_headers: Vec::new(),
            };
        }
        Ok(result) => result
            .response
            .expect("MCP HTTP requests should produce a JSON-RPC response"),
        Err(error) => error,
    };
    let message = mark_modern_result_complete(message);
    let status = match message
        .get("error")
        .and_then(|error| error.get("code"))
        .and_then(Value::as_i64)
    {
        Some(-32601) => 404,
        Some(-32700 | -32600 | -32602 | -32020 | -32021 | -32022) => 400,
        Some(-32603) => 500,
        _ => 200,
    };
    mcp_http_json_response(status, &message)
}

/// Every modern result names its type. The core marks what it answers, but
/// the transport answers some calls itself: one still running at its
/// deadline gets an `indeterminate` tool error, which is a complete result.
fn mark_modern_result_complete(mut message: Value) -> Value {
    if let Some(result) = message.get_mut("result").and_then(Value::as_object_mut) {
        result
            .entry("resultType")
            .or_insert_with(|| Value::from("complete"));
    }
    message
}

fn mcp_http_json_response(status: u16, message: &Value) -> McpHttpResponse {
    McpHttpResponse {
        status,
        content_type: Some("application/json"),
        body: serde_json::to_vec(message).expect("JSON-RPC message should serialize"),
        extra_headers: vec![("Cache-Control".to_string(), "no-store".to_string())],
    }
}

pub fn handle_mcp_cancellation_notification<C: McpRequestCore>(
    payload: &Value,
    session: &McpHttpSession<C>,
) -> McpHttpResponse {
    if let Err(error) = session.cancel_notification(payload) {
        let message = match error {
            McpCancellationError::MissingRequestId => "MCP cancellation requires params.requestId",
            McpCancellationError::InvalidRequestId => {
                "MCP cancellation requestId must be a string or number"
            }
        };
        return mcp_http_json_error_response(400, message, Value::Null);
    }
    McpHttpResponse {
        status: 202,
        content_type: None,
        body: Vec::new(),
        extra_headers: Vec::new(),
    }
}

#[must_use]
pub fn insufficient_scope_response<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    required: &str,
) -> McpHttpResponse {
    let message = format!("OAuth token does not grant required scope `{required}`");
    #[cfg(feature = "oauth")]
    if let Some(oauth) = context.oauth.as_ref() {
        let mut response = oauth_error_response(oauth, &message, Some("insufficient_scope"));
        response.status = 403;
        return response;
    }
    #[cfg(not(feature = "oauth"))]
    let _ = context;
    mcp_http_json_error_response(403, message, Value::Null)
}

pub fn resolve_mcp_http_session<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    payload: &Value,
    authority: &McpSessionAuthority,
) -> Result<ResolvedMcpSession<C>, McpHttpResponse> {
    let resolved = context
        .sessions
        .resolve_http(
            payload,
            request.headers.get("mcp-session-id").map(String::as_str),
            authority,
            || create_mcp_http_core(context, authority),
        )
        .map_err(|error| match error {
            SessionResolutionError::InvalidInitialize(error) => McpHttpResponse {
                status: 400,
                content_type: Some("application/json"),
                body: serde_json::to_vec(&error).expect("JSON-RPC error should serialize"),
                extra_headers: Vec::new(),
            },
            SessionResolutionError::MissingSessionId => {
                mcp_http_json_error_response(400, "missing Mcp-Session-Id header", Value::Null)
            }
            SessionResolutionError::Admission(error) => session_admission_response(error),
            SessionResolutionError::Lookup(error) => session_lookup_response(error),
            SessionResolutionError::Create(response) => response,
        })?;
    Ok(resolved)
}

pub fn create_mcp_http_core<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    authority: &McpSessionAuthority,
) -> Result<C, McpHttpResponse> {
    let config = context
        .inner
        .protocol_config(authority)
        .map_err(|error| mcp_http_json_error_response(error.status, error.message, Value::Null))?;
    let mut core = (context.core_factory)(config)
        .map_err(|error| mcp_http_json_error_response(500, error.clone(), Value::Null))?;
    core.offer_subscriptions();
    core.retain_renders(Arc::clone(&context.inner.renders));
    core.keep_operations(Arc::new(McpHttpOperations {
        owned: McpOwnedOperations {
            registry: Arc::clone(&context.operations),
            owner: authority.operation_owner(),
        },
        hosted: hosted_operations(context, authority),
    }));
    Ok(core)
}

/// `operation_get` for one HTTP caller: a write registered in a named
/// remote's durable ledger, or a call recorded by this listener, in either
/// case only one this caller made.
#[derive(Debug)]
struct McpHttpOperations {
    owned: McpOwnedOperations,
    hosted: Option<HostedOperations>,
}

#[derive(Debug)]
struct HostedOperations {
    ledger: Arc<crate::hosted_jobs::HostedJobLedger>,
    named: crate::mcp_remote_runtime::NamedMcpRuntime,
    authority: McpSessionAuthority,
}

impl McpHttpOperations {
    /// The caller's hosted ledger record for this operation, if any.
    fn hosted_status(
        &self,
        operation_id: &str,
    ) -> Option<crate::mcp_hosted::McpOperationStatusReport> {
        self.hosted.as_ref().and_then(|hosted| {
            crate::mcp_hosted::named_mcp_operation_status(
                &hosted.ledger,
                &hosted.named,
                &hosted.authority,
                operation_id,
            )
        })
    }
}

impl McpOperationLookup for McpHttpOperations {
    fn get(&self, operation_id: &str) -> Option<Value> {
        self.hosted_status(operation_id)
            .and_then(|report| serde_json::to_value(report).ok())
            .or_else(|| self.owned.get(operation_id))
    }

    // Tasks are the calls this listener records, which carry their result.
    // A hosted mutation from before a restart is answered from its durable
    // ledger record instead.
    fn task(&self, operation_id: &str) -> Option<Value> {
        self.owned.task(operation_id).or_else(|| {
            self.hosted_status(operation_id)
                .map(|report| crate::mcp_hosted::hosted_task(&report))
        })
    }

    // A hosted mutation from before a restart no longer runs here; its
    // ledger records the request, and the task reports how it ended.
    fn cancel(&self, operation_id: &str) -> bool {
        self.owned.cancel(operation_id)
            || self.hosted.as_ref().is_some_and(|hosted| {
                self.hosted_status(operation_id).is_some()
                    && hosted
                        .ledger
                        .request_cancel(
                            operation_id,
                            u64::try_from(
                                std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .unwrap_or_default()
                                    .as_millis(),
                            )
                            .unwrap_or(u64::MAX),
                        )
                        .is_ok()
            })
    }
}

fn hosted_operations<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    authority: &McpSessionAuthority,
) -> Option<HostedOperations> {
    #[cfg(feature = "oauth")]
    {
        let (hosted, named) = (context.hosted?, context.named_runtime.as_ref()?);
        Some(HostedOperations {
            ledger: hosted.executor.ledger(),
            named: named.clone(),
            authority: authority.clone(),
        })
    }
    #[cfg(not(feature = "oauth"))]
    {
        let _ = (context, authority);
        None
    }
}

#[must_use]
pub fn handle_mcp_http_delete<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    authority: &McpSessionAuthority,
) -> McpHttpResponse {
    let session_id = request
        .headers
        .get("mcp-session-id")
        .expect("daemon route preflight requires MCP session header");
    if let Err(response) = authorized_mcp_http_session(context, session_id, authority, false) {
        return response;
    }
    context.sessions.retire(session_id);
    McpHttpResponse {
        status: 204,
        content_type: None,
        body: Vec::new(),
        extra_headers: Vec::new(),
    }
}

pub fn handle_mcp_http_sse<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    authority: &McpSessionAuthority,
    stream: &mut McpHttpConnection,
) -> io::Result<()> {
    let session_id = request
        .headers
        .get("mcp-session-id")
        .expect("daemon route preflight requires MCP session header");
    let session = match authorized_mcp_http_session(context, session_id, authority, true) {
        Ok(session) => session,
        Err(response) => {
            return stream.respond(response);
        }
    };

    context
        .sessions
        .watch_list_changes(LIST_WATCH_INTERVAL, C::list_changed_notifications);
    let end = serve_mcp_sse(&session, stream, || {
        authenticate_mcp_http_request(context, request)
            .is_ok_and(|current| session.authority.matches(&current))
            && session
                .core
                .lock()
                .expect("mcp core lock should not be poisoned")
                .attenuate_profile()
                .is_ok()
    })?;
    // A grant-bound session outlives the token its stream was opened with:
    // the client reconnects with a refreshed token, and every POST checks
    // the grant again. Other sessions end with their credential.
    let retire = match end {
        McpSseEnd::RetireSession => true,
        McpSseEnd::AuthorityLapsed => !session.authority.is_granted(),
        McpSseEnd::Disconnected | McpSseEnd::Refused => false,
    };
    if retire {
        context.sessions.retire(session_id);
    }
    Ok(())
}

pub fn authenticate_mcp_http_request<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
) -> Result<McpSessionAuthority, McpHttpResponse> {
    context
        .inner
        .authenticate(&request.headers)
        .map_err(|error| match error {
            McpHttpAuthError::Http { status, message } => {
                mcp_http_json_error_response(status, message, Value::Null)
            }
            #[cfg(feature = "oauth")]
            McpHttpAuthError::OAuth {
                message,
                rejected_bearer,
                missing_token,
            } => {
                if rejected_bearer {
                    eprintln!("MCP OAuth bearer token rejected: {message}");
                }
                oauth_error_response(
                    context
                        .oauth
                        .as_ref()
                        .expect("OAuth rejection has an issuer"),
                    message,
                    (!missing_token).then_some("invalid_token"),
                )
            }
        })
}
#[cfg(feature = "oauth")]
#[must_use]
pub fn handle_mcp_oauth_route<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    route: McpHttpRoute<'_>,
) -> McpHttpResponse {
    context
        .inner
        .oauth_routes(context.indieauth_exchange)
        .expect("OAuth route requires issuer")
        .handle(request, route)
}
#[cfg(feature = "oauth")]
/// A 401 with the bearer challenge: where the resource metadata is and the
/// scope to ask for, and the error only when a token was sent (RFC 6750).
fn oauth_error_response(
    oauth: &McpOAuthMode,
    message: impl Into<String>,
    error: Option<&str>,
) -> McpHttpResponse {
    let message = message.into();
    let error = error.map_or_else(String::new, |error| {
        format!(
            "error=\"{error}\", error_description=\"{}\", ",
            escape_www_authenticate_value(&message)
        )
    });
    let challenge = format!(
        "Bearer {error}resource_metadata=\"{}\", scope=\"{MCP_OAUTH_SCOPE}\"",
        oauth_protected_resource_metadata_url(oauth),
    );
    let mut response = mcp_http_json_error_response(401, message, Value::Null);
    response
        .extra_headers
        .push(("WWW-Authenticate".to_string(), challenge));
    response
}

#[cfg(feature = "oauth")]
fn oauth_protected_resource_metadata_url(oauth: &McpOAuthMode) -> &str {
    oauth.protected_resource_metadata_url()
}

#[cfg(feature = "oauth")]
fn escape_www_authenticate_value(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}
pub fn mcp_http_json_error_response(
    status: u16,
    message: impl Into<String>,
    id: Value,
) -> McpHttpResponse {
    let body = jsonrpc_error(id, -32600, message.into(), None);
    McpHttpResponse {
        status,
        content_type: Some("application/json"),
        body: serde_json::to_vec(&body).expect("json should serialize"),
        extra_headers: Vec::new(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::mcp_session::McpSessionRegistry;
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::time::Duration;
    use ulid::Ulid;
    use vulcan_app::mcp_session_protocol::{McpProtocolCore, McpProtocolHost};
    use vulcan_core::VaultPaths;

    // The driver hands each factory its configuration by value.
    #[allow(clippy::needless_pass_by_value)]
    pub(crate) fn factory(config: McpHttpProtocolConfig) -> Result<McpProtocolCore, String> {
        McpProtocolCore::new(
            &config.paths,
            config.permission_profile.as_deref(),
            McpProtocolHost {
                command_help: |_| Err("No host-specific help".into()),
                help_candidates: |_| Vec::new(),
                server_version: "test",
            },
        )
        .map_err(|error| error.to_string())
    }

    fn host<C: McpRequestCore>(paths: &VaultPaths) -> McpHttpHost<C> {
        McpHttpHost {
            paths: paths.clone(),
            renders: std::sync::Arc::new(vulcan_app::routed::render::RetainedRenders::new(paths)),
            hub_web: std::sync::Arc::default(),
            admin: crate::web_admin::AdminSource::default(),
            collab: std::sync::Arc::new(vulcan_app::collab::service::CollabService::new(
                "app", 128,
            )),
            requested_profile: Some("readonly".into()),
            endpoint: "/mcp".into(),
            auth_token: None,
            bind_addr: "127.0.0.1:4321".parse().unwrap(),
            trusted_proxies: Vec::new(),
            instance_id: Ulid::new(),
            sessions: Arc::new(McpSessionRegistry::new()),
            operations: Arc::default(),
            request_timeout: Duration::from_secs(30),
            #[cfg(feature = "oauth")]
            oauth: None,
            #[cfg(feature = "oauth")]
            oauth_codes: Arc::default(),
            #[cfg(feature = "oauth")]
            oauth_clients: Arc::new(crate::mcp_oauth_clients::OAuthClientRegistry::ephemeral()),
            #[cfg(feature = "oauth")]
            oauth_pending_indieauth: Arc::default(),
            #[cfg(feature = "oauth")]
            oauth_pending_consent: Arc::default(),
            #[cfg(feature = "oauth")]
            oauth_dcr_enabled: false,
            #[cfg(feature = "oauth")]
            oauth_dcr_allowed_redirect_hosts: Vec::new(),
            #[cfg(feature = "oauth")]
            oauth_indieauth: None,
            #[cfg(feature = "oauth")]
            named_runtime: None,
        }
    }

    fn driver(host: &McpHttpHost<McpProtocolCore>) -> McpHttpDriver<'_, McpProtocolCore> {
        McpHttpDriver {
            inner: host,
            hosted: None,
            core_factory: factory,
            #[cfg(feature = "oauth")]
            indieauth_exchange: crate::mcp_oauth_authorize::default_indieauth_exchange,
        }
    }

    fn request(session: Option<&str>) -> McpHttpRequest {
        McpHttpRequest {
            peer: None,
            cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
            method: "POST".into(),
            path: "/mcp".into(),
            query: String::new(),
            headers: session
                .map_or_default(|id| BTreeMap::from([("mcp-session-id".into(), id.into())])),
            body: Vec::new(),
        }
    }

    fn initialize() -> Value {
        json!({"jsonrpc":"2.0", "id":1, "method":"initialize", "params":{
            "protocolVersion":"2025-11-25",
            "clientInfo":{"name":"driver-test","version":"1"}, "capabilities":{}
        }})
    }

    #[test]
    fn app_core_sessions_preserve_authority_cancellation_and_independent_cleanup() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        vulcan_core::initialize_vulcan_dir(&paths).unwrap();
        let host = host(&paths);
        let driver = driver(&host);
        let inbound = request(None);
        let authority = authenticate_mcp_http_request(&driver, &inbound).unwrap();
        let start = handle_mcp_http_post(&driver, &inbound, &authority, &initialize());
        assert_eq!(start.status, 200);
        let id = &start
            .extra_headers
            .iter()
            .find(|(key, _)| key == "Mcp-Session-Id")
            .unwrap()
            .1;
        let bound = request(Some(id));
        let initialized = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        assert_eq!(
            handle_mcp_http_post(&driver, &bound, &authority, &initialized).status,
            202
        );
        let list = json!({"jsonrpc":"2.0","id":2,"method":"tools/list"});
        let response = handle_mcp_http_post(&driver, &bound, &authority, &list);
        assert_eq!(response.status, 200);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        let names: Vec<_> = body["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert!(names.contains(&"note_get"));
        assert!(!names.contains(&"note_create"));
        let mut foreign = authority.clone();
        foreign.remote_instance_id = Ulid::new();
        assert_eq!(
            handle_mcp_http_post(&driver, &bound, &foreign, &list).status,
            403
        );
        let session = host.sessions.live(id).unwrap();
        let active = session.start_request(Some(&json!(2))).unwrap();
        assert_eq!(
            handle_mcp_http_post(&driver, &bound, &authority, &list).status,
            409
        );
        drop(active);
        let invalid =
            json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":{}}});
        assert_eq!(
            handle_mcp_http_post(&driver, &bound, &authority, &invalid).status,
            400
        );
        let valid =
            json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":2}});
        assert_eq!(
            handle_mcp_http_post(&driver, &bound, &authority, &valid).status,
            202
        );
        let second = handle_mcp_http_post(&driver, &inbound, &authority, &initialize());
        let second_id = &second
            .extra_headers
            .iter()
            .find(|(key, _)| key == "Mcp-Session-Id")
            .unwrap()
            .1;
        assert_ne!(id, second_id);
        assert_eq!(
            handle_mcp_http_delete(&driver, &bound, &foreign).status,
            403
        );
        assert!(host.sessions.live(id).is_some());
        assert_eq!(
            handle_mcp_http_delete(&driver, &bound, &authority).status,
            204
        );
        assert_eq!(
            handle_mcp_http_post(&driver, &bound, &authority, &list).status,
            404
        );
        assert!(host.sessions.live(second_id).is_some());
    }

    fn modern(id: u64, method: &str, params: Value) -> Value {
        let mut params = params;
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
            "io.modelcontextprotocol/clientInfo": {"name": "modern-test", "version": "1"},
        });
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
    }

    fn body(response: &McpHttpResponse) -> Value {
        serde_json::from_slice(&response.body).unwrap()
    }

    /// The request token the slow core waits on, set by the test's handler.
    static SLOW_TOKEN: std::sync::Mutex<Option<vulcan_app::execution::ExecutionCancellationToken>> =
        std::sync::Mutex::new(None);

    /// A core whose every request waits (up to ten seconds) for its request
    /// to be cancelled, and reports whether it was.
    #[derive(Clone)]
    struct SlowCore(VaultPaths);

    impl McpRequestCore for SlowCore {
        fn vault_paths(&self) -> &VaultPaths {
            &self.0
        }
        fn permission_grant(&self) -> vulcan_core::PermissionGrant {
            vulcan_core::PermissionGrant::from_profile(&vulcan_core::PermissionProfile::default())
        }
        fn attenuate_profile(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn process_request(&mut self, _: Value) -> Vec<Value> {
            Vec::new()
        }
        fn process_http_request(
            &mut self,
            request: &Value,
        ) -> Result<vulcan_app::mcp_dispatch::McpHttpProcessResult, Value> {
            let token = SLOW_TOKEN.lock().unwrap().clone().unwrap();
            let cancelled = (0..1000).any(|_| {
                std::thread::sleep(Duration::from_millis(10));
                token.is_cancelled()
            });
            Ok(vulcan_app::mcp_dispatch::McpHttpProcessResult {
                response: Some(
                    json!({"jsonrpc": "2.0", "id": request["id"], "result": {"cancelled": cancelled}}),
                ),
                notifications: Vec::new(),
                accepted_notification: false,
                session_stale: false,
            })
        }
        fn list_changed_notifications(&mut self) -> Vec<Value> {
            Vec::new()
        }
        fn offer_subscriptions(&mut self) {}
        fn keep_operations(&mut self, _: Arc<dyn McpOperationLookup>) {}
        fn list_changes(&mut self) -> Vec<Value> {
            Vec::new()
        }
    }

    #[test]
    fn a_departed_modern_client_cancels_its_call_through_failed_keepalives() {
        use std::io::{Read, Write};
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        let host: &'static McpHttpHost<SlowCore> = Box::leak(Box::new(host(&paths)));
        let (seen_sender, seen_receiver) = std::sync::mpsc::channel();
        let seen_sender = std::sync::Mutex::new(seen_sender);
        let listener =
            crate::mcp_transport::McpHttpListener::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let address = listener.local_addr();
        let stop = Arc::new(crate::shutdown::ShutdownSignal::new(false));
        let runner_stop = Arc::clone(&stop);
        let runner = std::thread::spawn(move || {
            listener.serve(Some(&runner_stop), move |request, connection| {
                *SLOW_TOKEN.lock().unwrap() = Some(request.cancellation.clone());
                let driver = McpHttpDriver {
                    inner: host,
                    hosted: None,
                    core_factory: |config| Ok(SlowCore(config.paths)),
                    #[cfg(feature = "oauth")]
                    indieauth_exchange: crate::mcp_oauth_authorize::default_indieauth_exchange,
                };
                let authority = authenticate_mcp_http_request(&driver, request).unwrap();
                let payload: Value = serde_json::from_slice(&request.body).unwrap();
                let _ = handle_mcp_http_post_with_progress(
                    &driver, request, &authority, &payload, connection,
                );
                seen_sender
                    .lock()
                    .unwrap()
                    .send(request.cancellation.is_cancelled())
                    .unwrap();
            })
        });
        let body = modern(1, "tools/call", json!({"name": "slow", "arguments": {}})).to_string();
        let mut client = std::net::TcpStream::connect(address).unwrap();
        write!(
            client,
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept: application/json, text/event-stream\r\nContent-Type: application/json\r\nMCP-Protocol-Version: 2026-07-28\r\nMcp-Method: tools/call\r\nMcp-Name: slow\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        // The call outlasts the probe delay: the response becomes an event
        // stream carrying keepalive comments.
        client
            .set_read_timeout(Some(vulcan_test_support::patient(Duration::from_secs(5))))
            .unwrap();
        let mut head = [0_u8; 256];
        let read = client.read(&mut head).unwrap();
        assert!(String::from_utf8_lossy(&head[..read])
            .to_ascii_lowercase()
            .contains("text/event-stream"));
        drop(client);
        // Writes to the departed client fail, which cancels the call.
        assert!(seen_receiver
            .recv_timeout(vulcan_test_support::patient(Duration::from_secs(15)))
            .unwrap());
        stop.cancel();
        runner.join().unwrap().unwrap();
    }

    /// A core whose every request outlasts a short deadline.
    #[derive(Clone)]
    struct StalledCore(VaultPaths);

    impl McpRequestCore for StalledCore {
        fn vault_paths(&self) -> &VaultPaths {
            &self.0
        }
        fn permission_grant(&self) -> vulcan_core::PermissionGrant {
            vulcan_core::PermissionGrant::from_profile(&vulcan_core::PermissionProfile::default())
        }
        fn attenuate_profile(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn process_request(&mut self, _: Value) -> Vec<Value> {
            Vec::new()
        }
        fn process_http_request(
            &mut self,
            request: &Value,
        ) -> Result<vulcan_app::mcp_dispatch::McpHttpProcessResult, Value> {
            std::thread::sleep(Duration::from_millis(500));
            Ok(vulcan_app::mcp_dispatch::McpHttpProcessResult {
                response: Some(json!({"jsonrpc": "2.0", "id": request["id"], "result": {}})),
                notifications: Vec::new(),
                accepted_notification: false,
                session_stale: false,
            })
        }
        fn list_changed_notifications(&mut self) -> Vec<Value> {
            Vec::new()
        }
        fn offer_subscriptions(&mut self) {}
        fn keep_operations(&mut self, _: Arc<dyn McpOperationLookup>) {}
        fn list_changes(&mut self) -> Vec<Value> {
            Vec::new()
        }
    }

    #[test]
    fn a_modern_call_past_its_deadline_is_a_complete_indeterminate_result() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        let mut host: McpHttpHost<StalledCore> = host(&paths);
        host.request_timeout = Duration::from_millis(20);
        let driver = McpHttpDriver {
            inner: &host,
            hosted: None,
            core_factory: |config| Ok(StalledCore(config.paths)),
            #[cfg(feature = "oauth")]
            indieauth_exchange: crate::mcp_oauth_authorize::default_indieauth_exchange,
        };
        let inbound = request(None);
        let authority = authenticate_mcp_http_request(&driver, &inbound).unwrap();
        let response = handle_mcp_http_post(
            &driver,
            &inbound,
            &authority,
            &modern(
                1,
                "tools/call",
                json!({"name": "note_get", "arguments": {"note": "Home"}}),
            ),
        );
        assert_eq!(response.status, 200);
        let response = body(&response);
        assert_eq!(response["result"]["resultType"], "complete", "{response}");
        assert_eq!(response["result"]["isError"], true, "{response}");
        assert_eq!(
            response["result"]["structuredContent"]["error"]["code"],
            "indeterminate"
        );
    }

    #[test]
    fn modern_requests_are_served_without_a_session() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        vulcan_core::initialize_vulcan_dir(&paths).unwrap();
        let host = host(&paths);
        let driver = driver(&host);
        let mut inbound = request(None);
        let authority = authenticate_mcp_http_request(&driver, &inbound).unwrap();

        let list = handle_mcp_http_post(
            &driver,
            &inbound,
            &authority,
            &modern(1, "tools/list", json!({})),
        );
        assert_eq!(list.status, 200);
        assert!(list
            .extra_headers
            .iter()
            .all(|(name, _)| name != "Mcp-Session-Id"));
        let list = body(&list);
        assert_eq!(list["result"]["resultType"], "complete");
        assert!(list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "note_get"));
        // HTTP keeps operation records, so operation_get is offered.
        assert!(list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "operation_get"));
        let missing = handle_mcp_http_post(
            &driver,
            &inbound,
            &authority,
            &modern(
                5,
                "tools/call",
                json!({"name": "operation_get", "arguments": {"id": "01NOSUCHOPERATION"}}),
            ),
        );
        assert_eq!(
            body(&missing)["result"]["structuredContent"]["error"]["code"],
            "not_found"
        );
        assert!(host.sessions.is_empty());

        let unknown = handle_mcp_http_post(
            &driver,
            &inbound,
            &authority,
            &modern(2, "no/such", json!({})),
        );
        assert_eq!(unknown.status, 404);

        inbound
            .headers
            .insert("mcp-method".into(), "tools/call".into());
        let mismatch = handle_mcp_http_post(
            &driver,
            &inbound,
            &authority,
            &modern(3, "tools/list", json!({})),
        );
        assert_eq!(mismatch.status, 400);
        assert_eq!(body(&mismatch)["error"]["code"], MCP_HEADER_MISMATCH);

        inbound.headers.insert("mcp-name".into(), "note_get".into());
        let call = modern(
            4,
            "tools/call",
            json!({"name": "note_get", "arguments": {"note": "Missing"}}),
        );
        let named = handle_mcp_http_post(&driver, &inbound, &authority, &call);
        assert_eq!(named.status, 200, "{}", body(&named));
        assert_eq!(body(&named)["result"]["isError"], true);
        inbound.headers.insert("mcp-name".into(), "note_set".into());
        assert_eq!(
            handle_mcp_http_post(&driver, &inbound, &authority, &call).status,
            400
        );
        inbound.headers.remove("mcp-name");
        inbound.headers.remove("mcp-method");
        inbound
            .headers
            .insert("mcp-protocol-version".into(), "2025-11-25".into());
        assert_eq!(
            handle_mcp_http_post(&driver, &inbound, &authority, &call).status,
            400
        );
        assert!(host.sessions.is_empty());
    }

    #[test]
    fn requests_for_a_foreign_host_are_refused() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        let host = host(&paths);
        let driver = driver(&host);
        let mut inbound = request(None);
        inbound.headers.insert("host".into(), "evil.example".into());
        let (mut connection, capture) = McpHttpConnection::for_test();
        handle_mcp_http_connection(&driver, &inbound, &mut connection).unwrap();
        assert_eq!(capture.response().0, 421);
    }

    #[test]
    fn failed_core_construction_never_admits_a_session() {
        let temporary = tempfile::tempdir().unwrap();
        let host = host(&VaultPaths::new(temporary.path()));
        let mut driver = driver(&host);
        driver.core_factory = |_| Err("Core unavailable".into());
        let inbound = request(None);
        let authority = authenticate_mcp_http_request(&driver, &inbound).unwrap();
        let response = handle_mcp_http_post(&driver, &inbound, &authority, &initialize());
        assert_eq!(response.status, 500);
        assert!(response.extra_headers.is_empty());
    }

    #[cfg(feature = "oauth")]
    #[allow(clippy::unnecessary_wraps)]
    pub(crate) fn web_exchange(
        _token_endpoint: &str,
        code: &str,
        _redirect_uri: &str,
        _client_id: &str,
        _verifier: &str,
    ) -> Result<String, vulcan_core::OAuthError> {
        Ok(match code {
            "stranger" => "https://stranger.example.test/".to_string(),
            _ => "https://identity.example.test/me".to_string(),
        })
    }

    /// A named listener on a hub whose operator is `eric`, signed in as
    /// `https://identity.example.test/me`, with a `writer` ceiling.
    #[cfg(feature = "oauth")]
    pub(crate) fn operator_listener(root: &std::path::Path) -> McpHttpHost<McpProtocolCore> {
        use crate::mcp_remote_runtime::{NamedMcpRuntime, NamedMcpVaultRuntime};
        let vault = root.join("vault");
        std::fs::create_dir_all(vault.join(".vulcan")).unwrap();
        std::fs::write(
            vault.join(".vulcan/config.toml"),
            "[hub]\nenabled = true\n\n[hub.topics.general]\ndescription = \"All.\"\n\n\
             [hub.humans.eric]\nme = \"https://identity.example.test/me\"\n\n\
             [hub.humans.ana]\n\n[hub.roles]\noperator = [\"human:eric\"]\n",
        )
        .unwrap();
        let paths = VaultPaths::new(&vault);
        let mut listener = host::<McpProtocolCore>(&paths);
        listener.oauth = Some(Arc::new(
            vulcan_core::LocalOAuthIssuer::from_config(vulcan_core::LocalOAuthIssuerConfig {
                public_url: "https://mcp.example.test/mcp".into(),
                client_id: "static-client".into(),
                client_secret: "static-secret".into(),
                signing_key: "test-signing-key".into(),
                subject: "https://identity.example.test/me".into(),
                dcr_enabled: false,
            })
            .unwrap(),
        ));
        listener.oauth_indieauth = Some(crate::mcp_oauth_browser::IndieAuthConfig {
            authorization_endpoint: "https://identity.example.test/authorize".into(),
            token_endpoint: "https://identity.example.test/token".into(),
            client_id: "https://mcp.example.test/".into(),
            redirect_uri: "https://mcp.example.test/oauth/indieauth/callback".into(),
            me: None,
        });
        listener.named_runtime = Some(NamedMcpRuntime {
            remote_id: crate::mcp_remote::McpRemoteId::parse("personal").unwrap(),
            vaults: BTreeMap::from([(
                crate::registry::WikiId::parse("personal").unwrap(),
                NamedMcpVaultRuntime {
                    paths,
                    ceiling_profile: "writer".into(),
                    default_profile: "writer".into(),
                },
            )]),
            authorization_store: crate::mcp_state::McpAuthorizationStore::at(root.join("state")),
            pairing: None,
        });
        listener
    }

    /// Signs in through the web UI and returns the session cookie's value.
    #[cfg(feature = "oauth")]
    pub(crate) fn web_session(driver: &McpHttpDriver<'_, McpProtocolCore>) -> String {
        sign_in(driver, "").0
    }

    /// Signs in with `login_query`; the session cookie's value and where the
    /// sign-in landed.
    #[cfg(feature = "oauth")]
    fn sign_in(driver: &McpHttpDriver<'_, McpProtocolCore>, login_query: &str) -> (String, String) {
        use crate::mcp_http_routes::{McpHttpRoute, McpHttpRouteHandler};
        let get = |path: &str, query: &str| McpHttpRequest {
            peer: None,
            cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
            method: "GET".into(),
            path: path.into(),
            query: query.into(),
            headers: BTreeMap::new(),
            body: Vec::new(),
        };
        let header = |response: &McpHttpResponse, name: &str| {
            response
                .extra_headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.clone())
                .unwrap()
        };
        let login =
            crate::hub_web::handle_hub_web(driver, &get("/mcp/hub/login", login_query), "/login");
        let location = url::Url::parse(&header(&login, "Location")).unwrap();
        let state = location
            .query_pairs()
            .find(|(key, _)| key == "state")
            .unwrap()
            .1
            .into_owned();
        let mut callback = get(
            "/oauth/indieauth/callback",
            &format!("state={state}&code=ok"),
        );
        callback
            .headers
            .insert("cookie".into(), sign_in_binder(&login));
        let callback = driver.oauth(&callback, McpHttpRoute::LocalOAuthIndieAuthCallback);
        let cookie = header(&callback, "Set-Cookie")
            .strip_prefix("vulcan_web_session=")
            .and_then(|rest| rest.split(';').next())
            .unwrap()
            .to_string();
        (cookie, header(&callback, "Location"))
    }

    /// The `Cookie` header a browser sends to the sign-in callback after
    /// `login` set its sign-in cookie.
    #[cfg(feature = "oauth")]
    fn sign_in_binder(login: &McpHttpResponse) -> String {
        let set = login
            .extra_headers
            .iter()
            .find(|(key, value)| {
                key.eq_ignore_ascii_case("set-cookie") && value.starts_with("vulcan_sign_in=")
            })
            .map(|(_, value)| value.clone())
            .expect("the sign-in cookie");
        assert!(set.contains("Path=/oauth/indieauth/callback;"), "{set}");
        assert!(
            set.contains("SameSite=Lax") && set.contains("HttpOnly"),
            "{set}"
        );
        set.split(';').next().unwrap().to_string()
    }

    /// A JSON request to the hub API with the web session `cookie`.
    #[cfg(feature = "oauth")]
    pub(crate) fn web_call(
        driver: &McpHttpDriver<'_, McpProtocolCore>,
        cookie: &str,
        method: &str,
        path: &str,
        body: &str,
    ) -> (u16, Value) {
        let request = McpHttpRequest {
            peer: None,
            cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
            method: method.into(),
            path: format!("/mcp/hub/api/{path}"),
            query: String::new(),
            headers: BTreeMap::from([
                ("cookie".into(), format!("vulcan_web_session={cookie}")),
                ("content-type".into(), "application/json".into()),
                ("origin".into(), "https://mcp.example.test".into()),
            ]),
            body: body.as_bytes().to_vec(),
        };
        let response = crate::hub_web::handle_hub_web(driver, &request, &format!("/api/{path}"));
        let value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
        (response.status, value)
    }

    /// Writes the config of a vault where `eric` (an operator) reads through
    /// `profile`, and `ana` is another person; `public` reads `Public/` only.
    #[cfg(feature = "oauth")]
    fn write_reader_config(vault: &std::path::Path, profile: &str) {
        std::fs::write(
            vault.join(".vulcan/config.toml"),
            format!(
                "[hub]\nenabled = true\n\n[hub.topics.general]\ndescription = \"All.\"\n\n\
                 [hub.humans.eric]\nme = \"https://identity.example.test/me\"\n\
                 profile = \"{profile}\"\n\n[hub.humans.ana]\n\n\
                 [hub.roles]\nowner = [\"human:eric\"]\noperator = [\"human:eric\"]\n\n\
                 [permissions.profiles.public]\nread = {{ allow = [\"folder:Public/**\"] }}\n\
                 hub = {{ access = \"post\", topics = \"all\", address = [\"owner\"] }}\n\
                 cpu_limit_ms = 5000\nmemory_limit_mb = 64\nstack_limit_kb = 256\n"
            ),
        )
        .unwrap();
    }

    /// The vault of [`write_reader_config`] with a public and a private
    /// note linking each other, scanned.
    #[cfg(feature = "oauth")]
    fn reader_vault(vault: &std::path::Path, profile: &str) {
        for (path, content) in [
            ("Public/Open.md", "# Open\n\nSee [[Private/Secret]].\n"),
            (
                "Private/Secret.md",
                "# Secret\n\nBack to [[Public/Open]].\n",
            ),
        ] {
            let file = vault.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, content).unwrap();
        }
        write_reader_config(vault, profile);
        vulcan_core::scan_vault(&VaultPaths::new(vault), vulcan_core::ScanMode::Full).unwrap();
    }

    #[cfg(feature = "oauth")]
    #[test]
    #[allow(clippy::too_many_lines)] // one stream's whole life
    fn the_live_stream_carries_what_a_person_may_see_as_it_happens() {
        use crate::web_app_api::{handle_web_app_live, LiveTiming};
        let temporary = tempfile::tempdir().unwrap();
        let listener = operator_listener(temporary.path());
        let vault = temporary.path().join("vault");
        reader_vault(&vault, "public");
        let driver = McpHttpDriver {
            inner: &listener,
            hosted: None,
            core_factory: factory,
            indieauth_exchange: web_exchange,
        };
        let timing = LiveTiming {
            poll: Duration::from_millis(1),
            keepalive: Duration::from_secs(3600),
        };
        let live = |cookie: Option<&str>, last: Option<&str>| {
            let mut headers = BTreeMap::new();
            if let Some(cookie) = cookie {
                headers.insert("cookie".into(), format!("vulcan_web_session={cookie}"));
            }
            if let Some(last) = last {
                headers.insert("last-event-id".into(), last.to_string());
            }
            McpHttpRequest {
                peer: None,
                cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
                method: "GET".into(),
                path: "/mcp/app/live".into(),
                query: "vault=personal".into(),
                headers,
                body: Vec::new(),
            }
        };
        let (mut connection, capture) = McpHttpConnection::for_test();
        handle_web_app_live(&driver, &live(None, None), &mut connection, timing, |_| {
            false
        })
        .unwrap();
        assert_eq!(capture.response().0, 401);

        let cookie = web_session(&driver);
        let paths = VaultPaths::new(&vault);
        let (mut connection, capture) = McpHttpConnection::for_test();
        handle_web_app_live(
            &driver,
            &live(Some(&cookie), None),
            &mut connection,
            timing,
            |tick| {
                if tick == 0 {
                    std::fs::write(vault.join("Public/Open.md"), "# Open\n\nEdited.\n").unwrap();
                    std::fs::write(vault.join("Private/Secret.md"), "# Secret\n\nHidden.\n")
                        .unwrap();
                    vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Incremental).unwrap();
                    let config = vulcan_core::load_vault_config(&paths).config.hub;
                    vulcan_app::hub::Hub::open(&paths, &config)
                        .unwrap()
                        .post(
                            &vulcan_app::hub::HubCaller::human("ana"),
                            &vulcan_app::hub::PostRequest {
                                to: Some("@owner".parse().unwrap()),
                                body: "Look at Open".into(),
                                ..vulcan_app::hub::PostRequest::default()
                            },
                            jiff::Timestamp::now(),
                        )
                        .unwrap();
                }
                tick < 1
            },
        )
        .unwrap();
        let (status, content_type, body) = capture.response();
        assert_eq!(status, 200, "{body}");
        assert_eq!(content_type, Some("text/event-stream"));
        assert!(
            body.contains("event: hub.unread\ndata: {\"unread\":0}"),
            "{body}"
        );
        assert!(
            body.contains("event: hub.unread\ndata: {\"unread\":1}"),
            "{body}"
        );
        assert!(body.contains("event: hub.event\ndata: "), "{body}");
        assert!(body.contains("Look at Open"), "{body}");
        assert!(
            body.contains(
                r#"event: vault.changed
data: {"paths":[{"path":"Public/Open.md","change":"modified"}],"generation":1}"#
            ),
            "{body}"
        );
        assert!(!body.contains("Private/Secret"), "{body}");
        assert!(!body.contains("event: reset"), "{body}");

        // Resuming replays nothing it cannot and says so.
        let (mut connection, capture) = McpHttpConnection::for_test();
        handle_web_app_live(
            &driver,
            &live(Some(&cookie), Some("0")),
            &mut connection,
            timing,
            |_| false,
        )
        .unwrap();
        // Replaying what the client missed still counts as a request.
        assert_eq!(connection.slots(), (true, true));
        let (_, _, body) = capture.response();
        assert!(body.starts_with("event: reset"), "{body}");
        assert!(
            body.contains("Look at Open"),
            "the hub resumes after the event id: {body}"
        );

        // A profile that stops being usable ends the stream.
        let (mut connection, capture) = McpHttpConnection::for_test();
        handle_web_app_live(
            &driver,
            &live(Some(&cookie), None),
            &mut connection,
            timing,
            |tick| {
                if tick == 0 {
                    write_reader_config(&vault, "unrestricted");
                }
                tick < 5
            },
        )
        .unwrap();
        let (_, _, body) = capture.response();
        assert!(body.contains("event: closed"), "{body}");
    }

    #[cfg(feature = "oauth")]
    #[test]
    fn the_live_stream_reports_the_vaults_sync_state_as_it_changes() {
        use crate::web_app_api::{handle_web_app_live_with, LiveTiming};
        use vulcan_sync::{SyncState, SyncStatus};
        let temporary = tempfile::tempdir().unwrap();
        let listener = operator_listener(temporary.path());
        let vault = temporary.path().join("vault");
        reader_vault(&vault, "public");
        let driver = McpHttpDriver {
            inner: &listener,
            hosted: None,
            core_factory: factory,
            indieauth_exchange: web_exchange,
        };
        let cookie = web_session(&driver);
        let request = McpHttpRequest {
            peer: None,
            cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
            method: "GET".into(),
            path: "/mcp/app/live".into(),
            query: "vault=personal".into(),
            headers: BTreeMap::from([("cookie".into(), format!("vulcan_web_session={cookie}"))]),
            body: Vec::new(),
        };
        // Idle, idle, fetching, failed, failed: three changes.
        let script = [
            SyncState::Clean,
            SyncState::Clean,
            SyncState::Fetching,
            SyncState::Error,
            SyncState::Error,
        ];
        let polls = std::cell::Cell::new(0);
        let sync = |root: &std::path::Path| {
            assert_eq!(root, vault.as_path());
            let state = script[polls.get().min(script.len() - 1)];
            polls.set(polls.get() + 1);
            Some(SyncStatus {
                pause: None,
                state,
                backend: "git".into(),
                vault: root.to_path_buf(),
                local_revision: None,
                remote_revision: None,
                accepted_revision: None,
                unresolved_conflicts: 0,
                detail: Some("push to origin failed".into()),
            })
        };
        let (mut connection, capture) = McpHttpConnection::for_test();
        handle_web_app_live_with(
            &driver,
            &request,
            &mut connection,
            LiveTiming {
                poll: Duration::from_millis(1),
                keepalive: Duration::from_secs(3600),
            },
            |tick| tick < 4,
            &sync,
        )
        .unwrap();
        // Past its first round the stream only waits: it holds a stream
        // slot and no longer a request slot.
        assert_eq!(connection.slots(), (false, true));
        let (status, _, body) = capture.response();
        assert_eq!(status, 200, "{body}");
        let events = body
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter(|data| data.contains("\"state\""))
            .collect::<Vec<_>>();
        assert_eq!(
            events,
            [
                r#"{"state":"idle","phase":"clean"}"#,
                r#"{"state":"syncing","phase":"fetching"}"#,
                r#"{"state":"error","phase":"error"}"#,
            ],
            "the `public` profile has no Git access, so no detail: {body}"
        );
        assert_eq!(body.matches("event: sync.status").count(), 3, "{body}");
    }

    /// A GET of the web app's API, `<endpoint>/app/api/<path>`, with the
    /// web session `cookie` when one is given.
    #[cfg(feature = "oauth")]
    fn app_get(
        driver: &McpHttpDriver<'_, McpProtocolCore>,
        cookie: Option<&str>,
        path: &str,
    ) -> (u16, Value) {
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let request = McpHttpRequest {
            peer: None,
            cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
            method: "GET".into(),
            path: format!("/mcp/app/api/{path}"),
            query: query.into(),
            headers: cookie
                .map(|cookie| ("cookie".into(), format!("vulcan_web_session={cookie}")))
                .into_iter()
                .collect(),
            body: Vec::new(),
        };
        let response = crate::web_app_api::handle_web_app_api(driver, &request, path);
        let value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
        (response.status, value)
    }

    /// A JSON POST to the web app's API with `headers` (a cookie, an
    /// origin) added to the content type.
    fn app_post(
        driver: &McpHttpDriver<'_, McpProtocolCore>,
        headers: &[(&str, &str)],
        path: &str,
        body: &Value,
    ) -> (u16, Value) {
        let mut all =
            BTreeMap::from([("content-type".to_string(), "application/json".to_string())]);
        for (name, value) in headers {
            all.insert((*name).to_string(), (*value).to_string());
        }
        let request = McpHttpRequest {
            peer: None,
            cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
            method: "POST".into(),
            path: format!("/mcp/app/api/{path}"),
            query: String::new(),
            headers: all,
            body: body.to_string().into_bytes(),
        };
        let response = crate::web_app_api::handle_web_app_api(driver, &request, path);
        let value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
        (response.status, value)
    }

    /// A person writes through their own profile, within the remote's
    /// ceiling, and only with a same-origin JSON POST.
    #[cfg(feature = "oauth")]
    #[test]
    fn people_manage_notes_through_their_own_profile() {
        let temporary = tempfile::tempdir().unwrap();
        let listener = operator_listener(temporary.path());
        let vault = temporary.path().join("vault");
        reader_vault(&vault, "editor");
        let config = vault.join(".vulcan/config.toml");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str(
            "\n[permissions.profiles.editor]\nread = { allow = [\"folder:Public/**\"] }\n\
             write = { allow = [\"folder:Public/**\"] }\nrefactor = { allow = [\"folder:Public/**\"] }\n\
             destructive = \"allow\"\ncpu_limit_ms = 5000\nmemory_limit_mb = 64\nstack_limit_kb = 256\n",
        );
        std::fs::write(&config, text).unwrap();
        let driver = McpHttpDriver {
            inner: &listener,
            hosted: None,
            core_factory: factory,
            indieauth_exchange: web_exchange,
        };
        let create = json!({"path": "Public/New", "body": "Hello."});
        assert_eq!(
            app_post(&driver, &[], "personal/notes/create", &create).0,
            401
        );

        let cookie = web_session(&driver);
        let session = format!("vulcan_web_session={cookie}");
        let own = [
            ("cookie", session.as_str()),
            ("origin", "https://mcp.example.test"),
        ];
        // Another site's page cannot change anything with the cookie.
        let foreign = [
            ("cookie", session.as_str()),
            ("origin", "https://evil.example"),
        ];
        let (status, refused) = app_post(&driver, &foreign, "personal/notes/create", &create);
        assert_eq!(status, 403, "{refused}");
        assert!(!vault.join("Public/New.md").exists());

        let (status, created) = app_post(&driver, &own, "personal/notes/create", &create);
        assert_eq!(status, 200, "{created}");
        assert_eq!(created["path"], "Public/New.md");
        assert!(vault.join("Public/New.md").exists());
        let (status, refused) = app_post(
            &driver,
            &own,
            "personal/notes/create",
            &json!({"path": "Private/New"}),
        );
        assert_eq!(status, 403, "outside the write paths: {refused}");

        // A hidden note is missing, to a move and a delete alike.
        for (route, body) in [
            (
                "personal/notes/delete",
                json!({"path": "Private/Secret.md", "dry_run": true}),
            ),
            (
                "personal/notes/move",
                json!({"path": "Private/Secret.md", "destination": "Public/S", "dry_run": true}),
            ),
        ] {
            let (status, answer) = app_post(&driver, &own, route, &body);
            assert_eq!(status, 404, "{route}: {answer}");
        }
        // Moving `Public/Open.md` would rewrite the hidden note's link to
        // it, which this person may not write, so it is refused without
        // naming that note.
        let (status, refused) = app_post(
            &driver,
            &own,
            "personal/notes/move",
            &json!({"path": "Public/Open.md", "destination": "Public/Moved", "dry_run": true}),
        );
        assert_eq!(status, 403, "{refused}");
        assert!(!refused.to_string().contains("Secret"), "{refused}");
        let (status, preview) = app_post(
            &driver,
            &own,
            "personal/notes/delete",
            &json!({"path": "Public/Open.md", "dry_run": true}),
        );
        assert_eq!(status, 200, "{preview}");
        assert_eq!(
            preview["backlink_count"], 0,
            "the hidden backlink is not shown: {preview}"
        );
        let (status, deleted) = app_post(
            &driver,
            &own,
            "personal/notes/delete",
            &json!({"path": "Public/New.md"}),
        );
        assert_eq!(status, 200, "{deleted}");
        assert!(!vault.join("Public/New.md").exists());

        // A profile beyond the remote's ceiling (`writer`) writes nothing.
        let mut text = std::fs::read_to_string(&config).unwrap();
        text = text.replace("profile = \"editor\"", "profile = \"unrestricted\"");
        std::fs::write(&config, text).unwrap();
        let (status, refused) = app_post(&driver, &own, "personal/notes/create", &create);
        assert_eq!(status, 403, "{refused}");
        assert!(refused.to_string().contains("exceeds"), "{refused}");
        assert!(!vault.join("Public/New.md").exists());
    }

    /// A person reads history and restores a version through their own
    /// profile: hidden notes and the hidden side of a commit stay hidden,
    /// and a restore is a same-origin JSON POST within the ceiling.
    #[cfg(feature = "oauth")]
    #[test]
    fn people_read_history_and_restore_through_their_own_profile() {
        let temporary = tempfile::tempdir().unwrap();
        let listener = operator_listener(temporary.path());
        let vault = temporary.path().join("vault");
        reader_vault(&vault, "editor");
        let config = vault.join(".vulcan/config.toml");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str(
            "\n[permissions.profiles.editor]\nread = { allow = [\"folder:Public/**\"] }\n\
             write = { allow = [\"folder:Public/**\"] }\ngit = \"allow\"\n\
             cpu_limit_ms = 5000\nmemory_limit_mb = 64\nstack_limit_kb = 256\n",
        );
        std::fs::write(&config, text).unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(&vault)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        };
        git(&["-c", "init.defaultBranch=main", "init", "-q"]);
        git(&["config", "user.name", "Vulcan Test"]);
        git(&["config", "user.email", "vulcan@example.com"]);
        std::fs::write(vault.join(".gitignore"), ".vulcan/\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "Start"]);
        let first = git(&["rev-parse", "HEAD"]);
        std::fs::write(vault.join("Public/Open.md"), "# Open\n\nChanged.\n").unwrap();
        std::fs::write(vault.join("Private/Secret.md"), "# Secret\n\nMoved on.\n").unwrap();
        git(&["commit", "-q", "-am", "Touch Private/Secret too"]);
        vulcan_core::scan_vault(&VaultPaths::new(&vault), vulcan_core::ScanMode::Full).unwrap();
        let driver = McpHttpDriver {
            inner: &listener,
            hosted: None,
            core_factory: factory,
            indieauth_exchange: web_exchange,
        };
        let cookie = web_session(&driver);

        let (status, timeline) = app_get(
            &driver,
            Some(&cookie),
            "personal/history?path=Public/Open.md",
        );
        assert_eq!(status, 200, "{timeline}");
        assert_eq!(timeline["entries"][0]["redacted"], true);
        assert!(!timeline.to_string().contains("Secret"), "{timeline}");
        let (status, _) = app_get(
            &driver,
            Some(&cookie),
            &format!("personal/history/version?path=Private/Secret.md&commit={first}"),
        );
        assert_eq!(status, 404);

        let session = format!("vulcan_web_session={cookie}");
        let own = [
            ("cookie", session.as_str()),
            ("origin", "https://mcp.example.test"),
        ];
        let foreign = [
            ("cookie", session.as_str()),
            ("origin", "https://evil.example"),
        ];
        let restore = json!({"path": "Public/Open.md", "commit": first});
        let (status, refused) = app_post(&driver, &foreign, "personal/notes/restore", &restore);
        assert_eq!(status, 403, "{refused}");
        let (status, refused) = app_post(
            &driver,
            &own,
            "personal/notes/restore",
            &json!({"path": "Private/Secret.md", "commit": first}),
        );
        assert_eq!(status, 404, "a hidden note is missing: {refused}");
        assert_eq!(
            std::fs::read_to_string(vault.join("Public/Open.md")).unwrap(),
            "# Open\n\nChanged.\n"
        );
        let (status, restored) = app_post(&driver, &own, "personal/notes/restore", &restore);
        assert_eq!(status, 200, "{restored}");
        assert_eq!(
            std::fs::read_to_string(vault.join("Public/Open.md")).unwrap(),
            "# Open\n\nSee [[Private/Secret]].\n"
        );

        // A profile beyond the remote's ceiling (`writer`) restores nothing.
        let mut text = std::fs::read_to_string(&config).unwrap();
        text = text.replace("profile = \"editor\"", "profile = \"unrestricted\"");
        std::fs::write(&config, text).unwrap();
        std::fs::write(vault.join("Public/Open.md"), "# Open\n\nAgain.\n").unwrap();
        let (status, refused) = app_post(&driver, &own, "personal/notes/restore", &restore);
        assert_eq!(status, 403, "{refused}");
        assert!(refused.to_string().contains("exceeds"), "{refused}");
        assert_eq!(
            std::fs::read_to_string(vault.join("Public/Open.md")).unwrap(),
            "# Open\n\nAgain.\n"
        );
    }

    /// A loopback listener without a token admits any local caller, so a
    /// change must still come from its own origin as JSON.
    #[test]
    fn a_loopback_listener_takes_changes_from_its_own_origin_only() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        std::fs::write(temporary.path().join("Home.md"), "# Home\n").unwrap();
        vulcan_core::paths::initialize_vulcan_dir(&paths).unwrap();
        vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
        let mut listener = host::<McpProtocolCore>(&paths);
        listener.requested_profile = Some("writer".into());
        let driver = driver(&listener);
        let body = json!({"text": "an idea"});
        let host_header = ("host", "127.0.0.1:4321");
        for headers in [
            vec![host_header, ("origin", "https://evil.example")],
            vec![host_header, ("origin", "null")],
            vec![host_header, ("content-type", "text/plain")],
        ] {
            // A foreign origin is already turned away as a connection
            // (401); a non-JSON change by the change check (403).
            let (status, refused) = app_post(&driver, &headers, "default/inbox", &body);
            assert!(
                matches!(status, 401 | 403),
                "{headers:?}: {status} {refused}"
            );
        }
        assert!(!temporary.path().join("Inbox.md").exists());
        let (status, captured) = app_post(
            &driver,
            &[host_header, ("origin", "http://127.0.0.1:4321")],
            "default/inbox",
            &body,
        );
        assert_eq!(status, 200, "{captured}");
        assert!(temporary.path().join("Inbox.md").exists());

        // The listener's profile bounds the writes.
        listener.requested_profile = Some("readonly".into());
        let driver = self::driver(&listener);
        let (status, refused) = app_post(&driver, &[host_header], "default/inbox", &body);
        assert_eq!(status, 403, "{refused}");
    }

    #[cfg(feature = "oauth")]
    #[test]
    fn people_read_the_wiki_through_their_own_profile() {
        let temporary = tempfile::tempdir().unwrap();
        let listener = operator_listener(temporary.path());
        let vault = temporary.path().join("vault");
        reader_vault(&vault, "public");
        let driver = McpHttpDriver {
            inner: &listener,
            hosted: None,
            core_factory: factory,
            indieauth_exchange: web_exchange,
        };

        let (status, me) = app_get(&driver, None, "me");
        assert_eq!(status, 200);
        assert_eq!(me["signed_in"], false);
        assert_eq!(me["vaults"], serde_json::json!([]));
        assert_eq!(app_get(&driver, None, "personal/notes").0, 401);

        let cookie = web_session(&driver);
        let (status, me) = app_get(&driver, Some(&cookie), "me");
        assert_eq!(status, 200, "{me}");
        assert_eq!(me["signed_in"], true);
        assert_eq!(me["vaults"][0]["id"], "personal", "{me}");
        assert_eq!(me["vaults"][0]["human"], "eric", "{me}");
        assert_eq!(me["vaults"][0]["profile"], "public");
        assert_eq!(me["vaults"][0]["operator"], true);

        let (status, notes) = app_get(&driver, Some(&cookie), "personal/notes");
        assert_eq!(status, 200, "{notes}");
        assert_eq!(notes["notes"][0]["path"], "Public/Open.md");
        assert_eq!(notes["notes"].as_array().unwrap().len(), 1, "{notes}");
        let (status, note) = app_get(&driver, Some(&cookie), "personal/note?path=Public/Open");
        assert_eq!(status, 200, "{note}");
        assert_eq!(note["path"], "Public/Open.md");
        // The backlink from the hidden note is hidden too.
        assert_eq!(note["backlinks"], serde_json::json!([]), "{note}");
        assert!(!note.to_string().contains("/n/Private/Secret.md"), "{note}");
        let (status, _) = app_get(
            &driver,
            Some(&cookie),
            "personal/note?path=Private/Secret.md",
        );
        assert_eq!(status, 404);
        assert_eq!(app_get(&driver, Some(&cookie), "elsewhere/notes").0, 404);

        // In the hub, the person's profile bounds what they may follow and
        // address, as it bounds what they read.
        let (status, refused) =
            web_call(&driver, &cookie, "POST", "subscribe", r#"{"paths":["**"]}"#);
        assert_eq!(status, 403, "{refused}");
        let (status, followed) = web_call(
            &driver,
            &cookie,
            "POST",
            "subscribe",
            r#"{"paths":["Public/**"]}"#,
        );
        assert_eq!(status, 200, "{followed}");
        let (status, refused) = web_call(
            &driver,
            &cookie,
            "POST",
            "post",
            r#"{"to":"human:ana","body":"Hi"}"#,
        );
        assert_eq!(status, 403, "{refused}");

        // A profile beyond the remote's ceiling (`writer`) is refused, not
        // silently narrowed.
        write_reader_config(&vault, "unrestricted");
        let (status, refused) = app_get(&driver, Some(&cookie), "personal/notes");
        assert_eq!(status, 403, "{refused}");
        assert!(refused.to_string().contains("exceeds"), "{refused}");
    }

    /// A site scopes the app's listings and live events to its pages, within
    /// the person's profile, and `me` lists the vault's sites.
    #[cfg(feature = "oauth")]
    #[test]
    #[allow(clippy::too_many_lines)] // one reader across every scoped surface
    fn sites_scope_the_wiki_and_its_live_stream() {
        use crate::web_app_api::{handle_web_app_live, LiveTiming};
        let temporary = tempfile::tempdir().unwrap();
        let listener = operator_listener(temporary.path());
        let vault = temporary.path().join("vault");
        reader_vault(&vault, "public");
        std::fs::create_dir_all(vault.join("Public/Inner")).unwrap();
        std::fs::write(vault.join("Public/Inner/Deep.md"), "# Deep\n").unwrap();
        let config = vault.join(".vulcan/config.toml");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str(
            "\n[sites]\ndefault = \"inner\"\n\n[sites.inner]\nroot = \"Public/Inner\"\ntitle = \"Inner\"\n",
        );
        std::fs::write(&config, text).unwrap();
        let paths = VaultPaths::new(&vault);
        vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
        let driver = McpHttpDriver {
            inner: &listener,
            hosted: None,
            core_factory: factory,
            indieauth_exchange: web_exchange,
        };
        let cookie = web_session(&driver);

        let (status, me) = app_get(&driver, Some(&cookie), "me");
        assert_eq!(status, 200, "{me}");
        assert_eq!(me["vaults"][0]["default_site"], "inner", "{me}");
        assert_eq!(me["vaults"][0]["sites"][0]["name"], "all", "{me}");
        assert_eq!(me["vaults"][0]["sites"][1]["name"], "inner", "{me}");
        assert_eq!(me["vaults"][0]["sites"][1]["title"], "Inner", "{me}");
        assert_eq!(me["vaults"][0]["sites"][1]["root"], "Public/Inner", "{me}");

        let (status, notes) = app_get(&driver, Some(&cookie), "personal/notes");
        assert_eq!(status, 200, "{notes}");
        assert_eq!(notes["notes"].as_array().unwrap().len(), 1, "{notes}");
        assert_eq!(notes["notes"][0]["path"], "Public/Inner/Deep.md");
        let (_, all) = app_get(&driver, Some(&cookie), "personal/notes?site=all");
        assert_eq!(all["notes"].as_array().unwrap().len(), 2, "{all}");
        let (status, open) = app_get(&driver, Some(&cookie), "personal/note?path=Public/Open");
        assert_eq!(status, 200, "{open}");
        assert_eq!(open["outside"], true);
        assert_eq!(
            app_get(&driver, Some(&cookie), "personal/notes?site=gone").0,
            404
        );

        let timing = LiveTiming {
            poll: Duration::from_millis(1),
            keepalive: Duration::from_secs(3600),
        };
        let live = |query: &str| McpHttpRequest {
            peer: None,
            cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
            method: "GET".into(),
            path: "/mcp/app/live".into(),
            query: query.into(),
            headers: BTreeMap::from([("cookie".into(), format!("vulcan_web_session={cookie}"))]),
            body: Vec::new(),
        };
        let (mut connection, capture) = McpHttpConnection::for_test();
        handle_web_app_live(
            &driver,
            &live("vault=personal&site=gone"),
            &mut connection,
            timing,
            |_| false,
        )
        .unwrap();
        assert_eq!(capture.response().0, 404);

        let (mut connection, capture) = McpHttpConnection::for_test();
        handle_web_app_live(
            &driver,
            &live("vault=personal"),
            &mut connection,
            timing,
            |tick| {
                if tick == 0 {
                    std::fs::write(vault.join("Public/Open.md"), "# Open\n\nEdited.\n").unwrap();
                    std::fs::write(vault.join("Public/Inner/Deep.md"), "# Deep\n\nEdited.\n")
                        .unwrap();
                    vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Incremental).unwrap();
                }
                tick < 1
            },
        )
        .unwrap();
        let (status, _, body) = capture.response();
        assert_eq!(status, 200, "{body}");
        assert!(
            body.contains(
                r#"event: vault.changed
data: {"paths":[{"path":"Public/Inner/Deep.md","change":"modified"}],"outside":[{"path":"Public/Open.md","change":"modified"}],"generation":1}"#
            ),
            "{body}"
        );
    }

    /// Every wiki read beyond the note itself keeps to the person's read
    /// paths: the hidden note neither appears nor shows through its links.
    #[cfg(feature = "oauth")]
    #[test]
    fn every_wiki_read_keeps_to_the_persons_read_paths() {
        let temporary = tempfile::tempdir().unwrap();
        let listener = operator_listener(temporary.path());
        let vault = temporary.path().join("vault");
        reader_vault(&vault, "public");
        let driver = McpHttpDriver {
            inner: &listener,
            hosted: None,
            core_factory: factory,
            indieauth_exchange: web_exchange,
        };
        let cookie = web_session(&driver);
        let read = |path: &str| app_get(&driver, Some(&cookie), path);

        let (status, preview) = read("personal/preview?path=Public/Open");
        assert_eq!(status, 200, "{preview}");
        assert!(
            preview["html"].as_str().unwrap().contains("Open"),
            "{preview}"
        );
        assert!(!preview.to_string().contains("/n/Private/"), "{preview}");
        assert_eq!(read("personal/preview?path=Private/Secret").0, 404);

        let (status, graph) = read("personal/graph");
        assert_eq!(status, 200, "{graph}");
        assert_eq!(graph["nodes"][0]["path"], "Public/Open.md", "{graph}");
        assert_eq!(graph["nodes"].as_array().unwrap().len(), 1, "{graph}");
        assert_eq!(graph["edges"], serde_json::json!([]), "{graph}");
        let (status, local) = read("personal/graph?around=Public/Open&depth=2");
        assert_eq!(status, 200, "{local}");
        assert!(!local.to_string().contains("Private/"), "{local}");
        assert_eq!(read("personal/graph?around=Private/Secret").0, 404);

        std::fs::write(
            vault.join("Private/Secret.md"),
            "---\ncodename: owl\n---\n# Secret\n\nBack to [[Public/Open]].\n",
        )
        .unwrap();
        vulcan_core::scan_vault(&VaultPaths::new(&vault), vulcan_core::ScanMode::Incremental)
            .unwrap();
        let (status, keys) = read("personal/properties");
        assert_eq!(status, 200, "{keys}");
        assert!(!keys.to_string().contains("codename"), "{keys}");
        let (status, values) = read("personal/properties?key=codename");
        assert_eq!(status, 200, "{values}");
        assert_eq!(values["values"], serde_json::json!([]), "{values}");

        // Not a Git repository: no history, and why.
        let (status, history) = read("personal/history?path=Public/Open");
        assert_eq!(status, 200, "{history}");
        assert_eq!(history["entries"], serde_json::json!([]), "{history}");
        assert!(history["unavailable"].is_string(), "{history}");
        assert_eq!(read("personal/history?path=Private/Secret").0, 404);
    }

    #[cfg(feature = "oauth")]
    #[test]
    fn operators_rename_and_revoke_grants_on_the_web() {
        use crate::mcp_remote_runtime::NamedServiceTokenCreation;
        let temporary = tempfile::tempdir().unwrap();
        let listener = operator_listener(temporary.path());
        let named = listener.named_runtime.as_ref().unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let (grant, _) = named
            .create_service_token(
                &NamedServiceTokenCreation {
                    remote_instance_id: listener.instance_id,
                    subject: "https://identity.example.test/me",
                    audience: "https://mcp.example.test/mcp",
                    wiki_id: None,
                    name: "sprites",
                    permission_profile: None,
                    expires: "7d",
                    now,
                    replaces: None,
                    id: None,
                    pairing_approver: None,
                },
                false,
            )
            .unwrap();
        let driver = McpHttpDriver {
            inner: &listener,
            hosted: None,
            core_factory: factory,
            indieauth_exchange: web_exchange,
        };
        let cookie = web_session(&driver);
        let (status, list) = web_call(&driver, &cookie, "GET", "grants", "");
        assert_eq!(status, 200, "{list}");
        assert_eq!(list["grants"][0]["kind"], "service_token");
        assert_eq!(list["grants"][0]["state"], "active");
        let id = grant.id.to_string();

        let (status, renamed) = web_call(
            &driver,
            &cookie,
            "POST",
            &format!("grants/{id}/rename"),
            r#"{"name":"sprite-workers"}"#,
        );
        assert_eq!(status, 200, "{renamed}");
        assert_eq!(renamed["grant"]["name"], "sprite-workers");
        let (status, _) = web_call(
            &driver,
            &cookie,
            "POST",
            &format!("grants/{id}/rename"),
            r#"{"name":"bad name"}"#,
        );
        assert_eq!(status, 400);
        let (status, _) = web_call(
            &driver,
            &cookie,
            "POST",
            &format!("grants/{}/revoke", ulid::Ulid::new()),
            "{}",
        );
        assert_eq!(status, 404);

        let (status, revoked) = web_call(
            &driver,
            &cookie,
            "POST",
            &format!("grants/{id}/revoke"),
            "{}",
        );
        assert_eq!(status, 200, "{revoked}");
        assert!(revoked["grant"]["revoked_at"].is_u64());
        let (_, list) = web_call(&driver, &cookie, "GET", "grants", "");
        assert_eq!(list["grants"][0]["state"], "revoked");
    }

    /// Calls the hub API with `token` as the bearer, no web session.
    #[cfg(feature = "oauth")]
    fn bearer_call(
        driver: &McpHttpDriver<'_, McpProtocolCore>,
        token: &str,
        path: &str,
    ) -> (u16, Value) {
        let request = McpHttpRequest {
            peer: None,
            cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
            method: "GET".into(),
            path: format!("/mcp/hub/api/{path}"),
            query: String::new(),
            headers: BTreeMap::from([("authorization".into(), format!("Bearer {token}"))]),
            body: Vec::new(),
        };
        let response = crate::hub_web::handle_hub_web(driver, &request, &format!("/api/{path}"));
        let value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
        (response.status, value)
    }

    #[cfg(feature = "oauth")]
    #[test]
    fn operators_make_service_tokens_on_the_web_and_see_them_once() {
        let temporary = tempfile::tempdir().unwrap();
        let listener = operator_listener(temporary.path());
        // As the CLI's factory does: the core speaks as the config's grant.
        let driver = McpHttpDriver {
            inner: &listener,
            hosted: None,
            core_factory: |config| {
                let (key, name) = (config.grant_key.clone(), config.grant_name.clone());
                let mut core = factory(config)?;
                core.set_grant(key, name);
                Ok(core)
            },
            indieauth_exchange: web_exchange,
        };
        let cookie = web_session(&driver);
        // The form offers the profiles within the remote's `writer` ceiling.
        let (status, list) = web_call(&driver, &cookie, "GET", "grants", "");
        assert_eq!(status, 200, "{list}");
        assert_eq!(list["default_profile"], "writer");
        let offered = list["token_profiles"].as_array().unwrap();
        assert!(offered.iter().any(|name| name == "writer"), "{list}");
        assert!(
            offered.iter().any(|name| name == "daily-wiki-agent"),
            "{list}"
        );
        assert!(!offered.iter().any(|name| name == "unrestricted"), "{list}");

        let (status, created) = web_call(
            &driver,
            &cookie,
            "POST",
            "grants/token",
            r#"{"name":"ci","expires":"7d","profile":"daily-wiki-agent"}"#,
        );
        assert_eq!(status, 201, "{created}");
        let token = created["token"].as_str().unwrap().to_string();
        assert_eq!(created["grant"]["kind"], "service_token");
        assert_eq!(created["grant"]["name"], "ci");
        assert_eq!(created["grant"]["permission_profile"], "daily-wiki-agent");
        assert_eq!(created["grant"]["state"], "active");
        assert_eq!(
            created["grant"]["subject"],
            "https://identity.example.test/me"
        );
        // The list never shows it again, and the token works as a bearer.
        let (_, list) = web_call(&driver, &cookie, "GET", "grants", "");
        assert!(!list.to_string().contains(&token));
        assert_eq!(list["grants"][0]["name"], "ci");
        let (status, me) = bearer_call(&driver, &token, "me");
        assert_eq!(status, 200, "{me}");
        assert_eq!(me["grant"], "ci");

        // Revoking it from the browser ends it at once.
        let id = created["grant"]["id"].as_str().unwrap();
        let (status, _) = web_call(
            &driver,
            &cookie,
            "POST",
            &format!("grants/{id}/revoke"),
            "{}",
        );
        assert_eq!(status, 200);
        let (_, me) = bearer_call(&driver, &token, "me");
        assert_eq!(me["signed_in"], false, "{me}");

        for (body, why) in [
            (
                r#"{"name":"wide","expires":"7d","profile":"unrestricted"}"#,
                "ceiling",
            ),
            (r#"{"name":"forever","expires":"10y"}"#, "expiry"),
            (r#"{"name":"bad name","expires":"7d"}"#, "name"),
            (r#"{"name":"no expiry"}"#, "shape"),
        ] {
            let (status, refused) = web_call(&driver, &cookie, "POST", "grants/token", body);
            assert_eq!(status, 400, "{why}: {refused}");
            assert!(refused.get("token").is_none());
        }
        let (status, _) = web_call(&driver, &cookie, "GET", "grants/token", "");
        assert_eq!(status, 405);
    }

    #[cfg(feature = "oauth")]
    #[test]
    #[allow(clippy::too_many_lines)] // Registers the vault, seeds failures, and checks three callers.
    fn operator_views_report_vault_status_and_health_to_operators_only() {
        use crate::mcp_remote_runtime::NamedServiceTokenCreation;
        let temporary = tempfile::tempdir().unwrap();
        let mut listener = operator_listener(temporary.path());
        let vault = temporary.path().join("vault");
        let registry = crate::registry::WikiRegistry::at(temporary.path().join("daemon.toml"));
        for (id, path) in [
            ("personal", vault.clone()),
            ("other", temporary.path().join("other")),
        ] {
            std::fs::create_dir_all(&path).unwrap();
            registry
                .add(
                    &crate::registry::AddWikiRequest {
                        source: None,
                        id: crate::registry::WikiId::parse(id).unwrap(),
                        path,
                        profile: None,
                        groups: Vec::new(),
                        git_dir: None,
                        permissions_profile: None,
                        sync_backend: Some("none".into()),
                        platform_profile: None,
                    },
                    false,
                )
                .unwrap();
        }
        let state_root = temporary.path().join("state");
        let failures = vulcan_app::sync_failures::SyncFailureLog::in_state_root(&state_root);
        for (wiki, message) in [("personal", "push refused"), ("other", "secret elsewhere")] {
            failures
                .record(
                    &vulcan_app::sync_failures::SyncFailureRecord::new(
                        vulcan_app::sync_failures::SyncFailureOrigin::Daemon,
                        "failed",
                        temporary.path(),
                        message,
                    )
                    .with_wiki(Some(wiki)),
                )
                .unwrap();
        }
        listener.admin = crate::web_admin::AdminSource::at(crate::process::DaemonProcessContext {
            registry,
            state_root: state_root.clone(),
            device_identity: vulcan_app::device_identity::DeviceIdentityStore::at(
                state_root.join("identity"),
            ),
            verbosity: vulcan_core::Verbosity::Normal,
        });
        let (_, token) = listener
            .named_runtime
            .as_ref()
            .unwrap()
            .create_service_token(
                &NamedServiceTokenCreation {
                    remote_instance_id: listener.instance_id,
                    subject: "https://identity.example.test/me",
                    audience: "https://mcp.example.test/mcp",
                    wiki_id: None,
                    name: "reader",
                    permission_profile: Some("daily-wiki-agent"),
                    expires: "7d",
                    now: unix_seconds(),
                    replaces: None,
                    id: None,
                    pairing_approver: None,
                },
                false,
            )
            .unwrap();
        let driver = McpHttpDriver {
            inner: &listener,
            hosted: None,
            core_factory: factory,
            indieauth_exchange: web_exchange,
        };
        let cookie = web_session(&driver);

        let (status, vaults) = web_call(&driver, &cookie, "GET", "admin/vaults", "");
        assert_eq!(status, 200, "{vaults}");
        assert_eq!(vaults["daemon_running"], false);
        let listed = vaults["vaults"].as_array().unwrap();
        assert_eq!(listed.len(), 1, "only the listener's own vault: {vaults}");
        assert_eq!(listed[0]["id"], "personal");
        assert_eq!(listed[0]["registered"], true);
        assert_eq!(listed[0]["health"]["state"], "unindexed");

        let (status, health) = web_call(&driver, &cookie, "GET", "admin/health", "");
        assert_eq!(status, 200, "{health}");
        assert_eq!(health["daemon"]["running"], false);
        assert_eq!(health["listener"]["pid"], std::process::id());
        assert_eq!(health["listener"]["in_daemon"], false);
        assert!(health["listener"]["uptime_ms"].is_u64());
        let errors = health["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1, "{health}");
        assert_eq!(errors[0]["vault"], "personal");
        assert_eq!(errors[0]["source"], "sync");
        assert!(!health.to_string().contains("secret elsewhere"));
        let (status, _) = web_call(&driver, &cookie, "POST", "admin/health", "{}");
        assert_eq!(status, 405);
        let (status, _) = web_call(&driver, &cookie, "GET", "admin/elsewhere", "");
        assert_eq!(status, 404);

        // A connection is refused, whatever its profile.
        let token = token.unwrap();
        for path in ["admin/vaults", "admin/health", "grants"] {
            let (status, refused) = bearer_call(&driver, token.expose(), path);
            assert_eq!(status, 403, "{path}: {refused}");
            assert_eq!(refused["error"]["code"], "permission_denied");
        }
        // So is a person who is no operator.
        std::fs::write(
            vault.join(".vulcan/config.toml"),
            "[hub]\nenabled = true\n\n[hub.topics.general]\ndescription = \"All.\"\n\n\
             [hub.humans.eric]\nme = \"https://identity.example.test/me\"\n",
        )
        .unwrap();
        for (method, path, body) in [
            ("GET", "admin/vaults", ""),
            ("GET", "admin/health", ""),
            ("POST", "grants/token", r#"{"name":"ci","expires":"7d"}"#),
        ] {
            let (status, refused) = web_call(&driver, &cookie, method, path, body);
            assert_eq!(status, 403, "{path}: {refused}");
            assert_eq!(refused["error"]["code"], "permission_denied");
        }
    }

    #[cfg(feature = "oauth")]
    fn unix_seconds() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    #[cfg(feature = "oauth")]
    #[test]
    #[allow(clippy::too_many_lines)] // Builds a named listener, a token and two hub calls.
    fn a_service_token_posts_to_the_hub_api_as_its_named_grant() {
        use crate::mcp_remote_runtime::{
            NamedMcpRuntime, NamedMcpVaultRuntime, NamedServiceTokenCreation,
        };
        let temporary = tempfile::tempdir().unwrap();
        let vault = temporary.path().join("vault");
        std::fs::create_dir_all(vault.join(".vulcan")).unwrap();
        std::fs::write(
            vault.join(".vulcan/config.toml"),
            "[hub]\nenabled = true\n\n[hub.topics.general]\ndescription = \"All.\"\n",
        )
        .unwrap();
        let paths = VaultPaths::new(&vault);
        let mut listener = host::<McpProtocolCore>(&paths);
        listener.oauth = Some(Arc::new(
            vulcan_core::LocalOAuthIssuer::from_config(vulcan_core::LocalOAuthIssuerConfig {
                public_url: "https://mcp.example.test/mcp".into(),
                client_id: "static-client".into(),
                client_secret: "static-secret".into(),
                signing_key: "test-signing-key".into(),
                subject: "https://identity.example.test/me".into(),
                dcr_enabled: false,
            })
            .unwrap(),
        ));
        let named = NamedMcpRuntime {
            remote_id: crate::mcp_remote::McpRemoteId::parse("personal").unwrap(),
            vaults: BTreeMap::from([(
                crate::registry::WikiId::parse("personal").unwrap(),
                NamedMcpVaultRuntime {
                    paths: paths.clone(),
                    ceiling_profile: "writer".into(),
                    default_profile: "writer".into(),
                },
            )]),
            authorization_store: crate::mcp_state::McpAuthorizationStore::at(
                temporary.path().join("state"),
            ),
            pairing: None,
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let (_, token) = named
            .create_service_token(
                &NamedServiceTokenCreation {
                    remote_instance_id: listener.instance_id,
                    subject: "https://identity.example.test/me",
                    audience: "https://mcp.example.test/mcp",
                    wiki_id: None,
                    name: "sprites",
                    permission_profile: None,
                    expires: "7d",
                    now,
                    replaces: None,
                    id: None,
                    pairing_approver: None,
                },
                false,
            )
            .unwrap();
        let token = token.unwrap();
        listener.named_runtime = Some(named);
        // As the CLI's factory does: the core speaks as the config's grant.
        let driver = McpHttpDriver {
            inner: &listener,
            hosted: None,
            core_factory: |config| {
                let (key, name) = (config.grant_key.clone(), config.grant_name.clone());
                let mut core = factory(config)?;
                core.set_grant(key, name);
                Ok(core)
            },
            indieauth_exchange: web_exchange,
        };
        let request = |method: &str, path: &str, body: &[u8]| McpHttpRequest {
            peer: None,
            cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
            method: method.into(),
            path: path.into(),
            query: "session=worker-1".into(),
            headers: BTreeMap::from([
                ("authorization".into(), format!("Bearer {}", token.expose())),
                ("content-type".into(), "application/json".into()),
            ]),
            body: body.to_vec(),
        };
        let body = |response: &McpHttpResponse| -> Value {
            serde_json::from_slice(&response.body).unwrap()
        };
        let me = crate::hub_web::handle_hub_web(
            &driver,
            &request("GET", "/mcp/hub/api/me", b""),
            "/api/me",
        );
        assert_eq!(me.status, 200, "{}", body(&me));
        assert_eq!(body(&me)["grant"], "sprites");
        let posted = crate::hub_web::handle_hub_web(
            &driver,
            &request(
                "POST",
                "/mcp/hub/api/post",
                br#"{"to":"topic:general","title":"Hello","body":"From a sprite."}"#,
            ),
            "/api/post",
        );
        assert_eq!(posted.status, 200, "{}", body(&posted));
        let sender = &body(&posted)["post"]["sender"];
        assert_eq!(sender["grant"], "sprites", "{sender}");
        assert_eq!(sender["session"], "worker-1", "{sender}");
    }

    #[cfg(feature = "oauth")]
    #[test]
    fn web_sessions_survive_a_restart_and_can_be_listed_and_revoked() {
        fn driver(listener: &McpHttpHost<McpProtocolCore>) -> McpHttpDriver<'_, McpProtocolCore> {
            McpHttpDriver {
                inner: listener,
                hosted: None,
                core_factory: factory,
                indieauth_exchange: web_exchange,
            }
        }
        let temporary = tempfile::tempdir().unwrap();
        let persistent = |listener: &mut McpHttpHost<McpProtocolCore>| {
            let named = listener.named_runtime.as_ref().unwrap();
            listener.hub_web = Arc::new(crate::hub_web::HubWebSessions::persistent(
                named.authorization_store.clone(),
                named.remote_id.clone(),
            ));
        };
        let mut listener = operator_listener(temporary.path());
        persistent(&mut listener);
        reader_vault(&temporary.path().join("vault"), "public");
        let cookie = web_session(&driver(&listener));
        let (status, listed) = web_call(&driver(&listener), &cookie, "GET", "sessions", "");
        assert_eq!(status, 200, "{listed}");
        assert_eq!(listed["stored"], true);
        let sessions = listed["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 1, "{listed}");
        assert_eq!(sessions[0]["current"], true);
        assert_eq!(sessions[0]["subject"], "https://identity.example.test/me");
        assert!(
            !listed.to_string().contains(&cookie),
            "tokens are never listed"
        );
        let id = sessions[0]["id"].as_str().unwrap().to_string();

        // A restart: a new listener over the same state still knows it.
        drop(listener);
        let mut restarted = operator_listener(temporary.path());
        persistent(&mut restarted);
        let (status, me) = web_call(&driver(&restarted), &cookie, "GET", "me", "");
        assert_eq!(status, 200, "{me}");
        assert_eq!(me["signed_in"], true, "{me}");
        // The app's `me` renews the browser's cookie for another 30 days.
        let request = McpHttpRequest {
            peer: None,
            cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
            method: "GET".into(),
            path: "/mcp/app/api/me".into(),
            query: String::new(),
            headers: BTreeMap::from([("cookie".into(), format!("vulcan_web_session={cookie}"))]),
            body: Vec::new(),
        };
        let renewed = crate::web_app_api::handle_web_app_api(&driver(&restarted), &request, "me");
        assert!(
            renewed
                .extra_headers
                .iter()
                .any(|(name, value)| name == "Set-Cookie"
                    && value.contains(&cookie)
                    && value.contains("Max-Age=2592000")),
            "{:?}",
            renewed.extra_headers
        );

        let (status, revoked) = web_call(
            &driver(&restarted),
            &cookie,
            "POST",
            &format!("sessions/{id}/revoke"),
            "{}",
        );
        assert_eq!(status, 200, "{revoked}");
        let (_, me) = web_call(&driver(&restarted), &cookie, "GET", "me", "");
        assert_ne!(me["signed_in"], true, "{me}");
    }

    #[cfg(feature = "oauth")]
    #[test]
    fn someone_not_a_hub_person_still_sees_their_own_sessions() {
        let temporary = tempfile::tempdir().unwrap();
        let mut listener = operator_listener(temporary.path());
        let named = listener.named_runtime.as_ref().unwrap();
        listener.hub_web = Arc::new(crate::hub_web::HubWebSessions::persistent(
            named.authorization_store.clone(),
            named.remote_id.clone(),
        ));
        // The hub declares no one with this identity.
        std::fs::write(
            temporary.path().join("vault/.vulcan/config.toml"),
            "[hub]\nenabled = true\n\n[hub.humans.ana]\n",
        )
        .unwrap();
        let driver = McpHttpDriver {
            inner: &listener,
            hosted: None,
            core_factory: factory,
            indieauth_exchange: web_exchange,
        };
        let cookie = web_session(&driver);
        let (status, _) = web_call(&driver, &cookie, "GET", "threads", "");
        assert_eq!(status, 403);
        let (status, listed) = web_call(&driver, &cookie, "GET", "sessions", "");
        assert_eq!(status, 200, "{listed}");
        assert_eq!(listed["sessions"].as_array().unwrap().len(), 1, "{listed}");
    }

    #[cfg(feature = "oauth")]
    #[test]
    fn web_sign_in_returns_to_a_checked_app_path() {
        let temporary = tempfile::tempdir().unwrap();
        let listener = operator_listener(temporary.path());
        reader_vault(&temporary.path().join("vault"), "public");
        let driver = McpHttpDriver {
            inner: &listener,
            hosted: None,
            core_factory: factory,
            indieauth_exchange: web_exchange,
        };
        let (_, landed) = sign_in(
            &driver,
            "to=app&return=%2Fmcp%2Fapp%2Fpersonal%2Fhub%2Fpost%2F01ABC",
        );
        assert_eq!(landed, "/mcp/app/personal/hub/post/01ABC");
        // A path outside the app lands on the app's start instead.
        let (_, landed) = sign_in(&driver, "to=app&return=%2F%2Fevil.example%2F");
        assert_eq!(landed, "/mcp/app/");
        let (_, landed) = sign_in(&driver, "to=app&return=%2Fmcp%2Foauth%2Fauthorize");
        assert_eq!(landed, "/mcp/app/");
    }

    #[cfg(feature = "oauth")]
    #[test]
    #[allow(clippy::too_many_lines)]
    fn web_sign_in_gives_a_cookie_session_that_acts_as_the_hub_person() {
        use crate::mcp_http_routes::{McpHttpRoute, McpHttpRouteHandler};
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        std::fs::create_dir_all(temporary.path().join(".vulcan")).unwrap();
        std::fs::write(
            temporary.path().join(".vulcan/config.toml"),
            "[hub]\nenabled = true\n\n[hub.topics.general]\ndescription = \"All.\"\n\n\
             [hub.humans.eric]\nme = \"https://identity.example.test/me\"\n\n\
             [hub.roles]\noperator = [\"human:eric\"]\n",
        )
        .unwrap();
        let mut listener = host::<McpProtocolCore>(&paths);
        // A person acts within what the listener exposes: here, posting.
        listener.requested_profile = Some("writer".into());
        listener.oauth = Some(Arc::new(
            vulcan_core::LocalOAuthIssuer::from_config(vulcan_core::LocalOAuthIssuerConfig {
                public_url: "https://mcp.example.test/mcp".into(),
                client_id: "static-client".into(),
                client_secret: "static-secret".into(),
                signing_key: "test-signing-key".into(),
                subject: "https://identity.example.test/me".into(),
                dcr_enabled: false,
            })
            .unwrap(),
        ));
        listener.oauth_indieauth = Some(crate::mcp_oauth_browser::IndieAuthConfig {
            authorization_endpoint: "https://identity.example.test/authorize".into(),
            token_endpoint: "https://identity.example.test/token".into(),
            client_id: "https://mcp.example.test/".into(),
            redirect_uri: "https://mcp.example.test/oauth/indieauth/callback".into(),
            me: None,
        });
        let driver = McpHttpDriver {
            inner: &listener,
            hosted: None,
            core_factory: factory,
            indieauth_exchange: web_exchange,
        };
        let get = |path: &str, query: &str, cookie: Option<&str>| McpHttpRequest {
            peer: None,
            cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
            method: "GET".into(),
            path: path.into(),
            query: query.into(),
            headers: cookie.map_or_default(|cookie| {
                BTreeMap::from([("cookie".into(), format!("vulcan_web_session={cookie}"))])
            }),
            body: Vec::new(),
        };
        let header = |response: &McpHttpResponse, name: &str| {
            response
                .extra_headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map_or_else(|| panic!("no {name} header"), |(_, value)| value.clone())
        };
        let body = |response: &McpHttpResponse| -> Value {
            serde_json::from_slice(&response.body).unwrap()
        };

        // The old hub page now leads into the web app's hub.
        let page = crate::hub_web::handle_hub_web(&driver, &get("/mcp/hub", "", None), "");
        assert_eq!(page.status, 302);
        assert_eq!(header(&page, "Location"), "/mcp/app/");
        let page =
            crate::hub_web::handle_hub_web(&driver, &get("/mcp/hub", "vault=my vault", None), "");
        assert_eq!(header(&page, "Location"), "/mcp/app/my%20vault/hub/inbox");

        let me =
            crate::hub_web::handle_hub_web(&driver, &get("/mcp/hub/api/me", "", None), "/api/me");
        assert_eq!(body(&me)["signed_in"], false);
        assert_eq!(body(&me)["sign_in"], true);

        let sign_in_to = |code: &str, query: &str| {
            let login = crate::hub_web::handle_hub_web(
                &driver,
                &get("/mcp/hub/login", query, None),
                "/login",
            );
            assert_eq!(login.status, 302);
            let location = url::Url::parse(&header(&login, "Location")).unwrap();
            let state = location
                .query_pairs()
                .find(|(key, _)| key == "state")
                .unwrap()
                .1
                .into_owned();
            let mut callback = get(
                "/oauth/indieauth/callback",
                &format!("state={state}&code={code}"),
                None,
            );
            callback
                .headers
                .insert("cookie".into(), sign_in_binder(&login));
            driver.oauth(&callback, McpHttpRoute::LocalOAuthIndieAuthCallback)
        };
        // A callback link opened in another browser (login CSRF) signs no
        // one in: it lacks, or has another, sign-in cookie.
        for binder in [None, Some("vulcan_sign_in=forged")] {
            let login =
                crate::hub_web::handle_hub_web(&driver, &get("/mcp/hub/login", "", None), "/login");
            let location = url::Url::parse(&header(&login, "Location")).unwrap();
            let state = location
                .query_pairs()
                .find(|(key, _)| key == "state")
                .unwrap()
                .1
                .into_owned();
            let mut callback = get(
                "/oauth/indieauth/callback",
                &format!("state={state}&code=ok"),
                None,
            );
            if let Some(binder) = binder {
                callback.headers.insert("cookie".into(), binder.into());
            }
            let refused = driver.oauth(&callback, McpHttpRoute::LocalOAuthIndieAuthCallback);
            assert_eq!(refused.status, 400, "{binder:?}");
            assert!(!refused
                .extra_headers
                .iter()
                .any(|(_, value)| value.starts_with("vulcan_web_session=")
                    && !value.contains("Max-Age=0")));
        }
        let sign_in = |code: &str| sign_in_to(code, "");
        // Signing in from the web app lands back in it.
        let from_app = sign_in_to("ok", "to=app");
        assert_eq!(header(&from_app, "Location"), "/mcp/app/");
        assert!(header(&from_app, "Set-Cookie").contains("Path=/mcp;"));
        // Someone the listener does not admit gets no session.
        assert_eq!(sign_in("stranger").status, 403);
        let callback = sign_in("ok");
        assert_eq!(callback.status, 302);
        assert_eq!(header(&callback, "Location"), "/mcp/hub");
        let cookie = header(&callback, "Set-Cookie");
        assert!(
            cookie.contains("HttpOnly") && cookie.contains("Secure"),
            "{cookie}"
        );
        let token = cookie
            .strip_prefix("vulcan_web_session=")
            .and_then(|rest| rest.split(';').next())
            .unwrap()
            .to_string();

        let me = crate::hub_web::handle_hub_web(
            &driver,
            &get("/mcp/hub/api/me", "", Some(&token)),
            "/api/me",
        );
        assert_eq!(body(&me)["human"], "eric");
        assert_eq!(body(&me)["operator"], true);
        assert!(body(&me)["grant"].as_str().unwrap().starts_with("web@"));

        let post = |origin: Option<&str>| {
            let mut request = get("/mcp/hub/api/post", "", Some(&token));
            request.method = "POST".into();
            request
                .headers
                .insert("content-type".into(), "application/json".into());
            if let Some(origin) = origin {
                request.headers.insert("origin".into(), origin.into());
            }
            request.body =
                br#"{"to":"topic:general","title":"Hello","body":"From the web."}"#.to_vec();
            crate::hub_web::handle_hub_web(&driver, &request, "/api/post")
        };
        assert_eq!(post(Some("https://evil.example.test")).status, 403);
        let posted = post(Some("https://mcp.example.test"));
        assert_eq!(posted.status, 200, "{}", body(&posted));
        assert_eq!(body(&posted)["post"]["sender"]["human"], "eric");

        // "Make task" writes a task note under the person's profile and
        // points the thread at it.
        let thread = body(&posted)["thread"]["id"].as_str().unwrap().to_string();
        let make_task = || {
            let mut request = get(
                &format!("/mcp/hub/api/threads/{thread}/make-task"),
                "",
                Some(&token),
            );
            request.method = "POST".into();
            request
                .headers
                .insert("content-type".into(), "application/json".into());
            request
                .headers
                .insert("origin".into(), "https://mcp.example.test".into());
            request.body = b"{}".to_vec();
            crate::hub_web::handle_hub_web(
                &driver,
                &request,
                &format!("/api/threads/{thread}/make-task"),
            )
        };
        let made = make_task();
        assert_eq!(made.status, 200, "{}", body(&made));
        assert_eq!(body(&made)["task"]["title"], "Hello");
        assert_eq!(body(&made)["thread"]["task"]["state"], "linked");
        assert!(temporary
            .path()
            .join(body(&made)["task"]["path"].as_str().unwrap())
            .exists());
        assert_eq!(make_task().status, 409, "a thread has one task");

        // Operators read the request log and grants.
        let grants = crate::hub_web::handle_hub_web(
            &driver,
            &get("/mcp/hub/api/grants", "", Some(&token)),
            "/api/grants",
        );
        assert_eq!(grants.status, 200);

        // Sign-out ends the session.
        let mut logout = get("/mcp/hub/logout", "", Some(&token));
        logout.method = "POST".into();
        assert_eq!(
            crate::hub_web::handle_hub_web(&driver, &logout, "/logout").status,
            200
        );
        let me = crate::hub_web::handle_hub_web(
            &driver,
            &get("/mcp/hub/api/me", "", Some(&token)),
            "/api/me",
        );
        assert_eq!(body(&me)["signed_in"], false);
    }
}
