//! `GET <endpoint>/app/collab?vault=&path=[&epoch=]`: the web app's
//! co-editing WebSocket (`docs/design/web-coediting.md` §5, §8.1, §10).
//!
//! The synchronous handler authorizes the upgrade (the web session or a
//! bearer token, as `/app/api`; the `Origin`, whenever present, must be the
//! listener's own in every auth mode), joins the caller to the note through
//! `vulcan_app::collab::service::CollabService`, and answers a refusal as ordinary JSON before any
//! upgrade. A joined connection becomes one socket task with a bounded
//! outgoing queue; the document itself runs on its actor thread in
//! `vulcan_app::collab::service`, never on the listener's runtime.

use crate::hub_web::json_error;
use crate::mcp_execution::McpRequestCore;
use crate::mcp_http_codec::{McpHttpRequest, McpHttpResponse};
use crate::mcp_http_driver::McpHttpDriver;
use crate::mcp_transport::{McpHttpConnection, UpgradeSlot};
use crate::web_app_api::{reader, web_vaults, Reader};
use axum::extract::ws::{CloseFrame, Message, WebSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, Notify};
use vulcan_app::collab::host::Principal;
use vulcan_app::collab::protocol::CloseReason;
use vulcan_app::collab::service::{Connection, Delivery, JoinRefusal, JoinRequest, Joined, Sink};
use vulcan_app::collab::CollabSettings;

/// Frames queued for one socket before it counts as a slow consumer.
const QUEUE_FRAMES: usize = 256;
/// Bytes queued for one socket before it counts as a slow consumer.
const QUEUE_BYTES: usize = 8 << 20;
/// How long a socket waits before handing a frame to a busy document again.
const BUSY_RETRY: Duration = Duration::from_millis(10);

enum Out {
    Frame(Vec<u8>),
    Close(CloseReason),
}

/// One socket's outgoing queue, as the document's actor sees it.
struct SocketSink {
    queue: mpsc::Sender<Out>,
    queued: Arc<AtomicUsize>,
    /// Set when the queue overflowed: the socket ends at once.
    abort: Arc<AtomicBool>,
    wake: Arc<Notify>,
}

impl Sink for SocketSink {
    fn send(&self, frame: Vec<u8>) -> bool {
        let size = frame.len();
        if self.queued.fetch_add(size, Ordering::SeqCst) + size > QUEUE_BYTES {
            self.queued.fetch_sub(size, Ordering::SeqCst);
            return false;
        }
        if self.queue.try_send(Out::Frame(frame)).is_err() {
            self.queued.fetch_sub(size, Ordering::SeqCst);
            return false;
        }
        true
    }

    fn close(&self, reason: CloseReason) {
        if self.queue.try_send(Out::Close(reason)).is_err() {
            self.abort.store(true, Ordering::SeqCst);
            self.wake.notify_one();
        }
    }
}

/// The socket task's end of the queue.
struct SocketQueue {
    queue: mpsc::Receiver<Out>,
    queued: Arc<AtomicUsize>,
    abort: Arc<AtomicBool>,
    wake: Arc<Notify>,
}

fn socket_queue() -> (SocketSink, SocketQueue) {
    let (sender, receiver) = mpsc::channel(QUEUE_FRAMES);
    let queued = Arc::new(AtomicUsize::new(0));
    let abort = Arc::new(AtomicBool::new(false));
    let wake = Arc::new(Notify::new());
    (
        SocketSink {
            queue: sender,
            queued: Arc::clone(&queued),
            abort: Arc::clone(&abort),
            wake: Arc::clone(&wake),
        },
        SocketQueue {
            queue: receiver,
            queued,
            abort,
            wake,
        },
    )
}

/// Serves `<endpoint>/app/collab`.
pub fn handle_collab<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    stream: &mut McpHttpConnection,
) -> std::io::Result<()> {
    let joined = match authorize_and_join(context, request, stream.upgradable()) {
        Ok(joined) => joined,
        Err(response) => return stream.respond(response),
    };
    let (queue, joined) = joined;
    let max_message = CollabSettings::default().max_message_bytes;
    stream.upgrade(
        max_message,
        Box::new(move |socket, slot| Box::pin(serve_socket(socket, slot, queue, joined))),
    )
}

/// Everything before the upgrade: the vault, the `Origin`, the caller, and
/// the join. A refusal is the JSON answer to send instead.
fn authorize_and_join<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    upgradable: bool,
) -> Result<(SocketQueue, Joined), McpHttpResponse> {
    if request.method != "GET" {
        return Err(json_error(405, "method_not_allowed", "method not allowed"));
    }
    let query = parse_query(&request.query);
    let vaults = web_vaults(context);
    let id = query
        .vault
        .as_deref()
        .unwrap_or(crate::web_app_api::SINGLE_VAULT_ID);
    let Some(vault) = vaults.iter().find(|vault| vault.id == id) else {
        return Err(json_error(
            404,
            "not_found",
            &format!("no vault `{id}` here"),
        ));
    };
    // A WebSocket has no CORS preflight: a page on any origin can open one,
    // and the looser loopback rule (any localhost port) would let any local
    // page edit through a tokenless listener (design §5.1, review B10).
    let own = crate::hub_web::own_origin(context, request);
    match request.headers.get("origin") {
        Some(origin) if own.as_deref() != Some(origin.to_ascii_lowercase().as_str()) => {
            return Err(json_error(
                403,
                "permission_denied",
                "co-editing is only open to this listener's own pages",
            ));
        }
        None if crate::hub_web::session_token(request).is_some() => {
            return Err(json_error(
                403,
                "permission_denied",
                "a signed-in co-editing connection must come from this listener's pages",
            ));
        }
        _ => {}
    }
    let principal = match reader(context, request, vault) {
        Ok(Some(Reader::Person { human, profile })) => Principal {
            key: format!("human:{human}"),
            name: human,
            profile,
            grant: None,
        },
        Ok(Some(Reader::Connection { profile, grant })) => Principal {
            key: format!("grant:{}", grant.0),
            name: grant.1.clone(),
            profile,
            grant: Some(grant.0),
        },
        Ok(Some(Reader::Stranger { subject })) => {
            return Err(json_error(
                403,
                "permission_denied",
                &format!(
                    "`{subject}` is not a person this vault declares ([hub.humans.<name>] me)"
                ),
            ))
        }
        Ok(None) => {
            return Err(json_error(
                401,
                "unauthorized",
                "sign in to edit this vault",
            ))
        }
        Err(response) => return Err(response),
    };
    let Some(path) = query.path.filter(|path| !path.is_empty()) else {
        return Err(json_error(400, "invalid_argument", "`path` is required"));
    };
    if !upgradable {
        // A plain request is the browser's way to learn why an upgrade was
        // refused: it gets the refusal a join would, else 426.
        let request = JoinRequest {
            paths: &vault.paths,
            path: &path,
            epoch: query.epoch.as_deref(),
            principal,
        };
        context.collab.probe(&request).map_err(refusal_response)?;
        return Err(json_error(
            426,
            "upgrade_required",
            "co-editing needs a WebSocket upgrade",
        ));
    }
    let (sink, queue) = socket_queue();
    let joined = context
        .collab
        .join(
            &JoinRequest {
                paths: &vault.paths,
                path: &path,
                epoch: query.epoch.as_deref(),
                principal,
            },
            Box::new(sink),
        )
        .map_err(refusal_response)?;
    Ok((queue, joined))
}

fn refusal_response(refusal: JoinRefusal) -> McpHttpResponse {
    match refusal {
        JoinRefusal::NotFound => json_error(404, "not_found", "no such note"),
        JoinRefusal::Busy { code, message } => {
            let mut response = json_error(503, code, &message);
            response
                .extra_headers
                .push(("Retry-After".to_string(), "5".to_string()));
            response
        }
        JoinRefusal::NotCoeditable(message) => json_error(409, "not_coeditable", &message),
        JoinRefusal::Failed(message) => json_error(500, "failed", &message),
    }
}

#[derive(Default)]
struct CollabQuery {
    vault: Option<String>,
    path: Option<String>,
    epoch: Option<String>,
}

fn parse_query(query: &str) -> CollabQuery {
    let mut parsed = CollabQuery::default();
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        let value = Some(value.into_owned());
        match key.as_ref() {
            "vault" => parsed.vault = value,
            "path" => parsed.path = value,
            "epoch" => parsed.epoch = value,
            _ => {}
        }
    }
    parsed
}

/// The close code a deliberate close carries; informative only, the
/// `closing` message before it says what the client should do.
fn close_frame(reason: CloseReason) -> CloseFrame {
    let (code, text) = match reason {
        CloseReason::Deleted => (4404, "deleted"),
        CloseReason::Orphaned => (4410, "orphaned"),
        CloseReason::Revoked => (4403, "revoked"),
        CloseReason::Shutdown => (1001, "shutdown"),
        CloseReason::Limit => (1009, "limit"),
        CloseReason::InvalidUpdate => (1007, "invalid_update"),
        CloseReason::Overloaded => (1013, "overloaded"),
        CloseReason::Timeout => (1000, "timeout"),
    };
    CloseFrame {
        code,
        reason: text.into(),
    }
}

/// One socket's life: frames from the document go out in order, frames from
/// the client go to the document (waiting while its queue is full), and the
/// socket ends when either side closes. Dropping the connection tells the
/// document.
async fn serve_socket(
    mut socket: WebSocket,
    slot: UpgradeSlot,
    mut queue: SocketQueue,
    joined: Joined,
) {
    let _slot = slot;
    let connection: Option<Connection> = match joined {
        Joined::Live { connection, .. } => Some(connection),
        Joined::Detached { hello } => {
            let _ = socket.send(Message::Binary(hello.into())).await;
            let _ = socket
                .send(Message::Close(Some(CloseFrame {
                    code: 1000,
                    reason: "no document".into(),
                })))
                .await;
            return;
        }
    };
    let Some(connection) = connection else {
        return;
    };
    loop {
        if queue.abort.load(Ordering::SeqCst) {
            let _ = socket
                .send(Message::Close(Some(close_frame(CloseReason::Overloaded))))
                .await;
            return;
        }
        tokio::select! {
            () = queue.wake.notified() => {}
            out = queue.queue.recv() => match out {
                Some(Out::Frame(frame)) => {
                    queue.queued.fetch_sub(frame.len(), Ordering::SeqCst);
                    if socket.send(Message::Binary(frame.into())).await.is_err() {
                        return;
                    }
                }
                Some(Out::Close(reason)) => {
                    let _ = socket.send(Message::Close(Some(close_frame(reason)))).await;
                    return;
                }
                None => return,
            },
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Binary(bytes))) => {
                    let mut bytes = bytes.to_vec();
                    loop {
                        match connection.frame(bytes) {
                            Delivery::Sent => break,
                            Delivery::Gone => return,
                            Delivery::Full(again) => {
                                // Hold the client back: its frames wait
                                // in the socket until the document catches
                                // up.
                                tokio::time::sleep(BUSY_RETRY).await;
                                bytes = again;
                            }
                        }
                    }
                }
                Some(Ok(Message::Text(_))) => {
                    let _ = socket
                        .send(Message::Close(Some(close_frame(CloseReason::InvalidUpdate))))
                        .await;
                    return;
                }
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                Some(Ok(_)) => {}
            },
        }
    }
}

#[cfg(test)]
#[path = "collab_ws_tests.rs"]
mod tests;
