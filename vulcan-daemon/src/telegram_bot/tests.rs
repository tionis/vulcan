//! The bot against a fake Bot API on loopback.

use super::*;
use crate::registry::AddWikiRequest;
use crate::registry::WikiId;
use axum::extract::{Path as UrlPath, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Instant;

const TOKEN: &str = "123:test-token";
const OWNER: i64 = 1001;
const STRANGER: i64 = 666;
/// The ids the fake gives "Needs me" lists.
const NEEDS_ME_IDS: i64 = 5_000;

#[derive(Default)]
struct FakeState {
    updates: VecDeque<Value>,
    next_update_id: i64,
    calls: Vec<(String, Value)>,
    offsets: Vec<Option<i64>>,
    /// Replies to `getMe` and `getUpdates` with this status and body.
    failure: Option<(u16, Value)>,
    /// Refuses messages with a link button, as Telegram does for a URL it
    /// will not open.
    refuse_link_buttons: bool,
    /// Refuses every message whose text contains this, however it is sent.
    refuse_text: Option<String>,
    /// Messages the person deleted: edits of them fail.
    deleted: Vec<i64>,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<FakeState>>);

impl Fake {
    fn push(&self, mut update: Value) {
        let mut state = self.0.lock().unwrap();
        state.next_update_id += 1;
        update["update_id"] = json!(state.next_update_id);
        state.updates.push_back(update);
    }

    fn message(&self, from: i64, chat_type: &str, text: &str) {
        self.push(json!({
            "message": {
                "message_id": 1,
                "chat": { "id": from, "type": chat_type },
                "from": { "id": from, "is_bot": false },
                "text": text,
            }
        }));
    }

    /// A text reply to bot message `to`.
    fn reply(&self, from: i64, to: i64, text: &str) {
        self.push(json!({
            "message": {
                "message_id": 1,
                "chat": { "id": from, "type": "private" },
                "from": { "id": from, "is_bot": false },
                "text": text,
                "reply_to_message": {
                    "message_id": to,
                    "chat": { "id": from, "type": "private" },
                    "from": { "id": 4242, "is_bot": true },
                },
            }
        }));
    }

    fn press(&self, from: i64, data: &str) {
        self.push(json!({
            "callback_query": {
                "id": format!("cb-{data}"),
                "from": { "id": from, "is_bot": false },
                "message": {
                    "message_id": 2,
                    "chat": { "id": from, "type": "private" },
                },
                "data": data,
            }
        }));
    }

    fn calls(&self, method: &str) -> Vec<Value> {
        self.0
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|(name, _)| name == method)
            .map(|(_, body)| body.clone())
            .collect()
    }

    /// Wait until `method` has been called `count` times.
    fn wait_for(&self, method: &str, count: usize) -> Vec<Value> {
        let start = Instant::now();
        loop {
            let calls = self.calls(method);
            if calls.len() >= count {
                return calls;
            }
            assert!(
                start.elapsed() < vulcan_test_support::patient(Duration::from_secs(30)),
                "timed out waiting for {count} {method} calls; got {calls:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

async fn handle(
    State(fake): State<Fake>,
    UrlPath(path): UrlPath<String>,
    body: axum::body::Bytes,
) -> (axum::http::StatusCode, Json<Value>) {
    let (status, body, idle) = respond(&fake, &path, &body);
    if idle {
        // An empty long poll waits a little, as Telegram's would.
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    (
        axum::http::StatusCode::from_u16(status).unwrap(),
        Json(body),
    )
}

fn bad_request(description: &str) -> (u16, Value, bool) {
    (
        400,
        json!({ "ok": false, "error_code": 400, "description": description }),
        false,
    )
}

fn respond(fake: &Fake, path: &str, body: &[u8]) -> (u16, Value, bool) {
    let (token, method) = path.split_once('/').unwrap_or((path, ""));
    assert_eq!(token, format!("bot{TOKEN}"));
    let body: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let ok = |result: Value| (200, json!({ "ok": true, "result": result }), false);
    let mut state = fake.0.lock().unwrap();
    // The "Needs me" list (pinned, or sent by /asks) is recorded apart, with
    // ids of its own, so card numbering stays put (`needsMe`, `editNeedsMe`).
    let lists = body["text"]
        .as_str()
        .is_some_and(|text| text.starts_with("📌 Needs me") || text == "Nothing needs you.");
    let method = match method {
        "sendMessage" if lists => "needsMe",
        "editMessageText"
            if body["message_id"]
                .as_i64()
                .is_some_and(|id| id >= NEEDS_ME_IDS) =>
        {
            "editNeedsMe"
        }
        other => other,
    };
    state.calls.push((method.to_string(), body.clone()));
    if matches!(method, "getMe" | "getUpdates") {
        if let Some((code, body)) = state.failure.clone() {
            return (code, body, method == "getUpdates");
        }
    }
    match method {
        "getMe" => ok(json!({ "id": 1, "is_bot": true, "username": "VaultBot" })),
        "getUpdates" => {
            let offset = body["offset"].as_i64();
            state.offsets.push(offset);
            let updates = state
                .updates
                .iter()
                .filter(|update| {
                    offset.is_none_or(|offset| update["update_id"].as_i64().unwrap() >= offset)
                })
                .cloned()
                .collect::<Vec<_>>();
            let idle = updates.is_empty();
            (200, json!({ "ok": true, "result": updates }), idle)
        }
        "getFile" => {
            let id = body["file_id"].as_str().unwrap_or_default().to_string();
            ok(json!({ "file_id": id, "file_path": format!("photos/{id}.jpg") }))
        }
        "sendMessage"
            if state.refuse_text.as_deref().is_some_and(|refused| {
                body["text"]
                    .as_str()
                    .is_some_and(|text| text.contains(refused))
            }) =>
        {
            bad_request("Bad Request: message is too long")
        }
        "sendMessage"
            if state.refuse_link_buttons
                && body["reply_markup"]["inline_keyboard"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .flat_map(|row| row.as_array().cloned().unwrap_or_default())
                    .any(|button| button.get("url").is_some()) =>
        {
            bad_request("Bad Request: BUTTON_URL_INVALID")
        }
        "editMessageText" | "editNeedsMe"
            if body["message_id"]
                .as_i64()
                .is_some_and(|id| state.deleted.contains(&id)) =>
        {
            bad_request("Bad Request: message to edit not found")
        }
        "needsMe" => {
            let sent = state
                .calls
                .iter()
                .filter(|(name, _)| name == "needsMe")
                .count();
            ok(json!({
                "message_id": NEEDS_ME_IDS + i64::try_from(sent).unwrap(),
                "chat": { "id": body["chat_id"], "type": "private" },
            }))
        }
        // Each sent message gets its own id, the first 99.
        "sendMessage" => {
            let sent = state
                .calls
                .iter()
                .filter(|(name, _)| name == "sendMessage")
                .count();
            ok(json!({
                "message_id": 98 + sent,
                "chat": { "id": body["chat_id"], "type": "private" },
            }))
        }
        _ => ok(json!(true)),
    }
}

async fn download(UrlPath(path): UrlPath<String>) -> Vec<u8> {
    assert!(path.starts_with(&format!("bot{TOKEN}/photos/")), "{path}");
    b"\xFF\xD8 fake jpeg".to_vec()
}

/// A transcription service that wants the test key and a voice file.
async fn transcribe_voice(
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> (axum::http::StatusCode, Json<Value>) {
    let authorized = headers
        .get(axum::http::header::AUTHORIZATION)
        .is_some_and(|value| value == "Bearer transcription-key");
    if !authorized {
        return (
            axum::http::StatusCode::UNAUTHORIZED,
            Json(json!({ "error": { "message": "Incorrect API key provided" } })),
        );
    }
    let body = String::from_utf8_lossy(&body);
    assert!(
        body.contains("whisper-1") && body.contains("filename=\"voice-"),
        "{body}"
    );
    (
        axum::http::StatusCode::OK,
        Json(json!({ "text": " Buy milk\n and eggs. " })),
    )
}

/// Serve the fake on loopback and return its base URL.
fn serve(fake: &Fake) -> String {
    let router = Router::new()
        .route("/v1/audio/transcriptions", post(transcribe_voice))
        .route("/file/{*path}", get(download))
        .route("/{*path}", post(handle))
        .with_state(fake.clone());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                axum::serve(listener, router).await.unwrap();
            });
    });
    format!("http://{address}")
}

struct Fixture {
    _temporary: tempfile::TempDir,
    registry: WikiRegistry,
    vault: PathBuf,
    state: PathBuf,
    config: DaemonTelegramBotConfig,
}

fn fixture(base: &str, ceiling: Option<&str>, profile: &str) -> Fixture {
    let temporary = tempfile::tempdir().unwrap();
    let vault = temporary.path().join("vault");
    std::fs::create_dir_all(vault.join(".vulcan")).unwrap();
    std::fs::write(
        vault.join(".vulcan/config.toml"),
        "[inbox]\npath = \"Inbox.md\"\nformat = \"- {text}\"\ntimestamp = false\n",
    )
    .unwrap();
    std::fs::write(vault.join("Garden.md"), "# Garden\n\nWater the tomatoes.\n").unwrap();
    let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
    registry
        .add(
            &AddWikiRequest {
                source: None,
                profile: None,
                id: WikiId::parse("notes").unwrap(),
                path: vault.clone(),
                groups: vec![],
                git_dir: None,
                permissions_profile: ceiling.map(str::to_string),
                sync_backend: Some("none".to_string()),
                platform_profile: None,
            },
            false,
        )
        .unwrap();
    registry
        .set_telegram_bot(
            "TEST_TELEGRAM_TOKEN".to_string(),
            Some(base.to_string()),
            false,
        )
        .unwrap();
    let config = registry
        .set_bot_user(
            DaemonBotUser {
                telegram_id: OWNER,
                vaults: vec![WikiId::parse("notes").unwrap()],
                default_vault: None,
                profile: profile.to_string(),
                reminders: false,
                alerts: false,
                digest: None,
                hub_human: None,
                quiet_hours: None,
            },
            false,
        )
        .unwrap()
        .bot
        .telegram
        .unwrap();
    Fixture {
        state: temporary.path().join("state"),
        _temporary: temporary,
        registry,
        vault,
        config,
    }
}

/// Run the bot on a thread; `stop` it to get its result.
fn start(
    fixture: &Fixture,
) -> (
    Arc<ShutdownSignal>,
    std::thread::JoinHandle<Result<(), String>>,
) {
    let stop = Arc::new(ShutdownSignal::default());
    let config = fixture.config.clone();
    let registry = fixture.registry.clone();
    let state = fixture.state.clone();
    let signal = Arc::clone(&stop);
    let handle = std::thread::spawn(move || {
        run_telegram_bot(
            &config,
            TOKEN.to_string(),
            &registry,
            &state,
            None,
            None,
            &signal,
        )
    });
    (stop, handle)
}

/// [`start`] with the daemon's index consumers in `routed`.
fn start_routed(
    fixture: &Fixture,
    routed: &RoutedReadRegistry,
) -> (
    Arc<ShutdownSignal>,
    std::thread::JoinHandle<Result<(), String>>,
) {
    let stop = Arc::new(ShutdownSignal::default());
    let config = fixture.config.clone();
    let registry = fixture.registry.clone();
    let state = fixture.state.clone();
    let routed = routed.clone();
    let signal = Arc::clone(&stop);
    let handle = std::thread::spawn(move || {
        run_telegram_bot(
            &config,
            TOKEN.to_string(),
            &registry,
            &state,
            None,
            Some(&routed),
            &signal,
        )
    });
    (stop, handle)
}

/// The message id the fake gave the `index`th `sendMessage`.
fn sent_id(index: usize) -> i64 {
    99 + i64::try_from(index).unwrap()
}

fn texts_to(calls: &[Value], chat: i64) -> Vec<String> {
    calls
        .iter()
        .filter(|call| call["chat_id"] == json!(chat))
        .map(|call| call["text"].as_str().unwrap_or_default().to_string())
        .collect()
}

#[test]
fn answers_allowlisted_users_and_ignores_everyone_else() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "unrestricted");
    let (stop, handle) = start(&fixture);

    fake.message(STRANGER, "private", "/help");
    fake.message(OWNER, "group", "/help");
    fake.message(OWNER, "private", "/help");
    fake.message(OWNER, "private", "buy oat milk");
    fake.message(OWNER, "private", "/find tomatoes");
    let sent = fake.wait_for("sendMessage", 3);
    assert_eq!(texts_to(&sent, STRANGER), Vec::<String>::new());
    let owner = texts_to(&sent, OWNER);
    assert!(owner[0].contains("/task "), "{owner:?}");
    assert_eq!(owner[1], "Captured to Inbox.md");
    assert!(owner[2].contains("Garden.md"), "{owner:?}");
    assert!(std::fs::read_to_string(fixture.vault.join("Inbox.md"))
        .unwrap()
        .contains("- buy oat milk"));

    // The search result's button carries only an opaque token.
    let data = sent[2]["reply_markup"]["inline_keyboard"][0][0]["callback_data"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(data.starts_with("a:") && !data.contains("Garden"), "{data}");
    fake.press(STRANGER, &data);
    fake.press(OWNER, "a:not-a-token");
    fake.press(OWNER, &data);
    let sent = fake.wait_for("sendMessage", 4);
    assert!(sent[3]["text"]
        .as_str()
        .unwrap()
        .contains("Water the tomatoes"));
    let answers = fake.wait_for("answerCallbackQuery", 2);
    assert_eq!(answers[0]["text"], "This button has expired.");
    assert!(!answers.iter().any(|answer| answer["callback_query_id"]
        == json!(format!("cb-{data}"))
        && answer["text"].is_string()));

    stop.cancel();
    handle.join().unwrap().unwrap();
    let status = read_telegram_bot_status(&fixture.state).unwrap().unwrap();
    assert_eq!(status.state, "stopped");
    assert_eq!(status.bot_username.as_deref(), Some("VaultBot"));
    assert_eq!(status.rejected_users.get(&STRANGER), Some(&2));
    assert_eq!(status.handled_updates, 8);
    assert_eq!(fake.calls("setMyCommands").len(), 1);

    // The offset survives a restart, so nothing is handled twice.
    let state = ChatStateStore::open(&fixture.state).unwrap();
    assert_eq!(state.offset(PLATFORM).unwrap(), Some(9));
    let (stop, handle) = start(&fixture);
    let before = fake.calls("getUpdates").len();
    fake.wait_for("getUpdates", before + 1);
    stop.cancel();
    handle.join().unwrap().unwrap();
    assert_eq!(fake.calls("sendMessage").len(), 4);
    assert_eq!(fake.0.lock().unwrap().offsets.last(), Some(&Some(9)));
}

#[test]
fn a_user_profile_wider_than_the_registration_is_refused() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), Some("readonly"), "unrestricted");
    let (stop, handle) = start(&fixture);
    fake.message(OWNER, "private", "sneaky capture");
    let sent = fake.wait_for("sendMessage", 1);
    assert!(
        sent[0]["text"].as_str().unwrap().contains("exceeds"),
        "{sent:?}"
    );
    assert!(!fixture.vault.join("Inbox.md").exists());
    stop.cancel();
    handle.join().unwrap().unwrap();
}

#[test]
fn readonly_users_can_read_but_not_write() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "readonly");
    let (stop, handle) = start(&fixture);
    fake.message(OWNER, "private", "a capture");
    fake.message(OWNER, "private", "/note Garden");
    let sent = fake.wait_for("sendMessage", 2);
    let texts = texts_to(&sent, OWNER);
    assert!(texts[0].starts_with("Error: "), "{texts:?}");
    assert!(
        !texts[0].contains(&fixture.vault.display().to_string()),
        "errors do not reveal the vault path: {texts:?}"
    );
    assert!(texts[1].contains("Water the tomatoes"), "{texts:?}");
    stop.cancel();
    handle.join().unwrap().unwrap();
}

#[test]
fn a_rejected_token_stops_the_service() {
    let fake = Fake::default();
    fake.0.lock().unwrap().failure = Some((
        401,
        json!({ "ok": false, "error_code": 401, "description": "Unauthorized" }),
    ));
    let fixture = fixture(&serve(&fake), None, "readonly");
    let (_stop, handle) = start(&fixture);
    let error = handle.join().unwrap().unwrap_err();
    assert!(error.contains("token was rejected"), "{error}");
    assert!(!error.contains("test-token"));
    let status = read_telegram_bot_status(&fixture.state).unwrap().unwrap();
    assert_eq!(status.state, "failed");
}

#[test]
fn a_second_poller_is_reported_as_a_conflict() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "readonly");
    let (stop, handle) = start(&fixture);
    fake.wait_for("getUpdates", 1);
    fake.0.lock().unwrap().failure = Some((
        409,
        json!({ "ok": false, "error_code": 409, "description": "Conflict: terminated by other getUpdates request" }),
    ));
    let start = Instant::now();
    loop {
        let status = read_telegram_bot_status(&fixture.state)
            .unwrap()
            .unwrap_or_default();
        if status.state == "conflict" {
            assert!(status.last_error.unwrap().contains("only one device"));
            break;
        }
        assert!(
            start.elapsed() < vulcan_test_support::patient(Duration::from_secs(30)),
            "no conflict state"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    stop.cancel();
    handle.join().unwrap().unwrap();
}

#[test]
fn the_report_shows_configuration_without_the_token() {
    let fixture = fixture("http://127.0.0.1:9", None, "readonly");
    let config = fixture.registry.load().unwrap();
    let report = telegram_bot_report(&config, &fixture.state).unwrap();
    assert!(report.configured);
    assert_eq!(report.token_env.as_deref(), Some("TEST_TELEGRAM_TOKEN"));
    assert_eq!(report.users.len(), 1);
    assert_eq!(report.users[0].profile, "readonly");
    assert_eq!(report.status, None);
}

#[test]
fn the_status_file_is_rewritten_only_for_changes_and_a_heartbeat() {
    let status = TelegramBotStatus {
        state: "polling".to_string(),
        last_poll_ms: Some(1_000_000),
        ..TelegramBotStatus::default()
    };
    let polled = |at: i64| TelegramBotStatus {
        last_poll_ms: Some(at),
        ..status.clone()
    };
    assert!(status_unchanged(&status, &polled(1_008_000)));
    assert!(!status_unchanged(
        &status,
        &polled(1_000_000 + STATUS_HEARTBEAT_MS)
    ));
    assert!(!status_unchanged(
        &status,
        &TelegramBotStatus {
            handled_updates: 1,
            ..polled(1_008_000)
        }
    ));
    assert!(!status_unchanged(
        &status,
        &TelegramBotStatus {
            last_error: Some("timed out".to_string()),
            ..polled(1_008_000)
        }
    ));
}

#[cfg(unix)]
#[test]
fn an_idle_bot_does_not_rewrite_its_status_after_every_poll() {
    use std::os::unix::fs::MetadataExt;
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "readonly");
    let (stop, handle) = start(&fixture);
    let path = telegram_bot_status_path(&fixture.state);
    let polling = || {
        read_telegram_bot_status(&fixture.state)
            .unwrap()
            .is_some_and(|status| status.state == "polling")
    };
    let waiting = Instant::now();
    while !polling() {
        assert!(waiting.elapsed() < vulcan_test_support::patient(Duration::from_secs(30)));
        std::thread::sleep(Duration::from_millis(20));
    }
    let written = std::fs::metadata(&path).unwrap().ino();
    let polls = fake.calls("getUpdates").len();
    fake.wait_for("getUpdates", polls + 10);
    // Every write replaces the file by a rename, giving it a new inode.
    assert_eq!(std::fs::metadata(&path).unwrap().ino(), written);
    stop.cancel();
    handle.join().unwrap().unwrap();
    let stopped = read_telegram_bot_status(&fixture.state).unwrap().unwrap();
    assert_eq!(stopped.state, "stopped");
}

#[test]
fn ignored_senders_are_counted_within_a_bound() {
    let temporary = tempfile::tempdir().unwrap();
    let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
    let mut bot = Bot {
        client: TelegramClient::new(Some("http://127.0.0.1:9"), TOKEN.to_string()).unwrap(),
        registry: &registry,
        state_root: temporary.path(),
        gate: None,
        routed: None,
        state: ChatStateStore::open(temporary.path()).unwrap(),
        status: TelegramBotStatus::default(),
        saved_status: None,
        plans: Vec::new(),
        next_plan_ms: 0,
        next_digest_ms: 0,
        next_validation_ms: 0,
        validated: std::collections::HashMap::new(),
        next_hub_ms: 0,
    };
    for id in 1..=100 {
        bot.reject(id);
    }
    bot.reject(1);
    assert_eq!(bot.status.rejected_users.len(), MAX_REJECTED_USERS);
    assert_eq!(bot.status.rejected_users[&1], 2);
}

/// `minutes` from now as a `⏰` wall-clock time in UTC.
fn remind_at(minutes: i64) -> String {
    (jiff::Timestamp::now() + jiff::SignedDuration::from_mins(minutes))
        .strftime("%Y-%m-%d %H:%M")
        .to_string()
}

#[test]
fn delivers_due_reminders_once_and_updates_them_when_done_elsewhere() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "readonly");
    std::fs::write(
        fixture.vault.join(".vulcan/config.toml"),
        "[tasks.reminders]\ntimezone = \"UTC\"\n[bot.reminders]\ncatch_up_window = \"1d\"\n",
    )
    .unwrap();
    std::fs::write(
        fixture.vault.join("Calls.md"),
        format!(
            "- [ ] Call the bank ⏰ {}\n- [ ] Long missed ⏰ {}\n- [ ] Much later ⏰ 2999-01-01 10:00\n",
            remind_at(-1),
            remind_at(-3 * 24 * 60),
        ),
    )
    .unwrap();
    let mut user = fixture.config.users[0].clone();
    user.reminders = true;
    fixture.registry.set_bot_user(user, false).unwrap();

    let (stop, handle) = start(&fixture);
    let sent = fake.wait_for("sendMessage", 1);
    assert_eq!(sent[0]["chat_id"], json!(OWNER));
    let text = sent[0]["text"].as_str().unwrap();
    assert!(text.starts_with("⏰ Call the bank\nCalls.md\n"), "{text}");
    assert!(!text.contains("(late)"), "{text}");

    // Completed in the vault: the message is edited, not resent.
    let calls = std::fs::read_to_string(fixture.vault.join("Calls.md")).unwrap();
    std::fs::write(
        fixture.vault.join("Calls.md"),
        calls.replacen("- [ ] Call the bank", "- [x] Call the bank", 1),
    )
    .unwrap();
    let edits = fake.wait_for("editMessageText", 1);
    assert_eq!(edits[0]["message_id"], json!(99));
    assert!(
        edits[0]["text"]
            .as_str()
            .unwrap()
            .ends_with("No longer open: completed, cancelled, or removed."),
        "{edits:?}"
    );
    stop.cancel();
    handle.join().unwrap().unwrap();
    assert_eq!(fake.calls("sendMessage").len(), 1, "the missed one expired");

    // A restart neither resends nor re-resolves.
    let (stop, handle) = start(&fixture);
    let polls = fake.calls("getUpdates").len();
    fake.wait_for("getUpdates", polls + 5);
    stop.cancel();
    handle.join().unwrap().unwrap();
    assert_eq!(fake.calls("sendMessage").len(), 1);
    assert_eq!(fake.calls("editMessageText").len(), 1);
    let report = telegram_bot_report(&fixture.registry.load().unwrap(), &fixture.state).unwrap();
    assert_eq!(report.reminders.get("expired"), Some(&1));
    assert_eq!(report.reminders.get("resolved"), Some(&1));
    assert_eq!(report.status.unwrap().reminders_sent, 1);
}

/// Store `body` as the replica of source `name` of the vault at `root`.
fn store_source(root: &std::path::Path, name: &str, body: &str) {
    use vulcan_app::pim::replica::{replica_path, Replica, Resource};
    let mut replica = Replica::open(&replica_path(&VaultPaths::new(root), name)).unwrap();
    replica
        .replace_all(
            &[Resource {
                href: "feed".into(),
                etag: None,
                body: body.as_bytes().to_vec(),
            }],
            &[],
        )
        .unwrap();
}

fn event_at(minutes: i64) -> String {
    let start = (jiff::Timestamp::now() + jiff::SignedDuration::from_mins(minutes))
        .strftime("%Y%m%dT%H%M00Z");
    format!(
        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:standup\r\nDTSTART:{start}\r\nSUMMARY:Standup\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

#[test]
fn delivers_calendar_source_reminders_once_and_updates_them_when_the_event_moves() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "unrestricted");
    std::fs::write(
        fixture.vault.join(".vulcan/config.toml"),
        format!(
            "[tasks.reminders]\ntimezone = \"UTC\"\n[bot.reminders]\ncatch_up_window = \"1d\"\n\
             [integrations.profiles.team]\nconnector = \"webcal\"\nurl = \"https://example.com/team.ics\"\n\
             [integrations.routes.team]\nconnector = \"webcal\"\nprofile = \"team\"\ndirection = \"pull\"\nauthority = \"remote\"\n\
             [integrations.routes.team.reminders]\nmode = \"rules\"\nrules = [{{ before = \"15m\" }}]\nrecipients = [\"{OWNER}\"]\n"
        ),
    )
    .unwrap();
    let root = registered_path(&fixture, "notes");
    // Due a minute or two ago: 15 minutes before an event in 14.
    store_source(&root, "team", &event_at(14));
    let mut user = fixture.config.users[0].clone();
    user.reminders = true;
    fixture.registry.set_bot_user(user, false).unwrap();

    let (stop, handle) = start(&fixture);
    let sent = fake.wait_for("sendMessage", 1);
    let text = sent[0]["text"].as_str().unwrap();
    assert!(text.starts_with("📅 Standup\nteam\n"), "{text}");
    assert!(
        sent[0].get("reply_markup").is_none_or(|markup| {
            markup["inline_keyboard"].as_array().is_none_or(|rows| {
                rows.iter()
                    .all(|row| row.as_array().is_none_or(Vec::is_empty))
            })
        }),
        "{sent:?}"
    );

    // Moved by an hour: the sent message says so, and nothing is resent.
    store_source(&root, "team", &event_at(74));
    let edits = fake.wait_for("editMessageText", 1);
    let edited = edits[0]["text"].as_str().unwrap();
    assert!(edited.starts_with("📅 Standup\nteam\n"), "{edited}");
    assert!(edited.contains("\n\nMoved to "), "{edited}");
    let polls = fake.calls("getUpdates").len();
    fake.wait_for("getUpdates", polls + 5);
    stop.cancel();
    handle.join().unwrap().unwrap();
    assert_eq!(fake.calls("sendMessage").len(), 1);
    assert_eq!(fake.calls("editMessageText").len(), 1);
}

#[test]
fn reminder_plans_follow_the_daemon_index_instead_of_walking_the_vault() {
    use crate::scan_runtime::{CacheFreshnessState, ScanCompletion, VaultScanTracker};
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "readonly");
    std::fs::write(
        fixture.vault.join(".vulcan/config.toml"),
        "[tasks.reminders]\ntimezone = \"UTC\"\n",
    )
    .unwrap();
    std::fs::write(
        fixture.vault.join("Calls.md"),
        format!("- [ ] Call the bank ⏰ {}\n", remind_at(-1)),
    )
    .unwrap();
    let mut user = fixture.config.users[0].clone();
    user.reminders = true;
    fixture.registry.set_bot_user(user, false).unwrap();
    // The daemon routes the vault by its registered (canonical) path.
    let paths = VaultPaths::new(registered_path(&fixture, "notes"));
    vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
    let tracker = Arc::new(VaultScanTracker::default());
    let indexed = |generation: u64| {
        tracker
            .complete(&ScanCompletion {
                generation,
                state: CacheFreshnessState::Fresh,
                completed_unix_ms: Some(generation),
                fingerprint: None,
                error: None,
            })
            .unwrap();
    };
    indexed(1);
    let routed = RoutedReadRegistry::default();
    routed.insert(
        "notes",
        crate::routed_reads::RoutedVault::new(paths.clone(), Arc::clone(&tracker), None),
    );

    let (stop, handle) = start_routed(&fixture, &routed);
    fake.wait_for("sendMessage", 1);

    // Done in the vault but not yet indexed: the daemon's index has not
    // changed, so the bot keeps its plan rather than walking the vault.
    let calls = std::fs::read_to_string(fixture.vault.join("Calls.md")).unwrap();
    std::fs::write(
        fixture.vault.join("Calls.md"),
        calls.replacen("- [ ] Call the bank", "- [x] Call the bank", 1),
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(1_000));
    assert!(fake.calls("editMessageText").is_empty());

    // Once the index consumer has scanned, the next check plans again.
    vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Incremental).unwrap();
    indexed(2);
    let edits = fake.wait_for("editMessageText", 1);
    assert!(
        edits[0]["text"]
            .as_str()
            .unwrap()
            .ends_with("No longer open: completed, cancelled, or removed."),
        "{edits:?}"
    );
    stop.cancel();
    handle.join().unwrap().unwrap();
}

#[test]
fn users_without_reminders_get_none() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "readonly");
    std::fs::write(
        fixture.vault.join("Calls.md"),
        format!("- [ ] Call the bank ⏰ {}\n", remind_at(-1)),
    )
    .unwrap();
    let (stop, handle) = start(&fixture);
    fake.wait_for("getUpdates", 5);
    stop.cancel();
    handle.join().unwrap().unwrap();
    assert!(fake.calls("sendMessage").is_empty());
}

#[test]
fn reminder_buttons_snooze_through_the_ledger() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "unrestricted");
    std::fs::write(
        fixture.vault.join(".vulcan/config.toml"),
        "[tasks.reminders]\ntimezone = \"UTC\"\n[bot.reminders]\nsnooze_options = [\"2h\"]\n",
    )
    .unwrap();
    std::fs::write(
        fixture.vault.join("Calls.md"),
        format!("- [ ] Call the bank ⏰ {}\n", remind_at(-1)),
    )
    .unwrap();
    let mut user = fixture.config.users[0].clone();
    user.reminders = true;
    fixture.registry.set_bot_user(user, false).unwrap();

    let (stop, handle) = start(&fixture);
    let sent = fake.wait_for("sendMessage", 1);
    let buttons = sent[0]["reply_markup"]["inline_keyboard"][0]
        .as_array()
        .unwrap()
        .clone();
    let labels = buttons
        .iter()
        .map(|button| button["text"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(labels, ["Done", "Snooze 2h", "Later…"]);
    let snooze = buttons[1]["callback_data"].as_str().unwrap().to_string();
    let (row, _) = snooze.strip_prefix("r:").unwrap().split_once(':').unwrap();
    assert!(
        !snooze.contains("Calls"),
        "only the ledger row and an index: {snooze}"
    );

    fake.press(OWNER, &format!("r:{row}:7"));
    fake.press(OWNER, &snooze);
    let edits = fake.wait_for("editMessageText", 1);
    assert!(
        edits[0]["text"]
            .as_str()
            .unwrap()
            .contains("Snoozed until "),
        "{edits:?}"
    );
    let calls = std::fs::read_to_string(fixture.vault.join("Calls.md")).unwrap();
    assert!(!calls.contains(&remind_at(-1)), "{calls}");
    fake.press(OWNER, &snooze);
    let answers = fake.wait_for("answerCallbackQuery", 3);
    let texts = answers
        .iter()
        .map(|answer| answer["text"].as_str().unwrap_or_default())
        .collect::<Vec<_>>();
    assert_eq!(
        texts,
        [
            "This reminder is no longer open.",
            "",
            "This reminder is no longer open."
        ],
        "an unoffered action and a second press are refused"
    );
    stop.cancel();
    handle.join().unwrap().unwrap();
    assert_eq!(
        fake.calls("sendMessage").len(),
        1,
        "the snoozed one is not due yet"
    );
}

#[test]
fn users_with_alerts_hear_about_invalid_notes_once() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "unrestricted");
    std::fs::write(fixture.vault.join("mdbase.yaml"), "spec_version: '0.3.0'\n").unwrap();
    std::fs::create_dir_all(fixture.vault.join("_types")).unwrap();
    std::fs::write(
        fixture.vault.join("_types/task.md"),
        "---\nkind: mdbase.type\nname: task\nmatch:\n  where:\n    type: task\nschema:\n  dialect: json-schema-2020-12\n  value: {type: object, properties: {due: {type: string, format: date}}}\n---\n",
    )
    .unwrap();
    std::fs::write(
        fixture.vault.join("bad.md"),
        "---\ntype: task\ndue: soon\n---\n",
    )
    .unwrap();
    let mut user = fixture.config.users[0].clone();
    user.alerts = true;
    fixture.registry.set_bot_user(user, false).unwrap();

    let (stop, handle) = start(&fixture);
    let sent = fake.wait_for("sendMessage", 1);
    let text = sent[0]["text"].as_str().unwrap();
    assert!(
        text.starts_with("⚠️ Notes in notes that fail their mdbase schema:\n• bad.md (due): "),
        "{text}"
    );
    // Several more checks run; the same problem is not sent again.
    std::thread::sleep(Duration::from_millis(1_000));
    stop.cancel();
    handle.join().unwrap().unwrap();
    assert_eq!(fake.calls("sendMessage").len(), 1);
    let status = read_telegram_bot_status(&fixture.state).unwrap().unwrap();
    assert_eq!(
        status.invalid_notes,
        BTreeMap::from([("notes".to_string(), 1)])
    );
}

fn registered_path(fixture: &Fixture, id: &str) -> std::path::PathBuf {
    fixture
        .registry
        .load()
        .unwrap()
        .vaults
        .into_iter()
        .find(|wiki| wiki.id.as_str() == id)
        .unwrap()
        .path
}

#[test]
fn validation_alerts_follow_the_daemon_index_instead_of_revalidating() {
    use crate::scan_runtime::{CacheFreshnessState, ScanCompletion, VaultScanTracker};
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "unrestricted");
    std::fs::write(fixture.vault.join("mdbase.yaml"), "spec_version: '0.3.0'\n").unwrap();
    std::fs::create_dir_all(fixture.vault.join("_types")).unwrap();
    std::fs::write(
        fixture.vault.join("_types/task.md"),
        "---\nkind: mdbase.type\nname: task\nmatch:\n  where:\n    type: task\nschema:\n  dialect: json-schema-2020-12\n  value: {type: object, properties: {due: {type: string, format: date}}}\n---\n",
    )
    .unwrap();
    std::fs::write(
        fixture.vault.join("bad.md"),
        "---\ntype: task\ndue: soon\n---\n",
    )
    .unwrap();
    let mut user = fixture.config.users[0].clone();
    user.alerts = true;
    fixture.registry.set_bot_user(user, false).unwrap();
    // The daemon routes the vault by its registered (canonical) path.
    let paths = VaultPaths::new(registered_path(&fixture, "notes"));
    vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
    let tracker = Arc::new(VaultScanTracker::default());
    let indexed = |generation: u64| {
        tracker
            .complete(&ScanCompletion {
                generation,
                state: CacheFreshnessState::Fresh,
                completed_unix_ms: Some(generation),
                fingerprint: None,
                error: None,
            })
            .unwrap();
    };
    indexed(1);
    let routed = RoutedReadRegistry::default();
    routed.insert(
        "notes",
        crate::routed_reads::RoutedVault::new(paths.clone(), Arc::clone(&tracker), None),
    );

    let (stop, handle) = start_routed(&fixture, &routed);
    fake.wait_for("sendMessage", 1);

    // A new problem the daemon's index has not seen yet: the unchanged
    // vault is not validated again.
    std::fs::write(
        fixture.vault.join("worse.md"),
        "---\ntype: task\ndue: later\n---\n",
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(1_000));
    assert_eq!(fake.calls("sendMessage").len(), 1);

    vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Incremental).unwrap();
    indexed(2);
    let sent = fake.wait_for("sendMessage", 2);
    let text = sent[1]["text"].as_str().unwrap();
    assert!(text.contains("worse.md"), "{text}");
    assert!(!text.contains("bad.md"), "told once: {text}");
    stop.cancel();
    handle.join().unwrap().unwrap();
    let status = read_telegram_bot_status(&fixture.state).unwrap().unwrap();
    assert_eq!(
        status.invalid_notes,
        BTreeMap::from([("notes".to_string(), 2)])
    );
}

#[cfg(unix)]
#[test]
fn a_failed_reminder_button_explains_itself_in_a_message() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "unrestricted");
    std::fs::write(
        fixture.vault.join(".vulcan/config.toml"),
        "[tasks.reminders]\ntimezone = \"UTC\"\n",
    )
    .unwrap();
    std::fs::write(
        fixture.vault.join("Calls.md"),
        format!("- [ ] Call the bank ⏰ {}\n", remind_at(-1)),
    )
    .unwrap();
    let mut user = fixture.config.users[0].clone();
    user.reminders = true;
    fixture.registry.set_bot_user(user, false).unwrap();

    let (stop, handle) = start(&fixture);
    let sent = fake.wait_for("sendMessage", 1);
    let done = sent[0]["reply_markup"]["inline_keyboard"][0][0]["callback_data"]
        .as_str()
        .unwrap()
        .to_string();
    // The note can no longer be replaced, so Done fails.
    let locked = |mode| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fixture.vault, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    locked(0o555);
    fake.press(OWNER, &done);
    let answers = fake.wait_for("answerCallbackQuery", 1);
    assert_eq!(answers[0]["text"], "That didn't work; see below.");
    let sent = fake.wait_for("sendMessage", 2);
    let reason = sent[1]["text"].as_str().unwrap();
    locked(0o755);
    assert!(reason.starts_with("Error: "), "{reason}");
    stop.cancel();
    handle.join().unwrap().unwrap();
    let calls = std::fs::read_to_string(fixture.vault.join("Calls.md")).unwrap();
    assert!(calls.contains("- [ ] Call the bank"), "{calls}");
}

#[test]
fn photos_are_saved_with_their_caption_and_undo_reverts_them() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "unrestricted");
    fake.push(json!({
        "message": {
            "message_id": 1,
            "chat": { "id": OWNER, "type": "private" },
            "from": { "id": OWNER, "is_bot": false },
            "caption": "Whiteboard",
            "photo": [
                { "file_id": "small", "file_size": 10 },
                { "file_id": "large", "file_size": 20 },
            ],
        }
    }));
    fake.push(json!({
        "message": {
            "message_id": 2,
            "chat": { "id": OWNER, "type": "private" },
            "from": { "id": OWNER, "is_bot": false },
            "document": { "file_id": "huge", "file_name": "movie.mkv", "file_size": 50_000_000 },
        }
    }));
    let (stop, handle) = start(&fixture);
    let sent = fake.wait_for("sendMessage", 2);
    let saved = sent[0]["text"].as_str().unwrap();
    assert!(saved.starts_with("Saved Attachments/photo-"), "{saved}");
    let path = saved
        .lines()
        .next()
        .unwrap()
        .trim_start_matches("Saved ")
        .to_string();
    assert_eq!(
        std::fs::read(fixture.vault.join(&path)).unwrap(),
        b"\xFF\xD8 fake jpeg"
    );
    let inbox = std::fs::read_to_string(fixture.vault.join("Inbox.md")).unwrap();
    assert!(
        inbox.contains(&format!("- Whiteboard ![[{path}]]")),
        "{inbox}"
    );
    assert_eq!(
        sent[1]["text"],
        "Files over 20 MB cannot be received by bots."
    );
    assert_eq!(
        fake.calls("getFile").len(),
        1,
        "the largest photo size only; the oversized file is never fetched"
    );
    assert_eq!(fake.calls("getFile")[0]["file_id"], "large");

    fake.message(OWNER, "private", "/undo");
    fake.message(OWNER, "private", "/undo");
    let sent = fake.wait_for("sendMessage", 4);
    assert_eq!(sent[2]["text"], format!("Undone: {path}, Inbox.md"));
    assert_eq!(sent[3]["text"], "Nothing to undo.");
    assert!(!fixture.vault.join(&path).exists());
    assert!(!std::fs::read_to_string(fixture.vault.join("Inbox.md"))
        .unwrap_or_default()
        .contains("Whiteboard"));
    stop.cancel();
    handle.join().unwrap().unwrap();
}

#[test]
fn undo_buttons_revert_only_the_latest_capture() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "unrestricted");
    let (stop, handle) = start(&fixture);
    fake.message(OWNER, "private", "buy milk");
    fake.message(OWNER, "private", "buy eggs");
    let sent = fake.wait_for("sendMessage", 2);
    let undo_button = |index: usize| {
        let button = &sent[index]["reply_markup"]["inline_keyboard"][0][0];
        assert_eq!(button["text"], "Undo", "{sent:?}");
        button["callback_data"].as_str().unwrap().to_string()
    };
    let (first, second) = (undo_button(0), undo_button(1));

    fake.press(OWNER, &first);
    let answers = fake.wait_for("answerCallbackQuery", 1);
    assert_eq!(answers[0]["text"], "Only the latest capture can be undone.");
    fake.press(OWNER, &second);
    let sent = fake.wait_for("sendMessage", 3);
    assert_eq!(sent[2]["text"], "Undone: Inbox.md");
    let inbox = std::fs::read_to_string(fixture.vault.join("Inbox.md")).unwrap();
    assert!(
        inbox.contains("buy milk") && !inbox.contains("buy eggs"),
        "{inbox}"
    );

    fake.press(OWNER, &second);
    let answers = fake.wait_for("answerCallbackQuery", 3);
    assert_eq!(answers[2]["text"], "This button has expired.");
    stop.cancel();
    handle.join().unwrap().unwrap();
}

#[test]
fn sync_alerts_reach_alert_users_of_the_wiki_only() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "readonly");
    // A variable only this test uses, so parallel tests cannot see it.
    std::env::set_var("TEST_ALERT_TELEGRAM_TOKEN", TOKEN);
    fixture
        .registry
        .set_telegram_bot(
            "TEST_ALERT_TELEGRAM_TOKEN".to_string(),
            fixture.config.api_base.clone(),
            false,
        )
        .unwrap();
    let alert = |wiki: &str| crate::alerts::SyncAlert {
        version: 1,
        event: "sync_conflicted".to_string(),
        severity: crate::alerts::AlertSeverity::Warning,
        job_id: "job-1".to_string(),
        wiki_id: wiki.to_string(),
        state: vulcan_sync::SyncJobState::Conflicted,
        category: None,
        retryable: false,
        reason: None,
        branch_pause: None,
        detail: None,
        wikis: Vec::new(),
        notice: crate::alerts::SyncNoticeFields::default(),
    };
    let config = fixture.registry.load().unwrap();
    let telegram = config.bot.telegram.clone().unwrap();
    assert!(
        crate::alert_delivery::telegram_alert_sink(&config).is_none(),
        "no user asked for alerts"
    );
    crate::alert_delivery::deliver_telegram(&fixture.registry, &telegram, &alert("notes")).unwrap();
    assert!(fake.calls("sendMessage").is_empty());

    let mut user = fixture.config.users[0].clone();
    user.alerts = true;
    fixture.registry.set_bot_user(user, false).unwrap();
    let config = fixture.registry.load().unwrap();
    assert!(crate::alert_delivery::telegram_alert_sink(&config).is_some());
    crate::alert_delivery::deliver_telegram(&fixture.registry, &telegram, &alert("other")).unwrap();
    assert!(fake.calls("sendMessage").is_empty(), "not the user's wiki");
    crate::alert_delivery::deliver_telegram(&fixture.registry, &telegram, &alert("notes")).unwrap();
    let sent = fake.calls("sendMessage");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["chat_id"], json!(OWNER));
    let text = sent[0]["text"].as_str().unwrap();
    assert!(
        text.starts_with("⚠️ Vulcan sync needs resolution\nWiki `notes`"),
        "{text}"
    );

    // A notice combining several wikis names only those the user may use.
    let mut combined = alert("notes");
    combined.event = "sync_failed".to_string();
    combined.state = vulcan_sync::SyncJobState::Failed;
    combined.wikis = vec!["notes".to_string(), "other".to_string()];
    crate::alert_delivery::deliver_telegram(&fixture.registry, &telegram, &combined).unwrap();
    let sent = fake.calls("sendMessage");
    assert_eq!(sent.len(), 2);
    let text = sent[1]["text"].as_str().unwrap();
    assert!(text.contains("Wiki `notes` sync failed"), "{text}");
    assert!(!text.contains("other"), "{text}");
}

#[test]
fn digests_arrive_once_a_day() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "unrestricted");
    let today = jiff::Timestamp::now()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date();
    std::fs::write(
        fixture.vault.join(".vulcan/config.toml"),
        "[tasks.reminders]\ntimezone = \"UTC\"\n",
    )
    .unwrap();
    std::fs::write(
        fixture.vault.join("Today.md"),
        format!("- [ ] Pay rent 📅 {today}\n"),
    )
    .unwrap();
    let mut user = fixture.config.users[0].clone();
    user.digest = Some("00:00".to_string());
    fixture.registry.set_bot_user(user, false).unwrap();

    let (stop, handle) = start(&fixture);
    let sent = fake.wait_for("sendMessage", 1);
    let text = sent[0]["text"].as_str().unwrap();
    assert!(
        text.starts_with("☀️ Today, ") && text.contains("Pay rent"),
        "{text}"
    );
    assert_eq!(
        sent[0]["reply_markup"]["inline_keyboard"][0][0]["text"],
        "Done: Pay rent"
    );
    let polls = fake.calls("getUpdates").len();
    fake.wait_for("getUpdates", polls + 5);
    stop.cancel();
    handle.join().unwrap().unwrap();

    // Neither a later cycle nor a restart sends it again the same day.
    let (stop, handle) = start(&fixture);
    let polls = fake.calls("getUpdates").len();
    fake.wait_for("getUpdates", polls + 5);
    stop.cancel();
    handle.join().unwrap().unwrap();
    assert_eq!(fake.calls("sendMessage").len(), 1);
}

#[test]
fn agenda_answers_for_the_day_asked() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "unrestricted");
    let tomorrow = jiff::Timestamp::now()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date()
        .tomorrow()
        .unwrap();
    std::fs::write(
        fixture.vault.join(".vulcan/config.toml"),
        "[tasks.reminders]\ntimezone = \"UTC\"\n",
    )
    .unwrap();
    std::fs::write(
        fixture.vault.join("Plans.md"),
        format!("- [ ] Dentist 📅 {tomorrow}\n"),
    )
    .unwrap();
    let (stop, handle) = start(&fixture);
    fake.message(OWNER, "private", "/agenda tomorrow");
    fake.message(OWNER, "private", "/agenda someday-ish");
    let sent = fake.wait_for("sendMessage", 2);
    stop.cancel();
    handle.join().unwrap().unwrap();

    let text = sent[0]["text"].as_str().unwrap();
    assert!(
        text.starts_with("📅 Tomorrow, ") && text.contains("Due tomorrow (1):\n• Dentist"),
        "{text}"
    );
    assert_eq!(
        sent[0]["reply_markup"]["inline_keyboard"][0][0]["text"],
        "Done: Dentist"
    );
    let unknown = sent[1]["text"].as_str().unwrap();
    assert!(unknown.starts_with("Which day is"), "{unknown}");
}

#[test]
fn replies_with_a_time_snooze_reminders_and_move_tasks() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "unrestricted");
    std::fs::write(
        fixture.vault.join(".vulcan/config.toml"),
        "[tasks.reminders]\ntimezone = \"UTC\"\n",
    )
    .unwrap();
    std::fs::write(
        fixture.vault.join("Calls.md"),
        format!(
            "- [ ] Call the bank ⏰ {}\n- [ ] Pay rent ⏰ {}\n",
            remind_at(-1),
            remind_at(-2)
        ),
    )
    .unwrap();
    let mut user = fixture.config.users[0].clone();
    user.reminders = true;
    fixture.registry.set_bot_user(user, false).unwrap();
    let (stop, handle) = start(&fixture);
    let sent = fake.wait_for("sendMessage", 2);
    let id_of = |title: &str| {
        let message = sent
            .iter()
            .position(|call| call["text"].as_str().unwrap().contains(title))
            .unwrap();
        sent_id(message)
    };
    let (bank, rent) = (id_of("Call the bank"), id_of("Pay rent"));

    // A reply that is not a time keeps the reminder open.
    fake.reply(OWNER, bank, "ok thanks");
    let sent = fake.wait_for("sendMessage", 3);
    assert_eq!(sent[2]["text"], CHAT_WHEN_HINT);
    fake.reply(OWNER, bank, "tomorrow 9:00");
    let edits = fake.wait_for("editMessageText", 1);
    assert_eq!(edits[0]["message_id"], json!(bank));
    let tomorrow = jiff::Timestamp::now()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date()
        .tomorrow()
        .unwrap();
    let calls = std::fs::read_to_string(fixture.vault.join("Calls.md")).unwrap();
    assert!(
        calls.contains(&format!("Call the bank ⏰ {tomorrow} 09:00")),
        "{calls}"
    );

    // Later… asks, and the answer to the question snoozes.
    let rent_buttons = fake.calls("sendMessage")[usize::try_from(rent - 99).unwrap()]
        ["reply_markup"]["inline_keyboard"][0]
        .clone();
    let later = rent_buttons
        .as_array()
        .unwrap()
        .iter()
        .find(|button| button["text"] == "Later…")
        .unwrap()["callback_data"]
        .as_str()
        .unwrap()
        .to_string();
    fake.press(OWNER, &later);
    let sent = fake.wait_for("sendMessage", 5);
    let prompt = sent
        .iter()
        .position(|call| call["reply_markup"]["force_reply"] == json!(true))
        .expect("a force-reply question");
    assert!(sent[prompt]["text"].as_str().unwrap().contains("Pay rent"));
    fake.reply(OWNER, sent_id(prompt), "in 3h");
    fake.wait_for("editMessageText", 2);
    let calls = std::fs::read_to_string(fixture.vault.join("Calls.md")).unwrap();
    assert!(!calls.contains(&remind_at(-2)), "{calls}");

    // A reply to a created task moves it.
    fake.message(OWNER, "private", "/task Renew passport tomorrow");
    let count = fake.calls("sendMessage").len() + 1;
    let sent = fake.wait_for("sendMessage", count);
    let created = sent.len() - 1;
    assert!(sent[created]["text"]
        .as_str()
        .unwrap()
        .starts_with("Task added: Renew passport"));
    fake.reply(OWNER, sent_id(created), "friday 10:00");
    let sent = fake.wait_for("sendMessage", count + 1);
    let moved = sent.last().unwrap()["text"].as_str().unwrap().to_string();
    assert!(moved.starts_with("Moved: Renew passport\n"), "{moved}");
    assert!(moved.contains("10:00"), "{moved}");
    stop.cancel();
    handle.join().unwrap().unwrap();
}

#[test]
fn hints_point_at_leftover_state_conflicts_and_stale_status() {
    let state = Path::new("/state");
    let status = |state: &str, last_poll_ms: i64| TelegramBotStatus {
        state: state.to_string(),
        bot_username: None,
        last_poll_ms: Some(last_poll_ms),
        last_error: None,
        handled_updates: 0,
        reminders_sent: 0,
        rejected_users: BTreeMap::new(),
        invalid_notes: BTreeMap::new(),
    };
    let user = TelegramBotUserSummary {
        telegram_id: 1,
        vaults: vec!["notes".to_string()],
        default_vault: None,
        profile: "agent".to_string(),
        reminders: true,
        alerts: false,
        digest: Some("10:00".to_string()),
    };
    let healthy = TelegramBotReport {
        configured: true,
        token_env: Some("TOKEN".to_string()),
        token_set: true,
        users: vec![user],
        status: Some(status("polling", 1_000_000)),
        reminders: BTreeMap::new(),
        transcription: None,
        hints: Vec::new(),
    };
    assert!(telegram_bot_hints(&healthy, 1_060_000, state).is_empty());

    // The bot moved to another host: this one has only its old state.
    let moved = TelegramBotReport {
        configured: false,
        token_env: None,
        token_set: false,
        users: Vec::new(),
        reminders: BTreeMap::from([("open".to_string(), 2)]),
        ..healthy.clone()
    };
    let hints = telegram_bot_hints(&moved, 1_060_000, state);
    assert_eq!(hints.len(), 1, "{hints:?}");
    assert!(hints[0].contains("leftover"), "{hints:?}");
    assert!(hints[0].contains("telegram-bot.json"), "{hints:?}");
    let never_ran = TelegramBotReport {
        status: None,
        reminders: BTreeMap::new(),
        ..moved
    };
    assert!(telegram_bot_hints(&never_ran, 1_060_000, state).is_empty());

    let conflict = TelegramBotReport {
        status: Some(status("conflict", 1_000_000)),
        ..healthy.clone()
    };
    let hints = telegram_bot_hints(&conflict, 1_060_000, state);
    assert!(hints[0].contains("clear-telegram-bot"), "{hints:?}");

    let hints = telegram_bot_hints(&healthy, 1_000_000 + 11 * 60 * 1000, state);
    assert!(hints[0].contains("not running"), "{hints:?}");

    let mut invalid = status("polling", 1_000_000);
    invalid.invalid_notes = BTreeMap::from([("mimir".to_string(), 2)]);
    let invalid = TelegramBotReport {
        status: Some(invalid),
        ..healthy.clone()
    };
    assert_eq!(
        telegram_bot_hints(&invalid, 1_060_000, state),
        ["mimir has 2 mdbase validation problems; run `vulcan mdbase validate` in that vault to list them."]
    );

    let unset = TelegramBotReport {
        token_set: false,
        users: Vec::new(),
        ..healthy
    };
    let hints = telegram_bot_hints(&unset, 1_060_000, state);
    assert!(hints[0].contains("TOKEN"), "{hints:?}");
    assert!(hints[1].contains("set-bot-user"), "{hints:?}");
}

#[test]
fn voice_messages_are_transcribed_beside_the_recording() {
    let fake = Fake::default();
    let base = serve(&fake);
    let fixture = fixture(&base, None, "unrestricted");
    let transcription = |key_env: &str| crate::registry::DaemonTranscriptionConfig {
        base_url: format!("{base}/v1"),
        model: "whisper-1".to_string(),
        api_key_env: Some(key_env.to_string()),
        language: Some("en".to_string()),
    };
    std::env::set_var("TEST_TRANSCRIPTION_KEY", "transcription-key");
    std::env::set_var("TEST_TRANSCRIPTION_WRONG_KEY", "wrong");
    fixture
        .registry
        .set_transcription(transcription("TEST_TRANSCRIPTION_KEY"), false)
        .unwrap();
    let voice = |id: i64| {
        json!({
            "message": {
                "message_id": id,
                "chat": { "id": OWNER, "type": "private" },
                "from": { "id": OWNER, "is_bot": false },
                "voice": { "file_id": format!("voice{id}"), "file_size": 10 },
            }
        })
    };
    fake.push(voice(1));
    let (stop, handle) = start(&fixture);
    let sent = fake.wait_for("sendMessage", 1);
    let reply = sent[0]["text"].as_str().unwrap();
    assert!(
        reply.ends_with("\nTranscript: Buy milk and eggs."),
        "{reply}"
    );
    let inbox = std::fs::read_to_string(fixture.vault.join("Inbox.md")).unwrap();
    assert!(
        inbox.contains("- Buy milk and eggs. ![[Attachments/voice-"),
        "{inbox}"
    );

    // A rejected key still saves the recording, and says why.
    fixture
        .registry
        .set_transcription(transcription("TEST_TRANSCRIPTION_WRONG_KEY"), false)
        .unwrap();
    fake.push(voice(2));
    let sent = fake.wait_for("sendMessage", 2);
    let reply = sent[1]["text"].as_str().unwrap();
    assert!(reply.starts_with("Saved Attachments/voice-"), "{reply}");
    assert!(
        reply.ends_with(
            "Not transcribed: the service answered 401 Unauthorized: Incorrect API key provided"
        ),
        "{reply}"
    );
    assert!(
        !reply.contains("wrong") && !reply.contains("127.0.0.1"),
        "{reply}"
    );
    stop.cancel();
    handle.join().unwrap().unwrap();

    let report = telegram_bot_report(&fixture.registry.load().unwrap(), &fixture.state).unwrap();
    let summary = report.transcription.unwrap();
    assert_eq!(summary.model, "whisper-1");
    assert!(summary.api_key_set);
}

#[test]
fn hub_posts_reach_the_mapped_person_and_replies_become_posts() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "unrestricted");
    std::fs::write(
        fixture.vault.join(".vulcan/config.toml"),
        "[hub]\nenabled = true\n\n[hub.topics.general]\ndescription = \"All.\"\n\n\
         [hub.humans.eric]\ndelivery = [\"web\", \"telegram\"]\n\n[hub.humans.bob]\n",
    )
    .unwrap();
    let mut user = fixture.config.users[0].clone();
    user.hub_human = Some("eric".to_string());
    fixture.registry.set_bot_user(user, false).unwrap();
    let paths = VaultPaths::new(&fixture.vault);
    let hub = || vulcan_app::hub::Hub::open(&paths, &load_vault_config(&paths).config.hub).unwrap();
    // Something from before the bot started is not replayed.
    hub()
        .post(
            &vulcan_app::hub::HubCaller::human("bob"),
            &vulcan_app::hub::PostRequest {
                to: Some("human:eric".parse().unwrap()),
                title: Some("Old".to_string()),
                body: "Yesterday's news.".to_string(),
                ..vulcan_app::hub::PostRequest::default()
            },
            jiff::Timestamp::now(),
        )
        .unwrap();

    let (stop, handle) = start(&fixture);
    // Let the first round settle at the hub's end.
    fake.wait_for("getUpdates", 2);
    // A poll after that one starts after a whole round delivered the hub.
    fake.wait_for("getUpdates", 3);
    let asked = hub()
        .post(
            &vulcan_app::hub::HubCaller::human("bob"),
            &vulcan_app::hub::PostRequest {
                to: Some("human:eric".parse().unwrap()),
                title: Some("Release".to_string()),
                body: "Merge it?".to_string(),
                kind: Some("question".to_string()),
                expects_reply: true,
                ..vulcan_app::hub::PostRequest::default()
            },
            jiff::Timestamp::now(),
        )
        .unwrap();
    let sent = fake.wait_for("sendMessage", 2);
    // The first round says what was waiting instead of replaying it.
    let notice = sent[0]["text"].as_str().unwrap();
    assert!(notice.contains("1 unread: /inbox"), "{notice}");
    let text = sent[1]["text"].as_str().unwrap();
    assert!(text.contains("Merge it?"), "{text}");
    assert!(text.contains("Release"), "{text}");
    // A question to the person notifies.
    assert!(sent[1].get("disable_notification").is_none(), "{}", sent[1]);
    assert!(!texts_to(&sent, OWNER)
        .iter()
        .any(|text| text.contains("Yesterday")));

    fake.reply(OWNER, sent_id(1), "Yes, go ahead.");
    // Posted: acknowledged with a reaction on the person's message.
    let reaction = fake.wait_for("setMessageReaction", 1);
    assert_eq!(reaction[0]["message_id"], 1);
    assert_eq!(reaction[0]["reaction"][0]["emoji"], "👍");
    stop.cancel();
    handle.join().unwrap().unwrap();

    // Read as the person: to the asker a reply that answers stays hidden
    // until its 5-second Undo has passed.
    let page = hub()
        .thread(
            &vulcan_app::hub::HubCaller::human_via("eric", "telegram"),
            &asked.thread.id,
            None,
            10,
            jiff::Timestamp::now(),
        )
        .unwrap();
    let reply = page.posts.last().unwrap();
    assert_eq!(reply.body, "Yes, go ahead.");
    assert_eq!(reply.reply_to.as_deref(), Some(asked.post.id.as_str()));
    assert_eq!(reply.sender.human.as_deref(), Some("eric"));
    // The person's own reply is not delivered back to them.
    assert_eq!(fake.calls("sendMessage").len(), 2);
}

/// Hub kinds the person routes to the notification pipeline skip the bot
/// (`docs/design/notifications.md` §8); the others still come here.
#[test]
fn hub_kinds_routed_to_the_pipeline_skip_telegram() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "unrestricted");
    std::fs::write(
        fixture.vault.join(".vulcan/config.toml"),
        "[notifications.people.eric]\nemail = \"eric@example.org\"\n\n\
         [notifications.people.eric.routes]\nmessage = [\"email\"]\n\n\
         [hub]\nenabled = true\n\n[hub.humans.eric]\ndelivery = [\"telegram\"]\n\n[hub.humans.bob]\n",
    )
    .unwrap();
    let mut user = fixture.config.users[0].clone();
    user.hub_human = Some("eric".to_string());
    fixture.registry.set_bot_user(user, false).unwrap();
    let paths = VaultPaths::new(&fixture.vault);
    let hub = || vulcan_app::hub::Hub::open(&paths, &load_vault_config(&paths).config.hub).unwrap();
    let bob = vulcan_app::hub::HubCaller::human("bob");
    let (stop, handle) = start(&fixture);
    fake.wait_for("getUpdates", 2);
    hub()
        .post(
            &bob,
            &vulcan_app::hub::PostRequest {
                to: Some("human:eric".parse().unwrap()),
                title: Some("Lunch".to_string()),
                body: "Pizza today?".to_string(),
                ..vulcan_app::hub::PostRequest::default()
            },
            jiff::Timestamp::now(),
        )
        .unwrap();
    hub()
        .ask(
            &bob,
            &vulcan_app::hub::AskRequest {
                to: Some("human:eric".parse().unwrap()),
                kind: Some(vulcan_app::hub::AskType::Question),
                title: "Which room?".to_string(),
                ..vulcan_app::hub::AskRequest::default()
            },
            jiff::Timestamp::now(),
        )
        .unwrap();
    let sent = fake.wait_for("sendMessage", 1);
    let text = sent[0]["text"].as_str().unwrap();
    assert!(text.contains("Which room?"), "{text}");
    assert!(!text.contains("Pizza"), "{text}");
    stop.cancel();
    handle.join().unwrap().unwrap();
    assert!(fake
        .calls("sendMessage")
        .iter()
        .all(|message| !message["text"]
            .as_str()
            .unwrap_or_default()
            .contains("Pizza")));
}

#[test]
#[allow(clippy::too_many_lines)] // one card's degradations in turn
fn cards_open_the_web_app_and_are_resent_without_a_refused_button() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "unrestricted");
    std::fs::write(
        fixture.vault.join(".vulcan/config.toml"),
        "[hub]\nenabled = true\n\n[hub.humans.eric]\ndelivery = [\"telegram\"]\n\n[hub.humans.bob]\n",
    )
    .unwrap();
    fixture
        .registry
        .add_mcp_remote(
            crate::mcp_remote::AddMcpRemoteRequest {
                id: crate::mcp_remote::McpRemoteId::parse("notes-remote").unwrap(),
                bind: "127.0.0.1:18765".to_string(),
                public_url: "https://hub.example/mcp".to_string(),
                authentication: crate::mcp_remote::McpRemoteAuthentication::IndieAuth {
                    identity: "https://eric.example/".to_string(),
                },
                vaults: vec![crate::mcp_remote::McpRemoteVault {
                    wiki_id: WikiId::parse("notes").unwrap(),
                    ceiling_profile: "unrestricted".to_string(),
                    default_profile: "readonly".to_string(),
                }],
                redirect_hosts: Vec::new(),
            },
            false,
        )
        .unwrap();
    let mut user = fixture.config.users[0].clone();
    user.hub_human = Some("eric".to_string());
    fixture.registry.set_bot_user(user, false).unwrap();
    let paths = VaultPaths::new(&fixture.vault);
    let hub = || vulcan_app::hub::Hub::open(&paths, &load_vault_config(&paths).config.hub).unwrap();
    let bob = vulcan_app::hub::HubCaller::human("bob");
    let say = |body: &str| {
        hub()
            .post(
                &bob,
                &vulcan_app::hub::PostRequest {
                    to: Some("human:eric".parse().unwrap()),
                    title: Some("Deploy".to_string()),
                    body: body.to_string(),
                    ..vulcan_app::hub::PostRequest::default()
                },
                jiff::Timestamp::now(),
            )
            .unwrap()
    };
    let (stop, handle) = start(&fixture);
    fake.wait_for("getUpdates", 2);
    let first = say("See [the log](https://ci.example/run/1) and **ship** it.");
    let sent = fake.wait_for("sendMessage", 1);
    let text = sent[0]["text"].as_str().unwrap();
    assert!(
        text.contains("Thread: Deploy\nSee the log (ci.example) and ship it."),
        "{text}"
    );
    assert!(!text.contains("Reply to this message"), "{text}");
    let entities = sent[0]["entities"].as_array().unwrap();
    assert!(
        entities
            .iter()
            .any(|entity| entity["type"] == "text_link"
                && entity["url"] == "https://ci.example/run/1")
    );
    let open = sent[0]["reply_markup"]["inline_keyboard"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|row| row.as_array().cloned().unwrap_or_default())
        .find(|button| button["text"] == "Open ↗")
        .expect("an Open button");
    assert_eq!(
        open["url"],
        format!(
            "https://hub.example/mcp/app/notes/hub/post/{}",
            first.post.id
        )
    );

    // Refused for its button, the card comes again without it.
    fake.0.lock().unwrap().refuse_link_buttons = true;
    say("Second.");
    let sent = fake.wait_for("sendMessage", 3);
    assert!(sent[2]["text"].as_str().unwrap().contains("Second."));
    let labels: Vec<_> = sent[2]["reply_markup"]["inline_keyboard"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|row| row.as_array().cloned().unwrap_or_default())
        .map(|button| button["text"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(labels, ["🔕 Mute", "⏰ Remind me"]);

    // A card refused however it is sent is dropped; later posts still come.
    {
        let mut state = fake.0.lock().unwrap();
        state.refuse_link_buttons = false;
        state.refuse_text = Some("Poison".to_string());
    }
    say("Poison.");
    say("After.");
    let sent = fake.wait_for("sendMessage", 7);
    assert!(sent[3..6]
        .iter()
        .all(|message| message["text"].as_str().unwrap().contains("Poison")));
    assert!(sent[6]["text"].as_str().unwrap().contains("After."));
    stop.cancel();
    handle.join().unwrap().unwrap();
}

/// The callback data of a sent message's button whose label starts with
/// `label`.
fn button(message: &Value, label: &str) -> String {
    message["reply_markup"]["inline_keyboard"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|row| row.as_array().cloned().unwrap_or_default())
        .find(|button| {
            button["text"]
                .as_str()
                .unwrap_or_default()
                .starts_with(label)
        })
        .unwrap_or_else(|| panic!("no button `{label}` in {message}"))["callback_data"]
        .as_str()
        .unwrap()
        .to_string()
}

/// Wait until a `method` call satisfies `matches`, and return it.
fn wait_until(fake: &Fake, method: &str, matches: impl Fn(&Value) -> bool) -> Value {
    let start = Instant::now();
    loop {
        if let Some(call) = fake.calls(method).into_iter().find(|call| matches(call)) {
            return call;
        }
        assert!(
            start.elapsed() < vulcan_test_support::patient(Duration::from_secs(30)),
            "timed out waiting for {method}; got {:?}",
            fake.calls(method)
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn text_of(call: &Value) -> &str {
    call["text"].as_str().unwrap_or_default()
}

#[test]
#[allow(clippy::too_many_lines)] // one ask story, end to end
fn ask_cards_answer_at_once_take_back_and_shrink_once_settled() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "unrestricted");
    std::fs::write(
        fixture.vault.join(".vulcan/config.toml"),
        "[hub]\nenabled = true\n\n[hub.humans.eric]\ndelivery = [\"telegram\"]\n\n[hub.humans.bob]\n",
    )
    .unwrap();
    let mut user = fixture.config.users[0].clone();
    user.hub_human = Some("eric".to_string());
    fixture.registry.set_bot_user(user, false).unwrap();
    let paths = VaultPaths::new(&fixture.vault);
    let hub = || vulcan_app::hub::Hub::open(&paths, &load_vault_config(&paths).config.hub).unwrap();
    let bob = vulcan_app::hub::HubCaller::human("bob");
    let (stop, handle) = start(&fixture);
    fake.wait_for("getUpdates", 2);

    let asked = hub()
        .ask(
            &bob,
            &vulcan_app::hub::AskRequest {
                to: Some("human:eric".parse().unwrap()),
                kind: Some(vulcan_app::hub::AskType::Decision),
                title: "Ship the release today?".to_string(),
                body: "CI is green on main.".to_string(),
                choices: vec!["Ship".to_string(), "Wait a day".to_string()],
                ..vulcan_app::hub::AskRequest::default()
            },
            jiff::Timestamp::now(),
        )
        .unwrap()
        .ask;
    let sent = fake.wait_for("sendMessage", 1);
    let card = text_of(&sent[0]);
    assert!(card.starts_with("🔀 Decision · notes · bob"), "{card}");
    assert!(card.contains("Ship the release today?"), "{card}");
    assert!(card.contains("waits for you"), "{card}");
    // An ask to the person sounds.
    assert!(sent[0].get("disable_notification").is_none(), "{}", sent[0]);
    // One choice per row, then Snooze.
    let rows = sent[0]["reply_markup"]["inline_keyboard"]
        .as_array()
        .unwrap();
    assert_eq!(rows[0][0]["text"], "→ Ship");
    assert_eq!(rows[1][0]["text"], "→ Wait a day");
    assert_eq!(rows[2][0]["text"], "⏰ Snooze 1 h");
    // The pinned list counts it.
    let pinned = fake.wait_for("needsMe", 1);
    assert!(
        text_of(&pinned[0]).starts_with("📌 Needs me (1)"),
        "{}",
        pinned[0]
    );
    let pin = fake.wait_for("pinChatMessage", 1);
    assert_eq!(pin[0]["message_id"], NEEDS_ME_IDS + 1);

    // A tap answers at once, with Undo; Undo brings the ask back.
    fake.press(OWNER, &button(&sent[0], "→ Ship"));
    let answered = wait_until(&fake, "editMessageText", |edit| {
        text_of(edit).starts_with("✅ Ship")
    });
    // As the person: inside the Undo window the asker still sees pending.
    let eric = vulcan_app::hub::HubCaller::human_via("eric", "telegram");
    let state = || {
        hub()
            .ask_detail(&eric, &asked.id, jiff::Timestamp::now())
            .unwrap()
            .state
    };
    assert_eq!(state(), "answered");
    fake.press(OWNER, &button(&answered, "↩ Undo"));
    let back = wait_until(&fake, "editMessageText", |edit| {
        text_of(edit).contains("Ship the release") && !text_of(edit).starts_with('✅')
    });
    assert_eq!(state(), "pending");
    let toasts = fake.wait_for("answerCallbackQuery", 2);
    assert_eq!(toasts[1]["text"], "Answer taken back.");

    // Tapped again and left alone, the card shrinks to one line once the
    // answer can no longer be taken back, and the pinned list empties.
    fake.press(OWNER, &button(&back, "→ Wait a day"));
    let settled = wait_until(&fake, "editMessageText", |edit| {
        text_of(edit).starts_with("✅ Wait a day · you, via telegram")
    });
    assert!(
        text_of(&settled).contains("Thread: Ship the release"),
        "{settled}"
    );
    wait_until(&fake, "unpinChatMessage", |_| true);
    let posts = hub()
        .thread(&bob, &asked.thread, None, 10, jiff::Timestamp::now())
        .unwrap()
        .posts;
    assert_eq!(posts.len(), 3, "the ask, the answer taken back, the answer");
    assert_eq!(posts[2].body, "Answered “Wait a day”");
    assert_eq!(posts[2].sender.human.as_deref(), Some("eric"));
    assert!(posts[1].answer_retracted);

    // A tap on a card of a settled ask says what was recorded.
    fake.press(OWNER, &button(&sent[0], "→ Ship"));
    let toasts = fake.wait_for("answerCallbackQuery", 4);
    assert!(
        toasts[3]["text"].as_str().unwrap().contains("Wait a day"),
        "{}",
        toasts[3]
    );
    stop.cancel();
    handle.join().unwrap().unwrap();
}

/// A pinned list the person deleted is sent again, not edited in vain.
#[test]
fn a_deleted_needs_me_list_is_sent_again() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "unrestricted");
    std::fs::write(
        fixture.vault.join(".vulcan/config.toml"),
        "[hub]\nenabled = true\n\n[hub.humans.eric]\ndelivery = [\"telegram\"]\n\n[hub.humans.bob]\n",
    )
    .unwrap();
    let mut user = fixture.config.users[0].clone();
    user.hub_human = Some("eric".to_string());
    fixture.registry.set_bot_user(user, false).unwrap();
    let paths = VaultPaths::new(&fixture.vault);
    let hub = || vulcan_app::hub::Hub::open(&paths, &load_vault_config(&paths).config.hub).unwrap();
    let bob = vulcan_app::hub::HubCaller::human("bob");
    let ask = |title: &str| vulcan_app::hub::AskRequest {
        to: Some("human:eric".parse().unwrap()),
        kind: Some(vulcan_app::hub::AskType::Question),
        title: title.to_string(),
        ..vulcan_app::hub::AskRequest::default()
    };
    let (stop, handle) = start(&fixture);
    fake.wait_for("getUpdates", 2);
    hub()
        .ask(&bob, &ask("First?"), jiff::Timestamp::now())
        .unwrap();
    wait_until(&fake, "needsMe", |list| {
        text_of(list).starts_with("📌 Needs me (1)")
    });
    fake.0.lock().unwrap().deleted.push(NEEDS_ME_IDS + 1);
    hub()
        .ask(&bob, &ask("Second?"), jiff::Timestamp::now())
        .unwrap();
    wait_until(&fake, "needsMe", |list| {
        text_of(list).starts_with("📌 Needs me (2)")
    });
    let pins = fake.wait_for("pinChatMessage", 2);
    assert_eq!(pins[1]["message_id"], NEEDS_ME_IDS + 2);
    stop.cancel();
    handle.join().unwrap().unwrap();
}

#[test]
#[allow(clippy::too_many_lines)] // one permission story, end to end
fn permission_cards_show_their_scope_snooze_and_list_with_asks() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "unrestricted");
    std::fs::write(
        fixture.vault.join(".vulcan/config.toml"),
        "[hub]\nenabled = true\n\n[hub.humans.eric]\ndelivery = [\"telegram\"]\n",
    )
    .unwrap();
    let mut user = fixture.config.users[0].clone();
    user.hub_human = Some("eric".to_string());
    // Quiet all day: only an urgent ask sounds.
    user.quiet_hours = Some("00:00-23:59".to_string());
    fixture.registry.set_bot_user(user, false).unwrap();
    let paths = VaultPaths::new(&fixture.vault);
    let hub = || vulcan_app::hub::Hub::open(&paths, &load_vault_config(&paths).config.hub).unwrap();
    let agent = vulcan_app::hub::HubCaller {
        grant_key: "01AGENT".to_string(),
        grant_name: "agent@box".to_string(),
        session: None,
        human: None,
        access: vulcan_core::HubGrant::from_config(&vulcan_core::HubPermissionConfig::everything()),
        read_paths: None,
        read_profiles: Vec::new(),
        read_hooked: false,
    };
    let (stop, handle) = start(&fixture);
    fake.wait_for("getUpdates", 2);

    let mut request = vulcan_app::hub::AskRequest {
        to: Some("human:eric".parse().unwrap()),
        kind: Some(vulcan_app::hub::AskType::Permission),
        title: "Push the resolver fix?".to_string(),
        body: "Tests pass locally.".to_string(),
        scope: Some(vulcan_app::hub::AskScope {
            action: "git push origin main".to_string(),
            target: Some("forge.example:eric/vulcan".to_string()),
            cost: None,
        }),
        priority: vulcan_app::hub::Priority::Urgent,
        ..vulcan_app::hub::AskRequest::default()
    };
    let urgent = hub()
        .ask(&agent, &request, jiff::Timestamp::now())
        .unwrap()
        .ask;
    let sent = fake.wait_for("sendMessage", 1);
    let card = text_of(&sent[0]);
    assert!(
        card.starts_with("🔐 Permission · notes · agent@box"),
        "{card}"
    );
    let scope = "ACTION  git push origin main\nTARGET  forge.example:eric/vulcan";
    let offset =
        card.encode_utf16().count() - card[card.find(scope).unwrap()..].encode_utf16().count();
    assert!(
        sent[0]["entities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entity| entity["type"] == "pre"
                && entity["offset"] == offset
                && entity["length"] == scope.encode_utf16().count()),
        "{}",
        sent[0]
    );
    // Urgent: it passes quiet hours.
    assert!(sent[0].get("disable_notification").is_none(), "{}", sent[0]);
    assert_eq!(
        sent[0]["reply_markup"]["inline_keyboard"][0][0]["text"],
        "✅ Allow"
    );
    assert_eq!(
        sent[0]["reply_markup"]["inline_keyboard"][1][0]["text"],
        "⛔ Deny"
    );
    // Not urgent: quiet hours keep it silent.
    request.priority = vulcan_app::hub::Priority::Normal;
    request.title = "Delete the old branch?".to_string();
    hub().ask(&agent, &request, jiff::Timestamp::now()).unwrap();
    let sent = fake.wait_for("sendMessage", 2);
    let midnight = jiff::Zoned::now().time() >= jiff::civil::time(23, 59, 0, 0);
    if !midnight {
        assert_eq!(sent[1]["disable_notification"], true, "{}", sent[1]);
    }

    // Snooze: the card shrinks now and comes back in an hour.
    fake.press(OWNER, &button(&sent[0], "⏰ Snooze 1 h"));
    wait_until(&fake, "editMessageText", |edit| {
        text_of(edit).starts_with("⏰ Snoozed for 1 h")
    });
    let toasts = fake.wait_for("answerCallbackQuery", 1);
    assert!(
        toasts[0]["text"]
            .as_str()
            .unwrap()
            .starts_with("I'll send it again at"),
        "{}",
        toasts[0]
    );
    vulcan_app::chat::state::ChatStateStore::open(&fixture.state)
        .unwrap()
        .put_hub_reminder(
            "telegram",
            OWNER,
            2,
            "notes",
            &urgent.thread,
            urgent.position,
            0,
        )
        .unwrap();
    let sent = fake.wait_for("sendMessage", 3);
    assert!(
        text_of(&sent[2]).starts_with("⏰ Reminder · 🔐 Permission"),
        "{}",
        sent[2]
    );

    // /asks lists both, with a button that sends a card again.
    fake.message(OWNER, "private", "/asks");
    let lists = wait_until(&fake, "needsMe", |list| {
        text_of(list).starts_with("📌 Needs me (2)")
    });
    assert!(
        text_of(&lists).contains("Push the resolver fix?"),
        "{lists}"
    );
    fake.press(OWNER, &button(&lists, "🔐 Delete the old branch?"));
    let sent = fake.wait_for("sendMessage", 4);
    assert!(
        text_of(&sent[3]).contains("Delete the old branch?"),
        "{}",
        sent[3]
    );

    // Withdrawn by its asker, the card shrinks to one line.
    hub()
        .withdraw_ask(
            &agent,
            &urgent.id,
            Some("pushed by CI"),
            jiff::Timestamp::now(),
        )
        .unwrap();
    wait_until(&fake, "editMessageText", |edit| {
        text_of(edit).starts_with("↩ Withdrawn: pushed by CI")
    });
    stop.cancel();
    handle.join().unwrap().unwrap();
}

#[test]
#[allow(clippy::too_many_lines)] // one delivery story, end to end
fn hub_delivery_buzzes_for_the_person_and_mutes_reminds_and_keeps_quiet() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "unrestricted");
    std::fs::write(
        fixture.vault.join(".vulcan/config.toml"),
        "[hub]\nenabled = true\n\n[hub.topics.general]\ndescription = \"All.\"\n\n\
         [hub.humans.eric]\ndelivery = [\"telegram\"]\n\n[hub.humans.bob]\n",
    )
    .unwrap();
    let mut user = fixture.config.users[0].clone();
    user.hub_human = Some("eric".to_string());
    fixture.registry.set_bot_user(user.clone(), false).unwrap();
    let paths = VaultPaths::new(&fixture.vault);
    let hub = || vulcan_app::hub::Hub::open(&paths, &load_vault_config(&paths).config.hub).unwrap();
    let bob = vulcan_app::hub::HubCaller::human("bob");
    let eric = vulcan_app::hub::HubCaller::human("eric");
    let now = jiff::Timestamp::now;
    hub()
        .subscribe(
            &eric,
            &vulcan_app::hub::SubscribeRequest {
                topics: vec!["general".to_string()],
                ..vulcan_app::hub::SubscribeRequest::default()
            },
            now(),
        )
        .unwrap();
    let post = |request: vulcan_app::hub::PostRequest| hub().post(&bob, &request, now()).unwrap();
    let to = |address: &str, body: &str| vulcan_app::hub::PostRequest {
        to: Some(address.parse().unwrap()),
        body: body.to_string(),
        ..vulcan_app::hub::PostRequest::default()
    };

    let (stop, handle) = start(&fixture);
    fake.wait_for("getUpdates", 2);
    // A poll after that one starts after a whole round delivered the hub.
    fake.wait_for("getUpdates", 3);
    // Nothing was waiting, so there is no notice.
    assert!(fake.calls("sendMessage").is_empty());

    // A topic post Eric is not part of arrives without a notification,
    // with Mute and Remind me.
    let fyi = post(to("topic:general", "FYI: the build is slow."));
    let sent = fake.wait_for("sendMessage", 1);
    assert_eq!(sent[0]["disable_notification"], true, "{}", sent[0]);
    fake.press(OWNER, &button(&sent[0], "🔕 Mute"));
    let sent = fake.wait_for("sendMessage", 2);
    assert!(sent[1]["text"]
        .as_str()
        .unwrap()
        .starts_with("Mute for 7 days?"));
    fake.press(OWNER, &button(&sent[1], "This thread"));
    let toasts = fake.wait_for("answerCallbackQuery", 2);
    assert!(
        toasts[1]["text"]
            .as_str()
            .unwrap()
            .starts_with("Muted for 7 days"),
        "{}",
        toasts[1]
    );
    // The muted thread's next post is not delivered; a direct question is,
    // and it notifies.
    post(vulcan_app::hub::PostRequest {
        thread: Some(fyi.thread.id.clone()),
        body: "Still slow.".to_string(),
        ..vulcan_app::hub::PostRequest::default()
    });
    let asked = post(vulcan_app::hub::PostRequest {
        expects_reply: true,
        ..to("human:eric", "Can you look at it?")
    });
    let sent = fake.wait_for("sendMessage", 3);
    assert!(sent[2]["text"].as_str().unwrap().contains("Can you look"));
    assert!(sent[2].get("disable_notification").is_none());
    assert!(!texts_to(&sent, OWNER)
        .iter()
        .any(|text| text.contains("Still slow")));

    // /unmute lists the mute; its button lifts it.
    fake.message(OWNER, "private", "/unmute");
    let sent = fake.wait_for("sendMessage", 4);
    fake.press(OWNER, &button(&sent[3], "🔔 thread"));
    let toasts = fake.wait_for("answerCallbackQuery", 3);
    assert_eq!(toasts[2]["text"], "Unmuted.");

    // The question is an ask: Snooze sends it again in an hour, and the
    // card it sat on shrinks at once.
    fake.press(OWNER, &button(&sent[2], "⏰ Snooze 1 h"));
    let toasts = fake.wait_for("answerCallbackQuery", 4);
    assert!(
        toasts[3]["text"]
            .as_str()
            .unwrap()
            .starts_with("I'll send it again at"),
        "{}",
        toasts[3]
    );
    // Once due (moved forward here), the ask comes again.
    vulcan_app::chat::state::ChatStateStore::open(&fixture.state)
        .unwrap()
        .put_hub_reminder(
            "telegram",
            OWNER,
            2,
            "notes",
            &asked.thread.id,
            asked.post.position,
            0,
        )
        .unwrap();
    let sent = fake.wait_for("sendMessage", 5);
    let again = sent[4]["text"].as_str().unwrap();
    assert!(again.starts_with("⏰ Reminder · ❓ Question"), "{again}");
    assert!(again.contains("Can you look"), "{again}");
    let edits = fake.wait_for("editMessageText", 1);
    assert!(edits
        .iter()
        .any(|edit| edit["message_id"] == 2 && edit["text"].as_str().unwrap().contains("Snoozed")));

    // Quiet hours: a direct post arrives silently, an urgent one buzzes.
    let mut quiet = user;
    quiet.quiet_hours = Some("00:00-23:59".to_string());
    fixture.registry.set_bot_user(quiet, false).unwrap();
    // Past the registry's 500 ms snapshot reuse, so the bot reads the change.
    std::thread::sleep(Duration::from_millis(600));
    post(to("human:eric", "Lunch?"));
    let sent = fake.wait_for("sendMessage", 6);
    assert!(sent[5]["text"].as_str().unwrap().contains("Lunch?"));
    let midnight = jiff::Zoned::now().time() >= jiff::civil::time(23, 59, 0, 0);
    if !midnight {
        assert_eq!(sent[5]["disable_notification"], true, "{}", sent[5]);
    }
    post(vulcan_app::hub::PostRequest {
        priority: vulcan_app::hub::Priority::Urgent,
        ..to("human:eric", "The server is down.")
    });
    let sent = fake.wait_for("sendMessage", 7);
    assert!(sent[6]["text"].as_str().unwrap().contains("server is down"));
    assert!(sent[6].get("disable_notification").is_none(), "{}", sent[6]);
    stop.cancel();
    handle.join().unwrap().unwrap();
}

#[test]
fn the_bot_acts_for_a_declared_person_within_both_profiles_and_only_on_local_hubs() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "capture");
    let write = |extra: &str| {
        std::fs::write(
            fixture.vault.join(".vulcan/config.toml"),
            format!(
                "[permissions.profiles.capture]\nread = {{ allow = [\"folder:Inbox/**\"] }}\n\
                 hub = {{ access = \"post\", topics = [\"general\"], address = [\"owner\"] }}\n\n\
                 [hub]\nenabled = true\n\n[hub.topics.general]\ndescription = \"All.\"\n\n\
                 [hub.topics.ops]\ndescription = \"Ops.\"\n\n[hub.humans.eric]\n{extra}"
            ),
        )
        .unwrap();
    };
    write("");
    std::fs::write(
        fixture.vault.join(".vulcan/config.local.toml"),
        "[permissions.profiles.capture]\nread = { allow = [\"folder:Inbox/**\"] }\n\
         hub = { access = \"post\", topics = [\"general\"], address = [\"owner\"] }\n",
    )
    .unwrap();
    let paths = VaultPaths::new(&fixture.vault);
    let wiki = fixture.registry.load().unwrap().vaults.remove(0);
    let user = fixture.config.users[0].clone();
    let caller = |human: &str| {
        let config = load_vault_config(&paths).config.hub;
        super::hub::hub_caller(&paths, &config, &wiki, &user, human)
    };

    let eric = caller("eric").unwrap();
    assert!(eric.access.topics.allows("general") && !eric.access.topics.allows("ops"));
    assert!(eric
        .read_paths
        .as_ref()
        .is_some_and(|paths| !paths.is_allowed("Garden.md")));
    assert!(caller("mallory").unwrap_err().contains("not a person"));

    std::fs::write(
        fixture.vault.join(".vulcan/config.local.toml"),
        "[permissions.profiles.capture]\nread = { allow = [\"folder:Inbox/**\"] }\n\
         hub = { access = \"post\", topics = [\"general\"], address = [\"owner\"] }\n\n\
         [hub.remote]\nurl = \"https://hub.example/mcp\"\ntoken_env = \"HUB_TOKEN\"\n",
    )
    .unwrap();
    assert!(caller("eric").unwrap_err().contains("another device"));
}

#[test]
fn replies_the_bot_cannot_place_and_command_captions_are_refused_not_captured() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "unrestricted");
    ChatStateStore::open(&fixture.state)
        .unwrap()
        .set_reply_target(
            PLATFORM,
            OWNER,
            700,
            "notes",
            &ChatReplyTarget::HubPost {
                thread: "01THREAD".to_string(),
                post: "01POST".to_string(),
            },
            vulcan_core::current_utc_timestamp_ms(),
        )
        .unwrap();
    // An answer to a bot message whose target is gone (expired, or kept on
    // another device).
    fake.reply(OWNER, 555, "Yes, ship it.");
    // A file sent to a hub thread by someone who is no hub person.
    fake.push(json!({
        "message": {
            "message_id": 2,
            "chat": { "id": OWNER, "type": "private" },
            "from": { "id": OWNER, "is_bot": false },
            "photo": [{ "file_id": "large", "file_size": 20 }],
            "reply_to_message": {
                "message_id": 700,
                "chat": { "id": OWNER, "type": "private" },
                "from": { "id": 4242, "is_bot": true },
            },
        }
    }));
    // A command in a caption.
    fake.push(json!({
        "message": {
            "message_id": 3,
            "chat": { "id": OWNER, "type": "private" },
            "from": { "id": OWNER, "is_bot": false },
            "caption": "/post @dispatcher look at this",
            "photo": [{ "file_id": "large", "file_size": 20 }],
        }
    }));
    // A reply to the person's own message is a capture as before.
    fake.push(json!({
        "message": {
            "message_id": 4,
            "chat": { "id": OWNER, "type": "private" },
            "from": { "id": OWNER, "is_bot": false },
            "text": "Buy eggs",
            "reply_to_message": {
                "message_id": 1,
                "chat": { "id": OWNER, "type": "private" },
                "from": { "id": OWNER, "is_bot": false },
            },
        }
    }));
    let (stop, handle) = start(&fixture);
    let sent = fake.wait_for("sendMessage", 4);
    stop.cancel();
    handle.join().unwrap().unwrap();
    let texts = texts_to(&sent, OWNER);
    assert!(
        texts[0].starts_with("I no longer know what that message answered"),
        "{texts:?}"
    );
    // Files go to the thread now; this user is no hub person, so it is
    // refused, and still not captured.
    assert!(
        texts[1].starts_with("You are not a hub person"),
        "{texts:?}"
    );
    assert!(
        texts[2].starts_with("Commands are not run from a caption"),
        "{texts:?}"
    );
    assert_eq!(texts[3], "Captured to Inbox.md");
    let inbox = std::fs::read_to_string(fixture.vault.join("Inbox.md")).unwrap();
    assert!(inbox.contains("Buy eggs"), "{inbox}");
    assert!(
        !inbox.contains("ship it") && !inbox.contains("dispatcher"),
        "{inbox}"
    );
    assert!(fake.calls("getFile").is_empty(), "no file was fetched");
}

#[test]
#[allow(clippy::too_many_lines)] // one conversation, end to end
fn people_post_read_and_answer_the_hub_with_commands_buttons_and_prompts() {
    let fake = Fake::default();
    let fixture = fixture(&serve(&fake), None, "unrestricted");
    std::fs::write(
        fixture.vault.join(".vulcan/config.toml"),
        "[hub]\nenabled = true\n\n[hub.topics.general]\ndescription = \"All.\"\n\n\
         [hub.humans.eric]\ndelivery = [\"web\"]\n\n[hub.roles]\nowner = [\"human:eric\"]\n\n\
         [hub.roles.dispatcher]\nholders = [\"grant:sprite\"]\ndescription = \"Dev work\"\n",
    )
    .unwrap();
    let mut user = fixture.config.users[0].clone();
    user.hub_human = Some("eric".to_string());
    fixture.registry.set_bot_user(user, false).unwrap();
    let paths = VaultPaths::new(&fixture.vault);
    let hub = || vulcan_app::hub::Hub::open(&paths, &load_vault_config(&paths).config.hub).unwrap();
    let eric = vulcan_app::hub::HubCaller::human("eric");
    let button = |call: &Value, row: usize| {
        call["reply_markup"]["inline_keyboard"][row][0]["callback_data"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (stop, handle) = start(&fixture);

    // /post lists the addresses; a button asks for the message.
    fake.message(OWNER, "private", "/post");
    let sent = fake.wait_for("sendMessage", 1);
    assert_eq!(
        sent[0]["reply_markup"]["inline_keyboard"][0][0]["text"],
        "@dispatcher — Dev work"
    );
    fake.press(OWNER, &button(&sent[0], 0));
    let sent = fake.wait_for("sendMessage", 2);
    assert_eq!(sent[1]["reply_markup"]["force_reply"], true);
    assert_eq!(
        sent[1]["reply_markup"]["input_field_placeholder"],
        "Message to @dispatcher"
    );
    fake.reply(OWNER, sent_id(1), "Build broken\nSee run 12");
    let sent = fake.wait_for("sendMessage", 3);
    let posted = sent[2]["text"].as_str().unwrap();
    assert!(
        posted.starts_with("Posted “Build broken” to @dispatcher in notes."),
        "{posted}"
    );
    fake.wait_for("setMessageReaction", 1);
    let threads = hub()
        .threads(
            &eric,
            None,
            vulcan_app::hub::ThreadStateFilter::All,
            None,
            10,
            jiff::Timestamp::now(),
        )
        .unwrap();
    assert_eq!(threads.threads[0].title, "Build broken");
    assert_eq!(threads.threads[0].started_for, "@dispatcher");

    // Typos are errors, never captures.
    fake.message(OWNER, "private", "/post @dispatchr hello");
    let sent = fake.wait_for("sendMessage", 4);
    assert!(sent[3]["text"]
        .as_str()
        .unwrap()
        .contains("You may post to: @dispatcher, @owner"));

    // An agent asks; /inbox offers an answer, and the prompt's reply posts.
    let sprite = vulcan_app::hub::HubCaller {
        grant_key: "01SPRITE".to_string(),
        grant_name: "sprite".to_string(),
        session: None,
        human: None,
        access: vulcan_core::HubGrant::from_config(&vulcan_core::HubPermissionConfig::post_all()),
        read_paths: None,
        read_profiles: Vec::new(),
        read_hooked: false,
    };
    let asked = hub()
        .post(
            &sprite,
            &vulcan_app::hub::PostRequest {
                to: Some("@owner".parse().unwrap()),
                title: Some("Release".to_string()),
                body: "Merge it?".to_string(),
                expects_reply: true,
                ..vulcan_app::hub::PostRequest::default()
            },
            jiff::Timestamp::now(),
        )
        .unwrap();
    fake.message(OWNER, "private", "/inbox");
    let sent = fake.wait_for("sendMessage", 5);
    let inbox = sent[4]["text"].as_str().unwrap();
    // Who → whom, never "direct"; the question makes it an `ask` thread.
    assert!(
        inbox.contains("1. Release (ask · sprite → @owner): 1 unread"),
        "{inbox}"
    );
    assert!(inbox.contains("❓ Merge it?"), "{inbox}");
    let labels: Vec<_> = sent[4]["reply_markup"]["inline_keyboard"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row[0]["text"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(labels, ["Answer 1", "Read 1", "Mark all read"]);
    fake.press(OWNER, &button(&sent[4], 0));
    let sent = fake.wait_for("sendMessage", 6);
    assert_eq!(
        sent[5]["reply_markup"]["input_field_placeholder"],
        "Your answer"
    );
    fake.reply(OWNER, sent_id(5), "Yes, merge.");
    fake.wait_for("setMessageReaction", 2);

    fake.message(OWNER, "private", "/hub");
    let sent = fake.wait_for("sendMessage", 7);
    assert!(
        sent[6]["text"]
            .as_str()
            .unwrap()
            .starts_with("notes: 1 unread, 0 waiting on you, 0 scheduled"),
        "{}",
        sent[6]["text"]
    );
    fake.press(OWNER, &button(&sent[4], 2));
    let answers = fake.wait_for("answerCallbackQuery", 3);
    assert_eq!(answers.last().unwrap()["text"], "All read.");
    stop.cancel();
    handle.join().unwrap().unwrap();

    let tail = hub()
        .thread_tail(&eric, &asked.thread.id, 5, jiff::Timestamp::now())
        .unwrap();
    let answer = tail.posts.last().unwrap();
    assert_eq!(answer.body, "Yes, merge.");
    assert_eq!(answer.reply_to.as_deref(), Some(asked.post.id.as_str()));
    assert_eq!(answer.sender.human.as_deref(), Some("eric"));
}

/// A message carrying `file` (`photo`, `voice` or `document` JSON) sent as
/// a reply to the bot's message `to`.
fn file_reply(fake: &Fake, id: i64, to: i64, file: &Value) {
    let mut message = json!({
        "message_id": id,
        "chat": { "id": OWNER, "type": "private" },
        "from": { "id": OWNER, "is_bot": false },
        "reply_to_message": {
            "message_id": to,
            "chat": { "id": OWNER, "type": "private" },
            "from": { "id": 4242, "is_bot": true },
        },
    });
    for (key, value) in file.as_object().unwrap() {
        message[key] = value.clone();
    }
    fake.push(json!({ "message": message }));
}

#[test]
fn photos_files_and_voice_messages_reach_hub_threads() {
    let fake = Fake::default();
    let base = serve(&fake);
    let fixture = fixture(&base, None, "unrestricted");
    std::fs::write(
        fixture.vault.join(".vulcan/config.toml"),
        "[bot]\nhub_transcription = true\n\n[hub]\nenabled = true\n\n\
         [hub.humans.eric]\ndelivery = [\"telegram\"]\n\n[hub.humans.bob]\n",
    )
    .unwrap();
    std::env::set_var("TEST_HUB_TRANSCRIPTION_KEY", "transcription-key");
    fixture
        .registry
        .set_transcription(
            crate::registry::DaemonTranscriptionConfig {
                base_url: format!("{base}/v1"),
                model: "whisper-1".to_string(),
                api_key_env: Some("TEST_HUB_TRANSCRIPTION_KEY".to_string()),
                language: None,
            },
            false,
        )
        .unwrap();
    let mut user = fixture.config.users[0].clone();
    user.hub_human = Some("eric".to_string());
    fixture.registry.set_bot_user(user, false).unwrap();
    let paths = VaultPaths::new(&fixture.vault);
    let hub = || vulcan_app::hub::Hub::open(&paths, &load_vault_config(&paths).config.hub).unwrap();
    let bob = vulcan_app::hub::HubCaller::human("bob");

    let (stop, handle) = start(&fixture);
    fake.wait_for("getUpdates", 2);
    // A poll after that one starts after a whole round delivered the hub.
    fake.wait_for("getUpdates", 3);
    let asked = hub()
        .post(
            &bob,
            &vulcan_app::hub::PostRequest {
                to: Some("human:eric".parse().unwrap()),
                body: "Show me the error.".to_string(),
                expects_reply: true,
                ..vulcan_app::hub::PostRequest::default()
            },
            jiff::Timestamp::now(),
        )
        .unwrap();
    fake.wait_for("sendMessage", 1);
    // Read as the person: replies answering the question stay hidden from
    // the asker for 5 seconds.
    let eric = vulcan_app::hub::HubCaller::human_via("eric", "telegram");
    let posts = || {
        hub()
            .thread(&eric, &asked.thread.id, None, 10, jiff::Timestamp::now())
            .unwrap()
            .posts
    };

    // A photo goes to the blob store and into the thread, with a reaction.
    file_reply(
        &fake,
        10,
        sent_id(0),
        &json!({ "photo": [{ "file_id": "shot", "file_size": 12 }], "caption": "This one." }),
    );
    let reactions = fake.wait_for("setMessageReaction", 1);
    assert_eq!(reactions[0]["message_id"], 10);
    let photo = posts().last().unwrap().clone();
    assert_eq!(photo.body, "This one.");
    assert_eq!(photo.reply_to.as_deref(), Some(asked.post.id.as_str()));
    assert_eq!(photo.attachments[0].media_type, "image/jpeg");
    assert_eq!(photo.sender.human.as_deref(), Some("eric"));

    // A file over the hub's limit is refused before it is downloaded.
    file_reply(
        &fake,
        11,
        sent_id(0),
        &json!({ "document": { "file_id": "big", "file_name": "dump.bin", "file_size": 5_000_000 } }),
    );
    let sent = fake.wait_for("sendMessage", 2);
    assert!(
        sent[1]["text"].as_str().unwrap().contains("at most 4 MB"),
        "{}",
        sent[1]
    );

    // A voice message is transcribed and waits for Post.
    file_reply(
        &fake,
        12,
        sent_id(0),
        &json!({ "voice": { "file_id": "memo", "file_size": 10 } }),
    );
    let sent = fake.wait_for("sendMessage", 3);
    let shown = sent[2]["text"].as_str().unwrap();
    assert!(shown.contains("Buy milk"), "{shown}");
    assert_eq!(posts().len(), 2, "nothing is posted before Post");
    fake.press(OWNER, &button(&sent[2], "Post"));
    fake.wait_for("setMessageReaction", 2);
    let voice = posts().last().unwrap().clone();
    assert_eq!(voice.body, "🎙 (transcribed) Buy milk and eggs.");
    // The recording is attached (the fake serves the photo's bytes, so the
    // content-addressed store hands back the same blob).
    assert_eq!(voice.attachments.len(), 1);
    stop.cancel();
    handle.join().unwrap().unwrap();
}
