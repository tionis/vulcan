//! A local Home Assistant stand-in for notification tests: the REST calls
//! Vulcan makes (`GET /api/`, `GET /api/services`,
//! `POST /api/services/notify/<service>`) and the websocket API's
//! authentication, `subscribe_events` and pings, on a loopback port. Tests
//! read the calls it received and fire `mobile_app_notification_action`
//! events as presses. No real Home Assistant is ever contacted.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Cursor, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// One `notify.<service>` call the stand-in received.
#[derive(Debug, Clone, PartialEq)]
pub struct CapturedCall {
    pub service: String,
    pub body: Value,
}

#[derive(Default)]
struct State {
    calls: Vec<CapturedCall>,
    /// Answer every `notify` call with this status instead.
    status: Option<u16>,
    /// Events waiting for each websocket connection, by connection.
    queues: Vec<(u64, Vec<Value>)>,
    /// Connections that completed `subscribe_events`.
    subscribed: Vec<u64>,
}

#[derive(Clone)]
pub struct HomeAssistantStandIn {
    pub port: u16,
    token: String,
    services: Vec<String>,
    state: Arc<Mutex<State>>,
    /// Bumped to close every websocket connection.
    generation: Arc<AtomicU64>,
    refuse_websocket: Arc<AtomicBool>,
}

impl HomeAssistantStandIn {
    /// Starts a stand-in that accepts `token` and knows the notify
    /// `services`; an unknown service gets `400`, a wrong token `401`.
    #[must_use]
    pub fn start(token: &str, services: &[&str]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind home assistant stand-in");
        let port = listener.local_addr().expect("address").port();
        let stand_in = Self {
            port,
            token: token.to_string(),
            services: services.iter().map(ToString::to_string).collect(),
            state: Arc::new(Mutex::new(State::default())),
            generation: Arc::new(AtomicU64::new(0)),
            refuse_websocket: Arc::new(AtomicBool::new(false)),
        };
        let shared = stand_in.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let stand_in = shared.clone();
                thread::spawn(move || {
                    let _ = stand_in.serve(stream);
                });
            }
        });
        stand_in
    }

    /// The base URL to configure.
    #[must_use]
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Every `notify` call so far.
    #[must_use]
    pub fn calls(&self) -> Vec<CapturedCall> {
        self.state.lock().expect("state").calls.clone()
    }

    /// Answer `notify` calls with `status` (such as 500 or 429), or
    /// normally again with `None`.
    pub fn set_status(&self, status: Option<u16>) {
        self.state.lock().expect("state").status = status;
    }

    /// Closes every websocket connection, and with `refuse` refuses new
    /// ones until called again with `false`.
    pub fn drop_websockets(&self, refuse: bool) {
        self.refuse_websocket.store(refuse, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    /// How many websocket connections are subscribed to events.
    #[must_use]
    pub fn subscribers(&self) -> usize {
        self.state.lock().expect("state").subscribed.len()
    }

    /// Waits up to five seconds for a subscriber.
    #[must_use]
    pub fn wait_for_subscriber(&self) -> bool {
        (0..500).any(|_| {
            if self.subscribers() > 0 {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
            false
        })
    }

    /// Fires a `mobile_app_notification_action` event, as the companion
    /// app does for a press by HA user `user_id`.
    pub fn press(&self, action: &str, reply_text: Option<&str>, user_id: Option<&str>) {
        let mut data = json!({ "action": action });
        if let Some(text) = reply_text {
            data["reply_text"] = json!(text);
        }
        let event = json!({
            "event_type": "mobile_app_notification_action",
            "data": data,
            "origin": "REMOTE",
            "time_fired": "2026-12-30T12:00:00+00:00",
            "context": { "id": "ctx", "parent_id": null, "user_id": user_id },
        });
        let mut state = self.state.lock().expect("state");
        let subscribed = state.subscribed.clone();
        for (connection, queue) in &mut state.queues {
            if subscribed.contains(connection) {
                queue.push(event.clone());
            }
        }
    }

    fn serve(&self, stream: TcpStream) -> std::io::Result<()> {
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut head = Vec::new();
        let mut content_length = 0;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line)? == 0 {
                return Ok(());
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    content_length = value.trim().parse().unwrap_or(0);
                }
            }
            head.extend_from_slice(line.as_bytes());
            if line == "\r\n" {
                break;
            }
        }
        let head_text = String::from_utf8_lossy(&head).to_string();
        let mut request_line = head_text.lines().next().unwrap_or_default().split(' ');
        let method = request_line.next().unwrap_or_default().to_string();
        let path = request_line.next().unwrap_or_default().to_string();
        if path == "/api/websocket" {
            if self.refuse_websocket.load(Ordering::SeqCst) {
                return respond(stream, 503, &json!({ "message": "unavailable" }));
            }
            let replay = Replay {
                prefix: Cursor::new(head),
                inner: stream,
            };
            return self.websocket(replay);
        }
        let mut body = vec![0; content_length];
        reader.read_exact(&mut body)?;
        let authorized = head_text.lines().any(|line| {
            line.split_once(':').is_some_and(|(name, value)| {
                name.eq_ignore_ascii_case("authorization")
                    && value.trim() == format!("Bearer {}", self.token)
            })
        });
        if !authorized {
            return respond(stream, 401, &json!({ "message": "Unauthorized" }));
        }
        match (method.as_str(), path.as_str()) {
            ("GET", "/api/") => respond(stream, 200, &json!({ "message": "API running." })),
            ("GET", "/api/services") => {
                let services = self
                    .services
                    .iter()
                    .map(|service| (service.clone(), json!({ "name": service })))
                    .collect::<serde_json::Map<_, _>>();
                respond(
                    stream,
                    200,
                    &json!([
                        { "domain": "light", "services": { "turn_on": {} } },
                        { "domain": "notify", "services": services },
                    ]),
                )
            }
            ("POST", path) if path.starts_with("/api/services/notify/") => {
                let service = path.trim_start_matches("/api/services/notify/").to_string();
                let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let mut state = self.state.lock().expect("state");
                if let Some(status) = state.status {
                    drop(state);
                    return respond(stream, status, &json!({ "message": "stand-in failure" }));
                }
                if !self.services.contains(&service) {
                    drop(state);
                    return respond(
                        stream,
                        400,
                        &json!({ "message": format!("Service notify.{service} not found.") }),
                    );
                }
                state.calls.push(CapturedCall { service, body });
                drop(state);
                respond(stream, 200, &json!([]))
            }
            _ => respond(stream, 404, &json!({ "message": "Not found" })),
        }
    }

    fn websocket(&self, stream: Replay) -> std::io::Result<()> {
        let mut socket = tungstenite::accept(stream).map_err(std::io::Error::other)?;
        let generation = self.generation.load(Ordering::SeqCst);
        let connection = {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            NEXT.fetch_add(1, Ordering::SeqCst)
        };
        self.state
            .lock()
            .expect("state")
            .queues
            .push((connection, Vec::new()));
        let result = self.converse(&mut socket, connection, generation);
        let mut state = self.state.lock().expect("state");
        state.queues.retain(|(id, _)| *id != connection);
        state.subscribed.retain(|id| *id != connection);
        drop(state);
        let _ = socket.close(None);
        result
    }

    fn converse(
        &self,
        socket: &mut tungstenite::WebSocket<Replay>,
        connection: u64,
        generation: u64,
    ) -> std::io::Result<()> {
        let send = |socket: &mut tungstenite::WebSocket<Replay>, value: Value| {
            socket
                .send(tungstenite::Message::text(value.to_string()))
                .map_err(std::io::Error::other)
        };
        send(
            socket,
            json!({ "type": "auth_required", "ha_version": "2026.12.0" }),
        )?;
        socket
            .get_ref()
            .inner
            .set_read_timeout(Some(Duration::from_millis(20)))?;
        let mut authenticated = false;
        loop {
            if self.generation.load(Ordering::SeqCst) != generation {
                return Ok(());
            }
            let events = {
                let mut state = self.state.lock().expect("state");
                state
                    .queues
                    .iter_mut()
                    .find(|(id, _)| *id == connection)
                    .map_or_else(Vec::new, |(_, queue)| std::mem::take(queue))
            };
            for event in events {
                send(socket, json!({ "id": 1, "type": "event", "event": event }))?;
            }
            let message = match socket.read() {
                Ok(message) => message,
                Err(tungstenite::Error::Io(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                Err(_) => return Ok(()),
            };
            let tungstenite::Message::Text(text) = message else {
                continue;
            };
            let request: Value = serde_json::from_str(text.as_str()).unwrap_or(Value::Null);
            match request["type"].as_str() {
                Some("auth") if request["access_token"] == self.token.as_str() => {
                    authenticated = true;
                    send(
                        socket,
                        json!({ "type": "auth_ok", "ha_version": "2026.12.0" }),
                    )?;
                }
                Some("auth") => {
                    send(
                        socket,
                        json!({ "type": "auth_invalid", "message": "Invalid access token" }),
                    )?;
                    return Ok(());
                }
                Some("subscribe_events") if authenticated => {
                    let id = request["id"].clone();
                    if request["event_type"] == "mobile_app_notification_action" {
                        self.state
                            .lock()
                            .expect("state")
                            .subscribed
                            .push(connection);
                    }
                    send(
                        socket,
                        json!({ "id": id, "type": "result", "success": true, "result": null }),
                    )?;
                }
                Some("ping") if authenticated => {
                    send(socket, json!({ "id": request["id"], "type": "pong" }))?;
                }
                _ => return Ok(()),
            }
        }
    }
}

fn respond(mut stream: TcpStream, status: u16, body: &Value) -> std::io::Result<()> {
    let body = body.to_string();
    write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}

/// A stream that first replays the request head already read.
struct Replay {
    prefix: Cursor<Vec<u8>>,
    inner: TcpStream,
}

impl Read for Replay {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let read = self.prefix.read(buffer)?;
        if read > 0 {
            return Ok(read);
        }
        self.inner.read(buffer)
    }
}

impl Write for Replay {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.inner.write(buffer)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}
