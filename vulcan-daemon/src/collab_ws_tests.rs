//! `<endpoint>/app/collab` through a real listener and WebSocket clients
//! (design §13, daemon tests): the upgrade and its refusals, `Origin` on a
//! tokenless loopback listener, a read-only profile, an edit reaching the
//! file through the note-write workflow, the connection limit, a profile
//! rule edited while connected, and shutdown.

use crate::mcp_http_driver::{handle_mcp_http_connection, McpHttpDriver};
use crate::mcp_http_host::{McpHttpHost, McpHttpProtocolConfig};
use crate::mcp_session::McpSessionRegistry;
use crate::mcp_transport::McpHttpListener;
use crate::shutdown::ShutdownSignal;
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tungstenite::client::IntoClientRequest;
use ulid::Ulid;
use vulcan_app::collab::protocol::{self, CloseReason, Incoming, Mode, VulcanMessage};
use vulcan_app::collab::service::CollabService;
use vulcan_app::collab::CollabSettings;
use vulcan_app::mcp_session_protocol::{McpProtocolCore, McpProtocolHost};
use vulcan_core::VaultPaths;
use yrs::{GetString, OffsetKind, Options, ReadTxn, Text, TextRef, Transact};

// The driver hands each factory its configuration by value.
#[allow(clippy::needless_pass_by_value)]
fn factory(config: McpHttpProtocolConfig) -> Result<McpProtocolCore, String> {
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

/// `editor` writes `Notes/`, `reader` reads it; `Private/` is hidden.
fn vault() -> (tempfile::TempDir, VaultPaths) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    for (path, content) in [
        ("Notes/Plan.md", "# Plan\n"),
        ("Private/Secret.md", "# Secret\n"),
    ] {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }
    std::fs::create_dir_all(root.join(".vulcan")).unwrap();
    std::fs::write(root.join(".vulcan/config.toml"), CONFIG).unwrap();
    let paths = VaultPaths::new(root);
    vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
    (temporary, paths)
}

const CONFIG: &str = "[permissions.profiles.editor]\n\
     read = { allow = [\"folder:Notes/**\"] }\n\
     write = { allow = [\"folder:Notes/**\"] }\n\n\
     [permissions.profiles.reader]\n\
     read = { allow = [\"folder:Notes/**\"] }\n";

struct Running {
    address: SocketAddr,
    stop: Arc<ShutdownSignal>,
    runner: Option<std::thread::JoinHandle<std::io::Result<()>>>,
}

impl Running {
    fn stop(&mut self) {
        self.stop.cancel();
        if let Some(runner) = self.runner.take() {
            runner.join().unwrap().unwrap();
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

/// A tokenless loopback listener's host at `address`, whose callers act
/// through `profile`.
fn host(
    paths: &VaultPaths,
    profile: &str,
    address: SocketAddr,
    collab: &Arc<CollabService>,
) -> McpHttpHost<McpProtocolCore> {
    McpHttpHost {
        paths: paths.clone(),
        renders: Arc::new(vulcan_app::routed::render::RetainedRenders::new(paths)),
        hub_web: Arc::default(),
        admin: crate::web_admin::AdminSource::default(),
        collab: Arc::clone(collab),
        requested_profile: Some(profile.into()),
        endpoint: "/mcp".into(),
        auth_token: None,
        bind_addr: address,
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

/// A tokenless loopback listener whose callers act through `profile`.
fn listen(paths: &VaultPaths, profile: &str, max_connections: usize) -> Running {
    let listener = McpHttpListener::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let address = listener.local_addr();
    let collab = Arc::new(CollabService::new("app", max_connections));
    let host = host(paths, profile, address, &collab);
    let stop = Arc::new(ShutdownSignal::new(false));
    let runner_stop = Arc::clone(&stop);
    let runner = std::thread::spawn(move || {
        listener.serve_draining(
            Some(&runner_stop),
            move |request, connection| {
                let _ = handle_mcp_http_connection(&driver(&host), request, connection);
            },
            Some(Box::new(move || {
                collab.drain(Instant::now() + Duration::from_secs(10));
            })),
        )
    });
    Running {
        address,
        stop,
        runner: Some(runner),
    }
}

/// A client socket whose reads and writes go on when a signal interrupts
/// them. Other tests in this process wait for Git with a timeout, which
/// installs a SIGCHLD handler, and a socket read with a timeout is not
/// restarted after a handler runs (signal(7)): the child's exit would
/// otherwise fail a tab's handshake or end its connection.
struct Socket(TcpStream);

impl std::io::Read for Socket {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        loop {
            match self.0.read(buffer) {
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                result => return result,
            }
        }
    }
}

impl std::io::Write for Socket {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        loop {
            match self.0.write(buffer) {
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                result => return result,
            }
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

/// A browser tab speaking Vulcan's provider protocol over a real socket.
struct Tab {
    socket: tungstenite::WebSocket<Socket>,
    doc: yrs::Doc,
    text: TextRef,
    mode: Option<Mode>,
    reason: Option<String>,
    path: Option<String>,
    ready: bool,
    closing: Option<(CloseReason, bool)>,
    closed: bool,
}

/// Opens `<endpoint>/app/collab?path=…`; an HTTP refusal comes back as its
/// status and body.
fn open(running: &Running, path: &str, origin: Option<&str>) -> Result<Tab, (u16, String)> {
    let address = running.address;
    let mut request = format!(
        "ws://{address}/mcp/app/collab?vault=default&path={}",
        url::form_urlencoded::byte_serialize(path.as_bytes()).collect::<String>()
    )
    .into_client_request()
    .unwrap();
    if let Some(origin) = origin {
        request
            .headers_mut()
            .insert("Origin", origin.parse().unwrap());
    }
    let stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(vulcan_test_support::patient(Duration::from_secs(10))))
        .unwrap();
    let socket = match tungstenite::client::client(request, Socket(stream)) {
        Ok((socket, _)) => {
            socket
                .get_ref()
                .0
                .set_read_timeout(Some(Duration::from_millis(50)))
                .unwrap();
            socket
        }
        Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Http(response))) => {
            let body = response.body().as_ref().map_or_else(String::new, |body| {
                String::from_utf8_lossy(body).into_owned()
            });
            return Err((response.status().as_u16(), body));
        }
        Err(error) => panic!("the handshake failed: {error}"),
    };
    let mut options = Options::with_client_id(yrs::ClientID::new(4242));
    options.offset_kind = OffsetKind::Utf16;
    let doc = yrs::Doc::with_options(options);
    let text = doc.get_or_insert_text("content");
    let mut tab = Tab {
        socket,
        doc,
        text,
        mode: None,
        reason: None,
        path: None,
        ready: false,
        closing: None,
        closed: false,
    };
    tab.pump_until("the hello", |tab| tab.mode.is_some() || tab.closed);
    Ok(tab)
}

impl Tab {
    fn content(&self) -> String {
        self.text.get_string(&self.doc.transact())
    }

    fn send(&mut self, frame: Vec<u8>) {
        let _ = self.socket.send(tungstenite::Message::Binary(frame.into()));
    }

    /// Reads and answers frames for about `wait`.
    fn pump(&mut self, wait: Duration) {
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline && !self.closed {
            match self.socket.read() {
                Ok(tungstenite::Message::Binary(frame)) => self.receive(&frame),
                Ok(tungstenite::Message::Close(_)) => self.closed = true,
                Ok(_) => {}
                Err(tungstenite::Error::Io(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => self.closed = true,
            }
        }
    }

    fn pump_until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + vulcan_test_support::patient(Duration::from_secs(15));
        while !done(self) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            self.pump(Duration::from_millis(20));
        }
    }

    fn receive(&mut self, frame: &[u8]) {
        let reply = match protocol::decode(frame).unwrap() {
            Incoming::Vulcan(VulcanMessage::Hello {
                mode, reason, path, ..
            }) => {
                let first = self.mode.is_none();
                self.mode = Some(mode);
                self.reason = reason;
                self.path = Some(path);
                first.then(|| protocol::sync_step1(&self.doc.transact().state_vector()))
            }
            Incoming::SyncStep1(vector) => {
                self.ready = true;
                (self.mode == Some(Mode::Edit))
                    .then(|| protocol::sync_step2(&self.doc.transact().encode_diff_v1(&vector)))
            }
            Incoming::SyncStep2(update) | Incoming::Update(update) => {
                use yrs::updates::decoder::Decode;
                self.doc
                    .transact_mut()
                    .apply_update(yrs::Update::decode_v1(update).unwrap())
                    .unwrap();
                None
            }
            Incoming::Vulcan(VulcanMessage::Ping) => {
                Some(protocol::vulcan_frame(&VulcanMessage::Pong))
            }
            Incoming::Vulcan(VulcanMessage::Closing { reason, retry }) => {
                self.closing = Some((reason, retry));
                None
            }
            _ => None,
        };
        if let Some(reply) = reply {
            self.send(reply);
        }
    }

    /// Types at the end, once the provider's gate lets edits out.
    fn type_text(&mut self, text: &str) {
        self.pump_until("sync", |tab| tab.ready);
        let update = {
            let mut txn = self.doc.transact_mut();
            let end = self.text.len(&txn);
            self.text.insert(&mut txn, end, text);
            txn.encode_update_v1()
        };
        self.send(protocol::sync_update(&update));
    }
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + vulcan_test_support::patient(Duration::from_secs(15));
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn note(paths: &VaultPaths) -> String {
    std::fs::read_to_string(paths.vault_root().join("Notes/Plan.md")).unwrap()
}

#[test]
fn an_editor_upgrades_edits_and_the_file_follows_through_the_workflow() {
    let (_dir, paths) = vault();
    let mut running = listen(&paths, "editor", 16);
    let own = format!("http://{}", running.address);
    let mut alice = open(&running, "Notes/Plan.md", Some(&own)).unwrap();
    assert_eq!(alice.mode, Some(Mode::Edit));
    assert_eq!(alice.path.as_deref(), Some("Notes/Plan.md"));
    alice.pump_until("the document", |tab| tab.content() == "# Plan\n");
    alice.type_text("typed in the browser\n");
    wait_for("the flush", || {
        note(&paths) == "# Plan\ntyped in the browser\n"
    });

    // A write from elsewhere reaches the open editor.
    std::fs::write(
        paths.vault_root().join("Notes/Plan.md"),
        "# Plan\ntyped in the browser\nwritten on disk\n",
    )
    .unwrap();
    alice.pump_until("the outside write", |tab| {
        tab.content() == "# Plan\ntyped in the browser\nwritten on disk\n"
    });
    running.stop();
}

/// The answer to a plain (not upgrading) GET for `path`.
fn plain_get(running: &Running, path: &str) -> String {
    let mut client = TcpStream::connect(running.address).unwrap();
    std::io::Write::write_all(
        &mut client,
        format!(
            "GET /mcp/app/collab?path={path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            running.address
        )
        .as_bytes(),
    )
    .unwrap();
    let mut response = String::new();
    std::io::Read::read_to_string(&mut client, &mut response).unwrap();
    response
}

#[test]
fn refusals_are_plain_answers_before_any_upgrade() {
    let (_dir, paths) = vault();
    let running = listen(&paths, "editor", 16);
    for hidden in ["Private/Secret.md", "Notes/Missing.md"] {
        let (status, body) = open(&running, hidden, None).err().unwrap();
        assert_eq!(status, 404, "{hidden}: {body}");
    }
    // A page on another port of localhost may not edit through a tokenless
    // loopback listener; neither may any foreign origin.
    for origin in ["http://localhost:9", "https://evil.example"] {
        let (status, _) = open(&running, "Notes/Plan.md", Some(origin)).err().unwrap();
        assert_eq!(status, 403, "{origin}");
    }
    // A browser always sends `Origin`; a session cookie without one is
    // refused before the cookie is even looked at.
    let mut request = format!("ws://{}/mcp/app/collab?path=Notes/Plan.md", running.address)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("Cookie", "vulcan_web_session=whatever".parse().unwrap());
    match tungstenite::client::client(request, TcpStream::connect(running.address).unwrap()) {
        Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Http(response))) => {
            assert_eq!(response.status().as_u16(), 403);
        }
        other => panic!("expected a refusal, got {:?}", other.map(|_| ())),
    }
    // A plain GET is told to upgrade, or told the refusal a join would get:
    // a browser cannot read why an upgrade was refused (design §18, step 4).
    assert!(plain_get(&running, "Notes/Plan.md").starts_with("HTTP/1.1 426"));
    assert!(plain_get(&running, "Private/Secret.md").starts_with("HTTP/1.1 404"));
    std::fs::write(
        paths.vault_root().join("Notes/Plan.md"),
        "x".repeat(CollabSettings::default().max_note_bytes + 1),
    )
    .unwrap();
    let response = plain_get(&running, "Notes/Plan.md");
    assert!(response.starts_with("HTTP/1.1 409"), "{response}");
    assert!(response.contains("not_coeditable"), "{response}");
    // Other app routes do not upgrade.
    let request = format!("ws://{}/mcp/app/api/me", running.address)
        .into_client_request()
        .unwrap();
    let stream = TcpStream::connect(running.address).unwrap();
    assert!(tungstenite::client::client(request, stream).is_err());
}

#[test]
fn another_listener_process_sees_the_note_held_and_reads_only() {
    let (_dir, paths) = vault();
    let mut writer = listen(&paths, "editor", 16);
    let other = listen(&paths, "editor", 16);
    let reader = listen(&paths, "reader", 16);
    // With no document open, a reader gets none.
    let early = open(&reader, "Notes/Plan.md", None).unwrap();
    assert_eq!(early.reason.as_deref(), Some("not_open"));

    let mut alice = open(&writer, "Notes/Plan.md", None).unwrap();
    alice.pump_until("the document", |tab| tab.content() == "# Plan\n");
    // A second listener is another process for the note's claim: its
    // editor may only read, told who holds the note.
    let held = open(&other, "Notes/Plan.md", None).unwrap();
    assert_eq!(held.mode, Some(Mode::Read));
    assert_eq!(held.reason.as_deref(), Some("held"));
    assert!(held.closed || held.content().is_empty());
    writer.stop();
}

#[test]
fn a_reader_on_the_same_listener_sees_edits_and_cannot_write() {
    let (_dir, paths) = vault();
    // One listener; the reader comes in through a bearer-less loopback
    // connection whose profile the config narrows to `reader` meanwhile.
    let mut running = listen(&paths, "editor", 16);
    let mut alice = open(&running, "Notes/Plan.md", None).unwrap();
    alice.pump_until("the document", |tab| tab.content() == "# Plan\n");
    std::fs::write(
        paths.vault_root().join(".vulcan/config.toml"),
        CONFIG.replace(
            "write = { allow = [\"folder:Notes/**\"] }",
            "write = { allow = [\"folder:Elsewhere/**\"] }",
        ),
    )
    .unwrap();
    // The edited profile rule is noticed while connected (rechecks every
    // 5 s): the editor becomes a reader.
    alice.pump_until("the downgrade", |tab| tab.mode == Some(Mode::Read));
    let mut bob = open(&running, "Notes/Plan.md", None).unwrap();
    assert_eq!(bob.mode, Some(Mode::Read));
    bob.pump_until("the document", |tab| tab.content() == "# Plan\n");
    bob.type_text("not allowed\n");
    alice.pump(Duration::from_millis(300));
    assert_eq!(alice.content(), "# Plan\n");
    assert_eq!(note(&paths), "# Plan\n");
    running.stop();
}

#[test]
fn the_connection_limit_answers_503_with_retry_after() {
    let (_dir, paths) = vault();
    let running = listen(&paths, "editor", 1);
    let mut alice = open(&running, "Notes/Plan.md", None).unwrap();
    let (status, body) = open(&running, "Notes/Plan.md", None).err().unwrap();
    assert_eq!(status, 503, "{body}");
    assert!(body.contains("collab_busy"), "{body}");
    // Leaving frees the slot.
    let _ = alice.socket.close(None);
    alice.pump(Duration::from_millis(200));
    drop(alice);
    wait_for("the freed slot", || {
        open(&running, "Notes/Plan.md", None).is_ok()
    });
}

#[test]
fn shutdown_tells_editors_and_flushes_before_the_listener_stops() {
    let (_dir, paths) = vault();
    let mut running = listen(&paths, "editor", 16);
    let mut alice = open(&running, "Notes/Plan.md", None).unwrap();
    alice.pump_until("the document", |tab| tab.content() == "# Plan\n");
    alice.type_text("unsaved at shutdown\n");
    alice.pump(Duration::from_millis(100));
    let stopper = std::thread::spawn(move || {
        running.stop();
        running
    });
    alice.pump_until("the goodbye", |tab| tab.closing.is_some());
    assert_eq!(alice.closing, Some((CloseReason::Shutdown, true)));
    drop(stopper.join().unwrap());
    assert_eq!(note(&paths), "# Plan\nunsaved at shutdown\n");
}

/// A sink that drops what it is sent.
struct Nowhere;

impl vulcan_app::collab::service::Sink for Nowhere {
    fn send(&self, _frame: Vec<u8>) -> bool {
        true
    }

    fn close(&self, _reason: CloseReason) {}
}

/// What one live stream wrote in `ticks` polls, read through `profile`.
fn live_events(paths: &VaultPaths, profile: &str, collab: &Arc<CollabService>) -> String {
    let host = host(paths, profile, "127.0.0.1:4321".parse().unwrap(), collab);
    let request = crate::mcp_http_codec::McpHttpRequest {
        cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
        method: "GET".into(),
        path: "/mcp/app/live".into(),
        query: "vault=default".into(),
        headers: std::collections::BTreeMap::from([("host".into(), "127.0.0.1:4321".into())]),
        body: Vec::new(),
    };
    let (mut connection, capture) = crate::mcp_transport::McpHttpConnection::for_test();
    crate::web_app_api::handle_web_app_live(
        &driver(&host),
        &request,
        &mut connection,
        crate::web_app_api::LiveTiming {
            poll: Duration::from_millis(1),
            keepalive: Duration::from_secs(3600),
        },
        |tick| tick < 1,
    )
    .unwrap();
    drop(connection);
    capture.response().2
}

#[test]
fn the_live_stream_reports_who_is_in_the_notes_a_reader_may_see() {
    let (_dir, paths) = vault();
    std::fs::write(
        paths.vault_root().join(".vulcan/config.toml"),
        format!(
            "{CONFIG}\n[permissions.profiles.owner]\n\
             read = {{ allow = [\"folder:Notes/**\", \"folder:Private/**\"] }}\n\
             write = {{ allow = [\"folder:Notes/**\", \"folder:Private/**\"] }}\n"
        ),
    )
    .unwrap();
    let collab = Arc::new(CollabService::new("app", 16));
    let join = |path: &str, name: &str| {
        collab
            .join(
                &vulcan_app::collab::service::JoinRequest {
                    paths: &paths,
                    path,
                    epoch: None,
                    principal: vulcan_app::collab::host::Principal {
                        key: format!("human:{name}"),
                        name: name.into(),
                        profile: Some("owner".into()),
                        grant: None,
                    },
                },
                Box::new(Nowhere),
            )
            .unwrap()
    };
    let _alice = join("Notes/Plan.md", "alice");
    let _bob = join("Private/Secret.md", "bob");
    wait_for("both documents' presence", || {
        collab.presence_since(0).1.len() == 2
    });
    let events = live_events(&paths, "reader", &collab);
    assert!(events.contains("event: presence"), "{events}");
    assert!(events.contains(r#""path":"Notes/Plan.md""#), "{events}");
    assert!(events.contains(r#""name":"alice""#), "{events}");
    assert!(events.contains(r#""mode":"edit""#), "{events}");
    assert!(!events.contains("Private/Secret.md"), "{events}");
    assert!(!events.contains("bob"), "{events}");
    let events = live_events(&paths, "owner", &collab);
    assert!(events.contains("Private/Secret.md"), "{events}");
}
