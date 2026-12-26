//! Live sessions on open buffers, against a HedgeDoc test server: an
//! in-memory client keeps its own copy of each buffer, applies the server's
//! edits the way a real editor would, and reports every change.

use hedgesync_testserver::TestServer;
use lsp_server::{Connection, Message, Notification, Request, RequestId, Response};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use vulcan_core::VaultPaths;
use vulcan_lsp::LspOptions;

/// How the client answers `workspace/applyEdit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edits {
    /// Applies edits for the current version, refuses stale ones.
    Checked,
    /// Answers `applied: true` for a stale edit without applying it, as
    /// Neovim does.
    DropsStale,
    /// Takes `vulcan/liveEdit` and applies it only while the buffer holds
    /// the text whose SHA-256 the request names, as vulcan.vim does; its
    /// `workspace/applyEdit` applies stale edits at their old positions, as
    /// yegappan/lsp does.
    Hashed,
}

struct Buffer {
    version: i32,
    text: String,
}

struct Client {
    connection: Connection,
    server: Option<JoinHandle<()>>,
    next_id: i32,
    root: std::path::PathBuf,
    edits: Edits,
    buffers: HashMap<String, Buffer>,
    statuses: Vec<Value>,
    /// Edits held back until `release`, to make a keystroke cross them.
    hold: bool,
    held: Vec<Request>,
    /// Stale edits refused, and stale edits dropped while answering
    /// `applied: true`.
    refused: usize,
    dropped: usize,
}

impl Client {
    fn start(root: &Path, edits: Edits, options: &Value) -> Self {
        let (server, client) = Connection::memory();
        let handle = std::thread::spawn(move || {
            vulcan_lsp::run(&server, &LspOptions::default()).unwrap();
        });
        let mut client = Self {
            connection: client,
            server: Some(handle),
            next_id: 0,
            root: root.to_path_buf(),
            edits,
            buffers: HashMap::new(),
            statuses: Vec::new(),
            hold: false,
            held: Vec::new(),
            refused: 0,
            dropped: 0,
        };
        client.request(
            "initialize",
            json!({
                "processId": null,
                "rootUri": uri(root),
                "capabilities": {
                    "workspace": {
                        "applyEdit": true,
                        "workspaceEdit": { "documentChanges": true },
                    },
                },
                "initializationOptions": options.clone(),
            }),
        );
        client.notify("initialized", json!({}));
        client
    }

    fn uri(&self, path: &str) -> String {
        uri(&self.root.join(path))
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = RequestId::from(self.next_id);
        self.connection
            .sender
            .send(Message::Request(Request::new(
                id.clone(),
                method.to_string(),
                params,
            )))
            .unwrap();
        let deadline = Instant::now() + vulcan_test_support::patient(Duration::from_secs(30));
        loop {
            let message = self
                .connection
                .receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("response in time");
            match message {
                Message::Response(response) if response.id == id => {
                    return match response.response_result {
                        Ok(value) => value,
                        Err(error) => json!({ "error": error.code, "message": error.message }),
                    };
                }
                other => self.handle(other),
            }
        }
    }

    fn notify(&self, method: &str, params: Value) {
        self.connection
            .sender
            .send(Message::Notification(Notification::new(
                method.to_string(),
                params,
            )))
            .unwrap();
    }

    /// Handles what the server sends for `wait`.
    fn pump(&mut self, wait: Duration) {
        let deadline = Instant::now() + wait;
        while let Ok(message) = self
            .connection
            .receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            self.handle(message);
        }
    }

    fn until(&mut self, what: &str, condition: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + vulcan_test_support::patient(Duration::from_secs(15));
        while !condition(self) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            self.pump(Duration::from_millis(20));
        }
    }

    fn handle(&mut self, message: Message) {
        match message {
            Message::Request(request)
                if request.method == "workspace/applyEdit"
                    || request.method == "vulcan/liveEdit" =>
            {
                if self.hold {
                    self.held.push(request);
                } else {
                    self.apply(request);
                }
            }
            Message::Request(request) => {
                self.respond(request.id, Value::Null);
            }
            Message::Notification(notification) if notification.method == "vulcan/liveSession" => {
                self.statuses.push(notification.params);
            }
            _ => {}
        }
    }

    fn respond(&self, id: RequestId, result: Value) {
        self.connection
            .sender
            .send(Message::Response(Response::new_ok(id, result)))
            .unwrap();
    }

    fn apply(&mut self, request: Request) {
        let change = &request.params["edit"]["documentChanges"][0];
        let path = self.path(change["textDocument"]["uri"].as_str().unwrap());
        let version = change["textDocument"]["version"].as_i64().unwrap();
        let Some(buffer) = self.buffers.get(&path) else {
            // The buffer closed while the edit was on its way.
            self.refused += 1;
            self.respond(request.id, json!({ "applied": false }));
            return;
        };
        let current = if request.method == "vulcan/liveEdit" {
            assert_eq!(self.edits, Edits::Hashed, "live edits only when asked for");
            request.params["base"].as_str() == Some(sha256(&buffer.text).as_str())
        } else {
            // yegappan/lsp applies whatever the version.
            self.edits == Edits::Hashed || i64::from(buffer.version) == version
        };
        if !current {
            let applied = self.edits == Edits::DropsStale;
            if applied {
                self.dropped += 1;
            } else {
                self.refused += 1;
            }
            self.respond(request.id, json!({ "applied": applied }));
            return;
        }
        let mut text = buffer.text.clone();
        for edit in change["edits"].as_array().unwrap().iter().rev() {
            let start = offset(&text, &edit["range"]["start"]);
            let end = offset(&text, &edit["range"]["end"]);
            text.replace_range(start..end, edit["newText"].as_str().unwrap());
        }
        self.respond(request.id, json!({ "applied": true }));
        self.change(&path, &text);
    }

    /// Applies the edits held back.
    fn release(&mut self) {
        self.hold = false;
        for request in std::mem::take(&mut self.held) {
            self.apply(request);
        }
    }

    fn path(&self, uri: &str) -> String {
        let root = self::uri(&self.root);
        uri.strip_prefix(&format!("{root}/")).unwrap().to_string()
    }

    fn open(&mut self, path: &str) {
        let text = std::fs::read_to_string(self.root.join(path)).unwrap();
        self.notify(
            "textDocument/didOpen",
            json!({ "textDocument": {
                "uri": self.uri(path), "languageId": "markdown", "version": 1, "text": text,
            }}),
        );
        self.buffers
            .insert(path.to_string(), Buffer { version: 1, text });
    }

    /// The user (or an applied edit) changes the buffer.
    fn change(&mut self, path: &str, text: &str) {
        let buffer = self.buffers.get_mut(path).unwrap();
        buffer.version += 1;
        buffer.text = text.to_string();
        let version = buffer.version;
        self.notify(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": self.uri(path), "version": version },
                "contentChanges": [{ "text": text }],
            }),
        );
    }

    fn save(&mut self, path: &str) {
        let text = self.buffers[path].text.clone();
        std::fs::write(self.root.join(path), text).unwrap();
        self.notify(
            "textDocument/didSave",
            json!({ "textDocument": { "uri": self.uri(path) } }),
        );
    }

    fn close(&mut self, path: &str) {
        self.buffers.remove(path);
        self.notify(
            "textDocument/didClose",
            json!({ "textDocument": { "uri": self.uri(path) } }),
        );
    }

    fn text(&self, path: &str) -> String {
        self.buffers[path].text.clone()
    }

    fn state(&self) -> Option<String> {
        self.statuses
            .last()
            .and_then(|status| status["state"].as_str())
            .map(str::to_string)
    }

    fn shutdown(mut self) {
        self.request("shutdown", Value::Null);
        self.notify("exit", Value::Null);
        if let Some(server) = self.server.take() {
            server.join().unwrap();
        }
    }
}

fn uri(path: &Path) -> String {
    url::Url::from_file_path(path).unwrap().to_string()
}

/// The byte offset of an LSP position (UTF-16 columns) in `text`.
fn offset(text: &str, position: &Value) -> usize {
    let line = usize::try_from(position["line"].as_u64().unwrap()).unwrap();
    let column = usize::try_from(position["character"].as_u64().unwrap()).unwrap();
    let start = text
        .split_inclusive('\n')
        .take(line)
        .map(str::len)
        .sum::<usize>();
    let mut units = 0;
    for (index, character) in text[start..].char_indices() {
        if units >= column || character == '\n' {
            return start + index;
        }
        units += character.len_utf16();
    }
    text.len()
}

const FRONT: &str = "---\ntitle: Plan\nhedgedoc: plan\n---\n";

struct Vault {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    server: TestServer,
}

fn vault(local: &str, remote: &str) -> Vault {
    let server = TestServer::start();
    server.add_note("plan", remote);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let paths = VaultPaths::new(&root);
    vulcan_core::initialize_vulcan_dir(&paths).unwrap();
    std::fs::write(
        paths.config_file(),
        format!(
            "[integrations.hedgedoc.profiles.pad]\nserver_url = \"{}\"\ncookie_store = false\n",
            server.url()
        ),
    )
    .unwrap();
    std::fs::write(root.join("Plan.md"), format!("{FRONT}{local}")).unwrap();
    std::fs::write(root.join("Other.md"), "# Other\n").unwrap();
    vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
    Vault {
        _dir: dir,
        root,
        server,
    }
}

fn held(vault: &Vault) -> bool {
    vulcan_app::integrations::sessions::is_held(&VaultPaths::new(&vault.root), "Plan.md")
}

#[test]
fn an_open_bound_note_syncs_through_its_buffer_and_never_its_file() {
    let vault = vault("", "one\ntwo\n");
    let mut client = Client::start(
        &vault.root,
        Edits::Checked,
        &json!({ "liveEdits": "checked" }),
    );
    client.open("Other.md");
    client.open("Plan.md");

    // The empty body takes HedgeDoc's text, in the buffer only.
    client.until("the initial text", |client| {
        client.text("Plan.md") == format!("{FRONT}one\ntwo\n")
    });
    client.until("the live status", |client| {
        client.state().as_deref() == Some("live")
    });
    assert!(held(&vault));
    assert_eq!(
        std::fs::read_to_string(vault.root.join("Plan.md")).unwrap(),
        FRONT,
        "the file is the user's to save"
    );
    // Notes without a binding say nothing.
    assert!(client
        .statuses
        .iter()
        .all(|status| status["path"] == "Plan.md"));

    // Typing reaches HedgeDoc; frontmatter stays local.
    client.change("Plan.md", &format!("{FRONT}ONE\ntwo\n"));
    client.until("the typed edit", |_| {
        vault.server.text("plan").as_deref() == Some("ONE\ntwo\n")
    });

    // Someone else's edit reaches the buffer, merged with typing.
    vault.server.edit("plan", "ONE\ntwo\nthree\n");
    client.until("the remote edit", |client| {
        client.text("Plan.md") == format!("{FRONT}ONE\ntwo\nthree\n")
    });

    // A remote edit and a keystroke cross: the stale edit is refused and
    // sent again from the newer buffer, keeping both.
    client.hold = true;
    vault.server.edit("plan", "ONE\ntwo\nthree\nfour\n");
    client.until("the crossing edit", |client| !client.held.is_empty());
    client.change("Plan.md", &format!("{FRONT}zero\nONE\ntwo\nthree\n"));
    client.release();
    client.until("both edits", |client| {
        client.text("Plan.md") == format!("{FRONT}zero\nONE\ntwo\nthree\nfour\n")
    });
    assert_eq!(
        client.refused, 1,
        "the crossing edit was refused and sent again"
    );
    client.until("HedgeDoc to agree", |_| {
        vault.server.text("plan").as_deref() == Some("zero\nONE\ntwo\nthree\nfour\n")
    });

    // Closing sends the last edits and lets go of the note.
    client.change(
        "Plan.md",
        &format!("{FRONT}zero\nONE\ntwo\nthree\nfour\nfive\n"),
    );
    client.save("Plan.md");
    client.close("Plan.md");
    client.until("the session to end", |_| !held(&vault));
    assert_eq!(
        vault.server.text("plan").as_deref(),
        Some("zero\nONE\ntwo\nthree\nfour\nfive\n")
    );
    client.shutdown();
}

#[test]
fn closing_right_after_a_keystroke_still_sends_it() {
    let vault = vault("a\n", "a\n");
    let mut client = Client::start(&vault.root, Edits::Checked, &Value::Null);
    client.open("Plan.md");
    client.until("the live status", |client| {
        client.state().as_deref() == Some("live")
    });

    // The session waits for the editor to answer a remote edit while the
    // user types a last line and closes the buffer: it learns of the
    // keystroke and the close together, once the edit is refused.
    client.hold = true;
    vault.server.edit("plan", "a\ntheirs\n");
    client.until("the remote edit", |client| !client.held.is_empty());
    client.change("Plan.md", &format!("{FRONT}a\nlast\n"));
    client.close("Plan.md");
    client.release();
    assert_eq!(client.refused, 1, "the edit for the closed buffer");
    client.until("the session to end", |_| !held(&vault));
    assert_eq!(
        vault.server.text("plan").as_deref(),
        Some("a\nlast\ntheirs\n"),
        "the last keystroke was sent before letting go"
    );
    client.shutdown();
}

#[test]
fn an_editor_dropping_stale_edits_silently_loses_nothing() {
    let vault = vault("a\n", "a\n");
    let mut client = Client::start(&vault.root, Edits::DropsStale, &Value::Null);
    client.open("Plan.md");
    client.until("the live status", |client| {
        client.state().as_deref() == Some("live")
    });

    // The editor says it applied a remote edit it dropped, because the
    // user typed meanwhile.
    client.hold = true;
    vault.server.edit("plan", "a\ntheirs\n");
    client.until("the remote edit", |client| !client.held.is_empty());
    client.change("Plan.md", &format!("{FRONT}mine\na\n"));
    client.release();

    // Their line is kept: it was not taken for a deletion.
    client.until("both lines in the buffer", |client| {
        client.text("Plan.md") == format!("{FRONT}mine\na\ntheirs\n")
    });
    client.until("both lines in HedgeDoc", |_| {
        vault.server.text("plan").as_deref() == Some("mine\na\ntheirs\n")
    });
    assert_eq!(client.dropped, 1, "the editor dropped the crossing edit");
    client.shutdown();
    assert!(!held(&vault));
}

#[test]
fn sessions_can_be_turned_off_and_started_or_stopped_by_command() {
    let vault = vault("", "remote\n");
    let mut client = Client::start(
        &vault.root,
        Edits::Checked,
        &json!({ "liveSessions": false }),
    );
    client.open("Plan.md");
    client.pump(Duration::from_millis(500));
    assert!(!held(&vault));
    assert_eq!(client.text("Plan.md"), FRONT);

    let uri = client.uri("Plan.md");
    client.request(
        "workspace/executeCommand",
        json!({ "command": "vulcan.live.start", "arguments": [{ "uri": uri }] }),
    );
    client.until("the started session", |client| {
        client.text("Plan.md") == format!("{FRONT}remote\n")
    });
    assert!(held(&vault));
    let status = client.request("vulcan/status", Value::Null);
    assert_eq!(status["live"], json!(["Plan.md"]), "{status}");

    client.request(
        "workspace/executeCommand",
        json!({ "command": "vulcan.live.stop", "arguments": [{ "uri": uri }] }),
    );
    client.until("the stopped session", |client| {
        client.state().as_deref() == Some("stopped")
    });
    assert!(!held(&vault));

    // A terminal session holding the note is reported, not fought over.
    let paths = VaultPaths::new(&vault.root);
    let claim = vulcan_app::integrations::sessions::claim(
        &paths,
        &vulcan_app::integrations::sessions::SessionRecord {
            path: "Plan.md".into(),
            connector: "hedgedoc".into(),
            remote_url: "x".into(),
            holder: "cli".into(),
            pid: std::process::id(),
            started_unix_ms: 0,
        },
    )
    .unwrap();
    client.request(
        "workspace/executeCommand",
        json!({ "command": "vulcan.live.start", "arguments": [{ "uri": uri }] }),
    );
    client.until("the refusal", |client| {
        client.state().as_deref() == Some("failed")
    });
    let message = client.statuses.last().unwrap()["message"].clone();
    assert!(
        message.as_str().unwrap().contains("already shared"),
        "{message}"
    );
    drop(claim);
    client.shutdown();
}

#[test]
fn remote_edits_wait_for_a_pause_in_typing() {
    // The keystrokes come 100 ms apart, well inside the 1.5 s pause the
    // client asks for (the default 300 ms is too close to how long a loaded
    // macOS runner takes to get the first keystroke to the HedgeDoc server).
    // Should a gap still come near the pause, the server would rightly apply
    // the edit; such a run proves nothing either way, so it is tried again.
    for _ in 0..3 {
        if typing_pause_attempt() {
            return;
        }
    }
    panic!("every attempt had a gap between keystrokes longer than the pause");
}

/// Runs the typing scenario once. Returns false, without judging the run,
/// when a gap between keystrokes came close to the server's typing pause.
fn typing_pause_attempt() -> bool {
    const MAX_GAP: Duration = Duration::from_millis(1_200);
    let vault = vault("a\n", "a\n");
    let mut client = Client::start(
        &vault.root,
        Edits::Checked,
        &json!({ "liveEdits": "checked", "liveTypingPauseMs": 1_500 }),
    );
    client.open("Plan.md");
    client.until("the live status", |client| {
        client.state().as_deref() == Some("live")
    });
    // Typing starts before the remote edit exists: an edit that arrives more
    // than the pause after the last keystroke (here, the open) rightly applies.
    let mut typed = String::from("a\n");
    let mut last_key: Option<Instant> = None;
    let mut stalled = false;
    for (index, key) in ["x", "y", "z", "w", "v", "u", "t", "s"]
        .into_iter()
        .enumerate()
    {
        typed = format!("{key}{typed}");
        if last_key.is_some_and(|last| last.elapsed() >= MAX_GAP) {
            stalled = true;
        }
        client.change("Plan.md", &format!("{FRONT}{typed}"));
        last_key = Some(Instant::now());
        if index == 0 {
            // Once the server holds the keystroke, nothing is in flight, so
            // the remote edit appends to it instead of undoing it.
            let deadline = Instant::now() + vulcan_test_support::patient(Duration::from_secs(5));
            while vault.server.text("plan").as_deref() != Some(typed.as_str()) {
                assert!(
                    Instant::now() < deadline,
                    "the keystroke reached the server"
                );
                client.pump(Duration::from_millis(5));
            }
            vault.server.edit("plan", &format!("{typed}theirs\n"));
        }
        client.pump(Duration::from_millis(100));
        if stalled {
            break;
        }
        assert!(
            !client.text("Plan.md").contains("theirs"),
            "an edit arrived while typing"
        );
    }
    if stalled {
        client.shutdown();
        return false;
    }
    // The pause the client asked for holds, not the default 300 ms.
    let typing_stopped = last_key.expect("keys were typed");
    client.pump(Duration::from_millis(600).saturating_sub(typing_stopped.elapsed()));
    if typing_stopped.elapsed() < MAX_GAP {
        assert!(
            !client.text("Plan.md").contains("theirs"),
            "the edit waited for liveTypingPauseMs, not the default pause"
        );
    }
    client.until("the edit after the pause", |client| {
        client.text("Plan.md") == format!("{FRONT}{typed}theirs\n")
    });
    assert_eq!(client.refused, 0, "nothing crossed a keystroke");
    client.shutdown();
    true
}

fn sha256(text: &str) -> String {
    use sha2::Digest;
    use std::fmt::Write;
    sha2::Sha256::digest(text.as_bytes())
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

#[test]
fn a_client_checking_hashes_refuses_crossed_edits_instead_of_misplacing_them() {
    let vault = vault("a\nb\n", "a\nb\n");
    let mut client = Client::start(
        &vault.root,
        Edits::Hashed,
        &json!({ "liveEdits": "request" }),
    );
    client.open("Plan.md");
    client.until("the live status", |client| {
        client.state().as_deref() == Some("live")
    });

    // A remote edit crosses a keystroke that adds a line above it.
    client.hold = true;
    vault.server.edit("plan", "a\nb\ntheirs\n");
    client.until("the remote edit", |client| !client.held.is_empty());
    client.change("Plan.md", &format!("{FRONT}mine\na\nb\n"));
    client.release();
    assert_eq!(client.refused, 1, "the crossed edit was refused");

    client.until("both lines in place", |client| {
        client.text("Plan.md") == format!("{FRONT}mine\na\nb\ntheirs\n")
    });
    client.until("HedgeDoc has both", |_| {
        vault.server.text("plan").as_deref() == Some("mine\na\nb\ntheirs\n")
    });
    client.shutdown();
}
