//! The wake-up recipe of the agent hub guide ("Getting woken when someone
//! answers"), walked end to end: an agent posts a question with
//! `expects_reply`, an agent holding the role answers from its own session,
//! and the answer reaches the asker through every wake path: `wait`, the
//! feed a channel and the event stream read, a doorbell's feed, the unread
//! count and the inbox.

use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};
use vulcan_core::{PermissionProfile, VaultPaths};

use super::{call_hub_tool, hub_feed};
use crate::hub::Hub;
use crate::mcp_authority::McpClientAttribution;

const HUB: &str = r#"
[hub]
enabled = true

[hub.limits]
wait_seconds = 120

[hub.roles.dispatcher]
holders = ["grant:hub-sprite"]
description = "The dev agent: hand it coding work."

[hub.webhooks]
allowed_hosts = ["wake.example"]
"#;

fn vault() -> (tempfile::TempDir, VaultPaths) {
    let temporary = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(temporary.path().join(".vulcan")).unwrap();
    std::fs::write(temporary.path().join(".vulcan/config.toml"), HUB).unwrap();
    let paths = VaultPaths::new(temporary.path());
    (temporary, paths)
}

fn client(name: &str) -> McpClientAttribution {
    McpClientAttribution {
        grant_key: Some(format!("key-{name}")),
        grant_name: Some(name.to_string()),
        ..McpClientAttribution::default()
    }
}

#[allow(clippy::needless_pass_by_value)] // call sites pass `json!` literals
fn call(paths: &VaultPaths, client: &McpClientAttribution, name: &str, arguments: Value) -> Value {
    let arguments: Map<String, Value> = arguments.as_object().unwrap().clone();
    let structured = call_hub_tool(
        paths,
        &PermissionProfile::writer(),
        "writer",
        client,
        name,
        &arguments,
    )
    .expect("a hub tool")
    .unwrap_or_else(|error| panic!("{name} failed: {error:?}"))["structuredContent"]
        .clone();
    super::tests::assert_matches_output_schema(name, &structured);
    structured
}

/// The posts among feed or wait events.
fn bodies(events: &Value) -> Vec<String> {
    events
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["type"] == "post.created")
        .filter_map(|event| event["data"]["body"].as_str().map(str::to_string))
        .collect()
}

/// Whether the feed the doorbell of `session` rings for holds `position`.
fn doorbell_feed_has(paths: &VaultPaths, session: &str, position: u64) -> bool {
    let config = vulcan_core::load_vault_config(paths).config.hub;
    let hub = Hub::open(paths, &config).unwrap();
    let now = jiff::Timestamp::now();
    let webhooks = hub.active_webhooks(now).unwrap();
    let doorbell = webhooks
        .iter()
        .find(|webhook| webhook.caller.session.as_deref() == Some(session))
        .expect("the doorbell");
    let rung = hub.feed(&doorbell.caller, doorbell.since, 50, now).unwrap();
    rung.events.iter().any(|event| event.position == position)
}

#[test]
fn an_answer_to_an_expects_reply_post_wakes_its_sender() {
    let (_temporary, paths) = vault();
    let asker = client("gandalf-agent");
    let dispatcher = client("hub-sprite");

    // The asker's doorbell, registered as the session it posts with.
    call(
        &paths,
        &asker,
        "subscribe",
        json!({
            "session": "gandalf",
            "webhook": {"url": "https://wake.example/gandalf", "secret": "a-doorbell-secret-of-forty-characters!!"}
        }),
    );
    let start = call(&paths, &asker, "inbox", json!({ "session": "gandalf" }))["position"]
        .as_u64()
        .unwrap();

    // 1. Post with expects_reply, as the session that wants to be woken.
    let posted = call(
        &paths,
        &asker,
        "post",
        json!({
            "to": "@dispatcher", "title": "Prune the old routes?",
            "body": "May I prune the old routes?", "expects_reply": true,
            "session": "gandalf"
        }),
    );
    let thread = posted["thread"]["id"].as_str().unwrap().to_string();

    // 2. The role's holder is woken by the question and answers it from its
    //    own session.
    let question = call(
        &paths,
        &dispatcher,
        "wait",
        json!({ "session": "worker", "timeout": 1 }),
    );
    assert_eq!(question["arrived"], json!(true), "{question}");
    assert_eq!(bodies(&question["events"]), ["May I prune the old routes?"]);
    let answerer = {
        let (paths, thread) = (paths.clone(), thread.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            call(
                &paths,
                &client("hub-sprite"),
                "post",
                json!({ "thread": thread, "body": "Yes, prune them.", "session": "worker" }),
            );
        })
    };

    // 3. The asker, blocked in `wait`, is woken by the answer (once its
    //    retract window has passed).
    let started = Instant::now();
    let woken = call(
        &paths,
        &asker,
        "wait",
        json!({ "session": "gandalf", "timeout": 120 }),
    );
    answerer.join().unwrap();
    assert_eq!(woken["arrived"], json!(true), "{woken}");
    // Woken by the answer, not by the 120 s timeout.
    assert!(started.elapsed() < vulcan_test_support::patient(Duration::from_secs(30)));
    assert!(
        bodies(&woken["events"]).contains(&"Yes, prune them.".to_string()),
        "{woken}"
    );
    let reply_position = woken["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["data"]["body"] == "Yes, prune them.")
        .map(|event| event["position"].as_u64().unwrap())
        .unwrap();

    // The feed `vulcan hub channel` and `GET /events` read as that session.
    let feed = hub_feed(
        &paths,
        &PermissionProfile::writer(),
        &asker,
        Some("gandalf"),
        Some(start),
        50,
    )
    .expect("a hub")
    .unwrap();
    let feed = serde_json::to_value(&feed).unwrap();
    assert!(
        bodies(&feed["events"]).contains(&"Yes, prune them.".to_string()),
        "{feed}"
    );
    // The asker's own question woke nobody on its side.
    assert!(!bodies(&feed["events"]).contains(&"May I prune the old routes?".to_string()));

    // The doorbell the daemon rings reads the same feed as its owner.
    assert!(doorbell_feed_has(&paths, "gandalf", reply_position));

    // The unread count every tool result carries, and the inbox, hold it.
    assert!(woken["unread"].as_u64().unwrap() >= 1);
    let inbox = call(&paths, &asker, "inbox", json!({ "session": "gandalf" }));
    assert!(inbox["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["body"] == "Yes, prune them."));
}

#[test]
fn post_and_the_server_instructions_point_to_the_recipe() {
    let (_temporary, paths) = vault();
    let items = super::hub_tool_items(&paths, &PermissionProfile::writer());
    let post = items.iter().find(|item| item["name"] == "post").unwrap();
    let description = post["description"].as_str().unwrap();
    assert!(description.contains("Replies in threads you start wake you"));
    assert!(description.contains("`wait {session: \"me\"}`"));
    let instructions = super::hub_instructions(&paths, &PermissionProfile::writer(), 1200);
    assert!(instructions.contains("call wait"), "{instructions}");
    // Topics and roles still fit after it.
    assert!(instructions.contains("@dispatcher"), "{instructions}");
}
