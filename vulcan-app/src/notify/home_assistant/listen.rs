//! The return path of button presses (design §5.2): a websocket
//! connection to Home Assistant's API, authenticated with the admin token
//! and subscribed to `mobile_app_notification_action`, which the companion
//! app raises with the pressed button's `action` (a token), any typed
//! `reply_text`, and the pressing app's owner as `context.user_id`.
//!
//! [`listen`] holds one connection until it is told to stop or the
//! connection fails; the caller reconnects. Nothing is set up in Home
//! Assistant and the sender needs no inbound route from it.

use super::HomeAssistantChannelConfig;
use crate::notify::DeliveryError;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tungstenite::{Message, WebSocket};

/// How long a read waits before the loop looks at `stop` and pings.
const READ_TICK: Duration = Duration::from_secs(1);
/// A ping goes out after this much silence.
const PING_AFTER: Duration = Duration::from_secs(30);
/// A ping unanswered this long ends the connection.
const PONG_WITHIN: Duration = Duration::from_secs(20);
/// The event the companion apps raise for a press.
pub const ACTION_EVENT: &str = "mobile_app_notification_action";

/// One press of a notification button.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionPress {
    /// The button's `action`: a token for Vulcan's buttons, anything for
    /// other notifications.
    pub action: String,
    /// What was typed, for a text-input button.
    pub reply_text: Option<String>,
    /// The HA user whose app raised the event; absent when an automation
    /// or a client without a user fired it.
    pub user_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListenEvent {
    /// Authenticated and subscribed: presses are heard from now on.
    Connected,
    Press(ActionPress),
}

/// Connects, authenticates, subscribes, and calls `on_event` for each
/// press until `stop` returns true (`Ok`) or the connection fails or
/// closes (`Err`). A refused token or a token that may not subscribe (not
/// an admin's) is a configuration error; everything else is retryable.
pub fn listen(
    config: &HomeAssistantChannelConfig,
    stop: &dyn Fn() -> bool,
    on_event: &mut dyn FnMut(ListenEvent),
) -> Result<(), DeliveryError> {
    config.validate().map_err(DeliveryError::Configuration)?;
    let token = config.token()?;
    let timeout = Duration::from_secs(config.timeout_seconds.clamp(1, 300));
    let mut socket = connect(&config.websocket_url(), timeout)?;
    let mut next_id = 1_u64;
    expect_type(&mut socket, "auth_required")?;
    send(
        &mut socket,
        &json!({ "type": "auth", "access_token": token }),
    )?;
    let answer = read_json(&mut socket)?;
    match answer["type"].as_str() {
        Some("auth_ok") => {}
        Some("auth_invalid") => {
            return Err(DeliveryError::Configuration(format!(
                "Home Assistant refused the token: {}",
                answer["message"].as_str().unwrap_or("auth_invalid")
            )))
        }
        _ => return Err(unexpected(&answer)),
    }
    let subscription = next_id;
    next_id += 1;
    send(
        &mut socket,
        &json!({ "id": subscription, "type": "subscribe_events", "event_type": ACTION_EVENT }),
    )?;
    loop {
        let answer = read_json(&mut socket)?;
        if answer["type"] == "result" && answer["id"] == subscription {
            if answer["success"] == true {
                break;
            }
            return Err(DeliveryError::Configuration(format!(
                "Home Assistant refused the subscription to {ACTION_EVENT} (the token must be an \
                 admin's): {}",
                answer["error"]["message"]
                    .as_str()
                    .unwrap_or("unauthorized")
            )));
        }
    }
    set_read_timeout(&socket, Some(READ_TICK))?;
    on_event(ListenEvent::Connected);
    let mut last_heard = Instant::now();
    let mut ping: Option<(u64, Instant)> = None;
    loop {
        if stop() {
            let _ = socket.close(None);
            let _ = socket.flush();
            return Ok(());
        }
        match socket.read() {
            Ok(Message::Text(text)) => {
                last_heard = Instant::now();
                let message: Value = serde_json::from_str(text.as_str()).unwrap_or(Value::Null);
                match message["type"].as_str() {
                    Some("event") if message["id"] == subscription => {
                        if let Some(press) = press_of(&message["event"]) {
                            on_event(ListenEvent::Press(press));
                        }
                    }
                    Some("pong") if ping.is_some_and(|(id, _)| message["id"] == id) => {
                        ping = None;
                    }
                    _ => {}
                }
            }
            Ok(Message::Close(_)) => {
                return Err(DeliveryError::Retryable(
                    "Home Assistant closed the websocket".to_string(),
                ))
            }
            Ok(_) => last_heard = Instant::now(),
            Err(tungstenite::Error::Io(error)) if is_timeout(&error) => {}
            Err(error) => {
                return Err(DeliveryError::Retryable(format!(
                    "Home Assistant websocket: {error}"
                )))
            }
        }
        match ping {
            Some((_, sent)) if sent.elapsed() > PONG_WITHIN => {
                return Err(DeliveryError::Retryable(
                    "Home Assistant stopped answering pings".to_string(),
                ));
            }
            None if last_heard.elapsed() > PING_AFTER => {
                send(&mut socket, &json!({ "id": next_id, "type": "ping" }))?;
                ping = Some((next_id, Instant::now()));
                next_id += 1;
            }
            _ => {}
        }
    }
}

/// The press in a `mobile_app_notification_action` event.
fn press_of(event: &Value) -> Option<ActionPress> {
    if event["event_type"] != ACTION_EVENT {
        return None;
    }
    let text = |value: &Value| {
        value
            .as_str()
            .map(str::to_string)
            .filter(|text| !text.is_empty())
    };
    Some(ActionPress {
        action: text(&event["data"]["action"])?,
        reply_text: text(&event["data"]["reply_text"]),
        user_id: text(&event["context"]["user_id"]),
    })
}

/// A TCP or TLS stream under the websocket.
enum Stream {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Stream {
    fn tcp(&self) -> &TcpStream {
        match self {
            Self::Plain(stream) => stream,
            Self::Tls(stream) => stream.get_ref(),
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        retry_interrupted(|| match self {
            Self::Plain(stream) => stream.read(buffer),
            Self::Tls(stream) => stream.read(buffer),
        })
    }
}

impl Write for Stream {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        retry_interrupted(|| match self {
            Self::Plain(stream) => stream.write(buffer),
            Self::Tls(stream) => stream.write(buffer),
        })
    }

    fn flush(&mut self) -> std::io::Result<()> {
        retry_interrupted(|| match self {
            Self::Plain(stream) => stream.flush(),
            Self::Tls(stream) => stream.flush(),
        })
    }
}

/// Runs `operation` again while it fails with `Interrupted`. A signal such as
/// the SIGCHLD vulcan-sync's child waits install interrupts a blocking socket
/// call with a timeout set (signal(7)), and tungstenite doesn't retry, so an
/// EINTR would otherwise drop the connection.
fn retry_interrupted<T>(mut operation: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    loop {
        match operation() {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

fn connect(url: &str, timeout: Duration) -> Result<WebSocket<Stream>, DeliveryError> {
    let parsed = url::Url::parse(url)
        .map_err(|error| DeliveryError::Configuration(format!("`{url}`: {error}")))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| DeliveryError::Configuration(format!("`{url}` has no host")))?
        .trim_matches(|ch| ch == '[' || ch == ']')
        .to_string();
    let secure = parsed.scheme() == "wss";
    let port = parsed
        .port_or_known_default()
        .unwrap_or(if secure { 443 } else { 80 });
    let unreachable =
        |error: &dyn std::fmt::Display| DeliveryError::Retryable(format!("{host}:{port}: {error}"));
    let address = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|error| unreachable(&error))?
        .next()
        .ok_or_else(|| unreachable(&"no address"))?;
    let tcp = TcpStream::connect_timeout(&address, timeout).map_err(|error| unreachable(&error))?;
    tcp.set_read_timeout(Some(timeout))
        .and_then(|()| tcp.set_write_timeout(Some(timeout)))
        .map_err(|error| unreachable(&error))?;
    let stream = if secure {
        let name = rustls::pki_types::ServerName::try_from(host.clone())
            .map_err(|error| DeliveryError::Configuration(format!("`{host}`: {error}")))?;
        let connection = rustls::ClientConnection::new(Arc::new(tls_config()?), name)
            .map_err(|error| DeliveryError::Configuration(format!("TLS setup: {error}")))?;
        Stream::Tls(Box::new(rustls::StreamOwned::new(connection, tcp)))
    } else {
        Stream::Plain(tcp)
    };
    tungstenite::client(url, stream)
        .map(|(socket, _)| socket)
        .map_err(|error| {
            DeliveryError::Retryable(format!("websocket handshake with {url}: {error}"))
        })
}

/// The client TLS configuration: *ring* and the bundled web PKI roots.
///
/// rustls 0.23.48 deprecated its built-in *ring* provider (no post-quantum key
/// exchange) and 0.23.49 the process-default builders, steering to aws-lc-rs;
/// 0.24 moves *ring* into the `rustls-ring` crate. reqwest and lettre use
/// *ring* here as well, so this keeps it until the rustls 0.24 upgrade.
fn tls_config() -> Result<rustls::ClientConfig, DeliveryError> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    Ok(
        rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .map_err(|error| DeliveryError::Configuration(format!("TLS setup: {error}")))?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

fn set_read_timeout(
    socket: &WebSocket<Stream>,
    timeout: Option<Duration>,
) -> Result<(), DeliveryError> {
    socket
        .get_ref()
        .tcp()
        .set_read_timeout(timeout)
        .map_err(|error| DeliveryError::Retryable(format!("Home Assistant websocket: {error}")))
}

fn send(socket: &mut WebSocket<Stream>, value: &Value) -> Result<(), DeliveryError> {
    socket
        .send(Message::text(value.to_string()))
        .map_err(|error| DeliveryError::Retryable(format!("Home Assistant websocket: {error}")))
}

/// The next text message as JSON, during the handshake (whose reads wait
/// the configured timeout).
fn read_json(socket: &mut WebSocket<Stream>) -> Result<Value, DeliveryError> {
    loop {
        match socket.read() {
            Ok(Message::Text(text)) => {
                return serde_json::from_str(text.as_str()).map_err(|error| {
                    DeliveryError::Retryable(format!("Home Assistant sent bad JSON: {error}"))
                })
            }
            Ok(Message::Close(_)) => {
                return Err(DeliveryError::Retryable(
                    "Home Assistant closed the websocket".to_string(),
                ))
            }
            Ok(_) => {}
            Err(error) => {
                return Err(DeliveryError::Retryable(format!(
                    "Home Assistant websocket: {error}"
                )))
            }
        }
    }
}

fn expect_type(socket: &mut WebSocket<Stream>, kind: &str) -> Result<(), DeliveryError> {
    let message = read_json(socket)?;
    if message["type"] == kind {
        Ok(())
    } else {
        Err(unexpected(&message))
    }
}

fn unexpected(message: &Value) -> DeliveryError {
    DeliveryError::Retryable(format!(
        "Home Assistant sent an unexpected message: {}",
        message["type"].as_str().unwrap_or("?")
    ))
}

fn is_timeout(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use vulcan_test_support::home_assistant::HomeAssistantStandIn;

    fn config(url: &str, token_env: &str) -> HomeAssistantChannelConfig {
        HomeAssistantChannelConfig {
            url: url.to_string(),
            token_env: token_env.to_string(),
            timeout_seconds: 5,
            allow_permission: false,
        }
    }

    #[test]
    fn tls_config_offers_tls13_cipher_suites() {
        let tls = tls_config().unwrap();
        assert!(tls
            .crypto_provider()
            .cipher_suites
            .iter()
            .any(|suite| suite.version() == &rustls::version::TLS13));
    }

    #[test]
    fn presses_arrive_until_stopped_and_a_drop_ends_the_connection() {
        let token = ulid::Ulid::new().to_string();
        let ha = HomeAssistantStandIn::start(&token, &[]);
        std::env::set_var("VULCAN_TEST_HA_TOKEN_LISTEN", &token);
        let config = config(&ha.url(), "VULCAN_TEST_HA_TOKEN_LISTEN");
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, events) = mpsc::channel();
        let listener = {
            let (config, stop) = (config.clone(), Arc::clone(&stop));
            std::thread::spawn(move || {
                listen(&config, &|| stop.load(Ordering::SeqCst), &mut |event| {
                    let _ = sender.send(event);
                })
            })
        };
        let wait = vulcan_test_support::patient(Duration::from_secs(5));
        assert_eq!(events.recv_timeout(wait), Ok(ListenEvent::Connected));
        assert!(ha.wait_for_subscriber());
        ha.press("01abc", Some("tomorrow 9:00"), Some("user-1"));
        ha.press("ALARM", None, None);
        assert_eq!(
            events.recv_timeout(wait),
            Ok(ListenEvent::Press(ActionPress {
                action: "01abc".to_string(),
                reply_text: Some("tomorrow 9:00".to_string()),
                user_id: Some("user-1".to_string()),
            }))
        );
        assert_eq!(
            events.recv_timeout(wait),
            Ok(ListenEvent::Press(ActionPress {
                action: "ALARM".to_string(),
                reply_text: None,
                user_id: None,
            }))
        );
        stop.store(true, Ordering::SeqCst);
        assert_eq!(listener.join().expect("listener"), Ok(()));

        // The first connection is gone before the second starts.
        while ha.subscribers() > 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
        stop.store(false, Ordering::SeqCst);
        let listener = {
            let (config, stop) = (config.clone(), Arc::clone(&stop));
            std::thread::spawn(move || {
                listen(&config, &|| stop.load(Ordering::SeqCst), &mut |_| {})
            })
        };
        assert!(ha.wait_for_subscriber());
        ha.drop_websockets(false);
        let error = listener.join().expect("listener").expect_err("dropped");
        assert!(error.is_retryable(), "{error}");
    }

    #[test]
    fn a_refused_token_is_a_configuration_error() {
        let ha = HomeAssistantStandIn::start(&ulid::Ulid::new().to_string(), &[]);
        std::env::set_var(
            "VULCAN_TEST_HA_TOKEN_REFUSED",
            ulid::Ulid::new().to_string(),
        );
        let error = listen(
            &config(&ha.url(), "VULCAN_TEST_HA_TOKEN_REFUSED"),
            &|| false,
            &mut |_| {},
        )
        .expect_err("refused");
        assert!(!error.is_retryable(), "{error}");
        ha.drop_websockets(true);
        std::env::set_var("VULCAN_TEST_HA_TOKEN_REFUSED_WS", "x");
        let error = listen(
            &config(&ha.url(), "VULCAN_TEST_HA_TOKEN_REFUSED_WS"),
            &|| false,
            &mut |_| {},
        )
        .expect_err("unavailable");
        assert!(error.is_retryable(), "{error}");
    }

    #[test]
    fn only_action_events_with_an_action_are_presses() {
        assert_eq!(
            press_of(&json!({ "event_type": "state_changed", "data": { "action": "x" } })),
            None
        );
        assert_eq!(
            press_of(&json!({ "event_type": ACTION_EVENT, "data": {} })),
            None
        );
    }

    /// A stream whose every other call fails with `Interrupted`, as a socket
    /// does when a signal arrives during a blocking call.
    struct Interrupting {
        interrupt: bool,
        data: std::io::Cursor<Vec<u8>>,
        written: Vec<u8>,
    }

    impl Interrupting {
        fn tick(&mut self) -> std::io::Result<()> {
            self.interrupt = !self.interrupt;
            if self.interrupt {
                Err(std::io::ErrorKind::Interrupted.into())
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn interrupted_reads_and_writes_are_retried() {
        let mut stream = Interrupting {
            interrupt: false,
            data: std::io::Cursor::new(b"press".to_vec()),
            written: Vec::new(),
        };
        let mut buffer = [0_u8; 5];
        let read = retry_interrupted(|| {
            stream.tick()?;
            stream.data.read(&mut buffer)
        })
        .unwrap();
        assert_eq!(&buffer[..read], b"press");
        let written = retry_interrupted(|| {
            stream.tick()?;
            stream.written.write(b"ack")
        })
        .unwrap();
        assert_eq!((written, stream.written.as_slice()), (3, &b"ack"[..]));
        let error =
            retry_interrupted::<()>(|| Err(std::io::ErrorKind::WouldBlock.into())).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    }
}
