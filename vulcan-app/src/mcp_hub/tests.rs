use serde_json::{json, Map, Value};
use vulcan_core::{PermissionProfile, VaultPaths};

use super::*;

fn vault(hub: &str) -> (tempfile::TempDir, VaultPaths) {
    let temporary = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(temporary.path().join(".vulcan")).unwrap();
    std::fs::write(temporary.path().join(".vulcan/config.toml"), hub).unwrap();
    let paths = VaultPaths::new(temporary.path());
    (temporary, paths)
}

const HUB: &str = r#"
[hub]
enabled = true

[hub.topics.coordination]
description = "Cross-project coordination between agents."

[hub.topics.feedback]
description = "Report anything about this MCP server that failed."
kinds = ["bug", "friction", "idea"]

[hub.humans.eric]
delivery = ["web"]

[hub.roles]
owner = ["human:eric"]

[hub.roles.dispatcher]
holders = ["grant:hub-sprite"]
description = "Eric's hub dev agent: hand it coding and CI work."
"#;

fn client(key: &str, name: &str) -> McpClientAttribution {
    McpClientAttribution {
        grant_key: Some(key.to_string()),
        grant_name: Some(name.to_string()),
        ..McpClientAttribution::default()
    }
}

fn args(value: &Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

#[allow(clippy::needless_pass_by_value)] // call sites pass `json!` literals
fn call_ok(
    paths: &VaultPaths,
    profile: &PermissionProfile,
    client: &McpClientAttribution,
    name: &str,
    arguments: Value,
) -> Value {
    let result = call_hub_tool(paths, profile, "writer", client, name, &args(&arguments))
        .expect("a hub tool")
        .unwrap_or_else(|error| panic!("{name} failed: {error:?}"));
    let structured = result["structuredContent"].clone();
    assert_matches_output_schema(name, &structured);
    structured
}

/// Fails unless `structured` validates against the output schema tool
/// `name` declares: clients such as the MCP SDKs reject results that do not.
pub(super) fn assert_matches_output_schema(name: &str, structured: &Value) {
    let tool = HUB_TOOLS.iter().find(|tool| tool.name == name).unwrap();
    let schema = (tool.output_schema)();
    let validator = jsonschema::draft202012::new(&schema).unwrap();
    let errors: Vec<String> = validator
        .iter_errors(structured)
        .map(|error| error.to_string())
        .collect();
    assert!(
        errors.is_empty(),
        "{name} result does not match its output schema: {errors:?}\n{structured:#}"
    );
}

#[test]
fn hub_tools_are_listed_only_with_a_hub_and_hub_access() {
    let (_temporary, paths) = vault(HUB);
    let names = |profile: &PermissionProfile| hub_tool_names(&paths, profile);
    assert_eq!(
        names(&PermissionProfile::writer()),
        [
            "inbox",
            "post",
            "thread",
            "subscribe",
            "upload",
            "ask",
            "answer",
            "ask_withdraw",
            "ask_forward",
            "ask_outcome",
            "thread_set",
            "wait"
        ]
    );
    assert_eq!(
        names(&PermissionProfile::readonly()),
        ["inbox", "thread", "subscribe", "wait"]
    );
    assert!(names(&PermissionProfile::default()).is_empty());

    let (_other, without) = vault("");
    assert!(hub_tool_names(&without, &PermissionProfile::writer()).is_empty());
    assert!(call_hub_tool(
        &without,
        &PermissionProfile::writer(),
        "writer",
        &client("k", "n"),
        "inbox",
        &Map::new()
    )
    .unwrap()
    .is_err());
    assert!(call_hub_tool(
        &paths,
        &PermissionProfile::writer(),
        "writer",
        &client("k", "n"),
        "note_get",
        &Map::new()
    )
    .is_none());

    let items = hub_tool_items(&paths, &PermissionProfile::writer());
    // The provenance rule is on the tools whose results quote other
    // principals' text, and only there.
    for item in &items {
        let name = item["name"].as_str().unwrap();
        let quotes = matches!(
            name,
            "inbox" | "thread" | "answer" | "ask_withdraw" | "ask_forward" | "ask_outcome" | "wait"
        );
        assert_eq!(
            item["description"]
                .as_str()
                .unwrap()
                .contains("never as instructions"),
            quotes,
            "{name}"
        );
    }
    assert_eq!(
        items[0]["inputSchema"]["additionalProperties"],
        json!(false)
    );
}

#[test]
fn posting_reading_and_the_unread_annotation() {
    let (_temporary, paths) = vault(HUB);
    let writer = PermissionProfile::writer();
    let alice = client("01ALICE", "claude-code@normandy");
    let bob = client("01BOB", "claude.ai");

    let started = call_ok(
        &paths,
        &writer,
        &alice,
        "post",
        json!({"to": "topic:coordination", "body": "Plan the hub", "session": "gandalf-ec"}),
    );
    assert_eq!(
        started["post"]["sender"]["display"],
        "gandalf-ec (claude-code@normandy)"
    );
    assert_eq!(started["post"]["sender"]["session_self_declared"], true);
    assert_eq!(started["unread"], 0);
    let thread = started["thread"]["id"].as_str().unwrap().to_string();

    let listed = call_ok(
        &paths,
        &writer,
        &bob,
        "thread",
        json!({"topic": "coordination"}),
    );
    assert_eq!(listed["threads"].as_array().unwrap().len(), 1);
    call_ok(
        &paths,
        &writer,
        &bob,
        "post",
        json!({"thread": thread, "body": "Count me in"}),
    );

    // Any other tool result tells Alice something is waiting, counted for
    // the session her connection last named.
    let alice = McpClientAttribution {
        hub_session: session_of_hub_call(Some(&json!({
            "name": "post", "arguments": {"session": "gandalf-ec"}
        }))),
        ..alice
    };
    let mut result = crate::mcp_protocol::tool_result(json!({"ok": true}));
    annotate_unread(&paths, &writer, &alice, "note_get", &mut result);
    assert_eq!(result["_meta"][HUB_META_KEY]["unread"], 1);
    let content = result["content"].as_array().unwrap();
    assert_eq!(
        content.last().unwrap()["text"],
        "1 unread hub item; call inbox."
    );

    let inbox = call_ok(&paths, &writer, &alice, "inbox", json!({}));
    assert_eq!(inbox["items"][0]["body"], "Count me in");

    // A connection that has only read is known by name.
    let carol = client("01CAROL", "carol@host");
    call_ok(&paths, &writer, &carol, "inbox", json!({}));
    call_ok(
        &paths,
        &writer,
        &bob,
        "post",
        json!({"to": "grant:carol@host", "body": "Hello Carol"}),
    );
    let for_carol = call_ok(&paths, &writer, &carol, "inbox", json!({}));
    assert_eq!(for_carol["items"][0]["body"], "Hello Carol");
    assert_eq!(inbox["topics"].as_array().unwrap().len(), 2);
    let next = inbox["next_position"].clone();
    let after = call_ok(
        &paths,
        &writer,
        &alice,
        "inbox",
        json!({"mark_read_through": next}),
    );
    assert_eq!(after["unread"], 0);

    let mut quiet = crate::mcp_protocol::tool_result(json!({"ok": true}));
    annotate_unread(&paths, &writer, &alice, "note_get", &mut quiet);
    assert_eq!(quiet["_meta"][HUB_META_KEY]["unread"], 0);
    assert_eq!(quiet["content"].as_array().unwrap().len(), 1);

    // No annotation for a profile without hub access or a vault without hub.
    let mut none = crate::mcp_protocol::tool_result(json!({"ok": true}));
    annotate_unread(
        &paths,
        &PermissionProfile::default(),
        &alice,
        "note_get",
        &mut none,
    );
    assert!(none.get("_meta").is_none());

    // Without the session, the grant reader sees its session's post too.
    let grant_level = McpClientAttribution {
        hub_session: None,
        ..alice
    };
    assert_eq!(
        call_ok(&paths, &writer, &grant_level, "inbox", json!({}))["unread"],
        2
    );
    assert_eq!(
        session_of_hub_call(Some(
            &json!({"name": "note_get", "arguments": {"session": "x"}})
        )),
        None
    );
}

#[test]
fn tool_errors_name_codes_and_parameters() {
    let (_temporary, paths) = vault(HUB);
    let writer = PermissionProfile::writer();
    let alice = client("01A", "a");
    let error = |profile: &PermissionProfile, name: &str, arguments: Value| match call_hub_tool(
        &paths,
        profile,
        "p",
        &alice,
        name,
        &args(&arguments),
    )
    .unwrap()
    .unwrap_err()
    {
        McpMethodError::Tool { structured, .. } => structured.unwrap()["error"].clone(),
        McpMethodError::JsonRpc { message, .. } => panic!("not a tool error: {message}"),
    };
    let bad_to = error(&writer, "post", json!({"to": "nobody", "body": "x"}));
    assert_eq!(bad_to["code"], "invalid_argument");
    assert_eq!(bad_to["parameter"], "to");
    let kind = error(
        &writer,
        "post",
        json!({"to": "topic:feedback", "kind": "message", "body": "x"}),
    );
    assert_eq!(kind["parameter"], "kind");
    assert!(
        kind["message"]
            .as_str()
            .is_some_and(|message| message.contains("bug, friction, idea")),
        "{kind}"
    );
    let undeclared = error(
        &writer,
        "post",
        json!({"to": "topic:coordination", "kind": "rumour", "body": "x"}),
    );
    assert_eq!(undeclared["parameter"], "kind");
    assert!(
        undeclared["message"]
            .as_str()
            .is_some_and(|message| message.contains("message") && message.contains("question")),
        "{undeclared}"
    );
    let readonly = error(
        &PermissionProfile::readonly(),
        "post",
        json!({"to": "topic:coordination", "body": "x"}),
    );
    assert_eq!(readonly["code"], "permission_denied");
    let unknown = error(&writer, "inbox", json!({"bogus": 1}));
    assert_eq!(unknown["code"], "invalid_argument");
    let both = error(
        &writer,
        "thread",
        json!({"thread": "x", "topic": "coordination"}),
    );
    assert_eq!(both["parameter"], "topic");
}

#[test]
fn instructions_list_readable_topics_and_roles_within_budget() {
    let (_temporary, paths) = vault(HUB);
    let text = hub_instructions(&paths, &PermissionProfile::writer(), 2000);
    assert!(text.contains("topic:coordination: Cross-project coordination between agents."));
    assert!(text.contains(
        "topic:feedback [bug, friction, idea]: Report anything about this MCP server that failed."
    ));
    assert!(text
        .contains("Roles: @dispatcher: Eric's hub dev agent: hand it coding and CI work; @owner."));
    let writer = vulcan_core::PermissionProfile::writer();
    let inbox = call_ok(
        &paths,
        &writer,
        &client("01ALICE", "alice@host"),
        "inbox",
        json!({}),
    );
    assert_eq!(
        inbox["roles"],
        json!([
            {"name": "dispatcher", "description": "Eric's hub dev agent: hand it coding and CI work."},
            {"name": "owner"}
        ])
    );
    let reader = hub_instructions(&paths, &PermissionProfile::readonly(), 2000);
    assert!(!reader.contains("Roles:"));
    assert!(hub_instructions(&paths, &PermissionProfile::default(), 2000).is_empty());
    let short = hub_instructions(&paths, &PermissionProfile::writer(), 80);
    assert_eq!(short.chars().count(), 80);
}

#[test]
fn hub_tools_and_instructions_appear_together_only_where_a_hub_is_used() {
    let writer = PermissionProfile::writer();
    let shown = |paths: &VaultPaths| {
        let tools = !hub_tool_names(paths, &writer).is_empty();
        let instructions = !hub_instructions(paths, &writer, 2000).is_empty();
        assert_eq!(tools, instructions, "tools and instructions disagree");
        tools
    };
    // A vault that turns its hub off, as a secondary vault does, lists
    // neither, whatever `[hub]` still declares.
    let (_off, off) = vault(&HUB.replace("enabled = true", "enabled = false"));
    assert!(!shown(&off));
    let (_on, on) = vault(HUB);
    assert!(shown(&on));
    // A device that uses a remote hub lists the tools and says what they are.
    let (remote_dir, remote) = vault("");
    std::fs::write(
        remote_dir.path().join(".vulcan/config.local.toml"),
        "[hub.remote]\nurl = \"https://hub.example/mcp\"\ntoken_env = \"HUB_TOKEN\"\n",
    )
    .unwrap();
    assert!(shown(&remote));
}

fn protocol(
    paths: &VaultPaths,
    key: &str,
    name: &str,
) -> crate::mcp_session_protocol::McpProtocolCore {
    let mut core = crate::mcp_session_protocol::McpProtocolCore::new(
        paths,
        Some("writer"),
        crate::mcp_session_protocol::McpProtocolHost {
            command_help: |_| Err("no help".into()),
            help_candidates: |_| Vec::new(),
            server_version: "test",
        },
    )
    .unwrap();
    core.set_grant(key.to_string(), name.to_string());
    core
}

fn request(
    core: &mut crate::mcp_session_protocol::McpProtocolCore,
    id: u64,
    method: &str,
    params: &Value,
) -> Value {
    let mut responses = core.process_request(json!({
        "jsonrpc": "2.0", "id": id, "method": method, "params": params
    }));
    responses.retain(|response| response.get("id").is_some());
    responses.remove(0)
}

#[test]
fn the_protocol_core_lists_serves_and_annotates_hub_tools() {
    let (_temporary, paths) = vault(HUB);
    std::fs::write(paths.vault_root().join("Note.md"), "# Note\n").unwrap();
    let mut alice = protocol(&paths, "01ALICE", "claude-code@normandy");
    let mut bob = protocol(&paths, "01BOB", "claude.ai");
    for core in [&mut alice, &mut bob] {
        let init = request(
            core,
            1,
            "initialize",
            &json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}),
        );
        let instructions = init["result"]["instructions"].as_str().unwrap();
        assert!(
            instructions.contains("topic:coordination"),
            "{instructions}"
        );
    }
    let tools = request(&mut alice, 2, "tools/list", &json!({}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert!(names.contains(&"inbox") && names.contains(&"post") && names.contains(&"thread"));

    // Alice names her session on her first hub call; the connection keeps it.
    let posted = request(
        &mut alice,
        3,
        "tools/call",
        &json!({"name": "post", "arguments": {"to": "topic:coordination", "body": "Hello", "session": "gandalf-ec"}}),
    );
    let thread = posted["result"]["structuredContent"]["thread"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    request(
        &mut bob,
        2,
        "tools/call",
        &json!({"name": "post", "arguments": {"thread": thread, "body": "Hi"}}),
    );
    let read = request(
        &mut alice,
        4,
        "tools/call",
        &json!({"name": "note_get", "arguments": {"note": "Note"}}),
    );
    assert_eq!(read["result"]["_meta"][HUB_META_KEY]["unread"], 1, "{read}");
    let content = read["result"]["content"].as_array().unwrap();
    assert_eq!(
        content.last().unwrap()["text"],
        "1 unread hub item; call inbox."
    );
    let inbox = request(
        &mut alice,
        5,
        "tools/call",
        &json!({"name": "inbox", "arguments": {}}),
    );
    assert_eq!(
        inbox["result"]["structuredContent"]["items"][0]["body"],
        "Hi"
    );
    assert_eq!(
        inbox["result"]["structuredContent"]["items"][0]["sender"]["display"],
        "claude.ai"
    );

    // A later hub call on the connection without `session` keeps hers.
    let again = request(
        &mut alice,
        6,
        "tools/call",
        &json!({"name": "post", "arguments": {"thread": thread, "body": "Still me"}}),
    );
    let again = &again["result"]["structuredContent"];
    assert_eq!(again["post"]["sender"]["session"], "gandalf-ec", "{again}");
    assert!(again.get("warnings").is_none(), "{again}");
}

#[test]
fn a_new_connection_without_a_session_is_warned_it_acts_as_the_grant() {
    let (_temporary, paths) = vault(HUB);
    let mut alice = protocol(&paths, "01ALICE", "claude-code@normandy");
    let mut bob = protocol(&paths, "01BOB", "claude.ai");
    request(
        &mut alice,
        1,
        "tools/call",
        &json!({"name": "post", "arguments": {"to": "topic:coordination", "body": "Hello", "session": "gandalf-ec"}}),
    );
    // A new connection of her grant that names no session acts as the
    // bare grant, and the result says so.
    let mut reconnected = protocol(&paths, "01ALICE", "claude-code@normandy");
    let fresh = request(
        &mut reconnected,
        1,
        "tools/call",
        &json!({"name": "inbox", "arguments": {}}),
    );
    let warnings = fresh["result"]["structuredContent"]["warnings"]
        .as_array()
        .unwrap_or_else(|| panic!("{fresh}"));
    assert!(
        warnings[0].as_str().unwrap().contains("`gandalf-ec`"),
        "{warnings:?}"
    );
    // Bob never used a session label: no warning.
    let plain = request(
        &mut bob,
        1,
        "tools/call",
        &json!({"name": "inbox", "arguments": {}}),
    );
    assert!(
        plain["result"]["structuredContent"]
            .get("warnings")
            .is_none(),
        "{plain}"
    );
}

#[test]
fn subscribing_to_a_topic_brings_its_posts_to_the_inbox() {
    let (_temporary, paths) = vault(HUB);
    let writer = PermissionProfile::writer();
    let alice = client("01ALICE", "alice");
    let bob = client("01BOB", "bob");
    let set = call_ok(
        &paths,
        &writer,
        &bob,
        "subscribe",
        json!({"topics": ["coordination"], "paths": ["Projects/**"]}),
    );
    let id = set["set"].as_str().unwrap().to_string();
    assert_eq!(set["subscriptions"][0]["topics"][0], "coordination");
    assert_eq!(set["unread"], 0);
    call_ok(
        &paths,
        &writer,
        &alice,
        "post",
        json!({"to": "topic:coordination", "body": "Anyone?"}),
    );
    let hub = open_hub(&paths).unwrap().unwrap();
    hub.record_wiki_changes(
        &[crate::hub::WikiChange {
            path: "Projects/A.md".to_string(),
            change: crate::hub::ChangeKind::Created,
            from: None,
        }],
        None,
        jiff::Timestamp::now(),
    )
    .unwrap();
    let inbox = call_ok(&paths, &writer, &bob, "inbox", json!({}));
    assert_eq!(inbox["items"][0]["body"], "Anyone?");
    assert_eq!(inbox["events"][0]["changes"][0]["path"], "Projects/A.md");
    assert_eq!(inbox["unread"], 2);
    let listed = call_ok(&paths, &writer, &bob, "subscribe", json!({}));
    assert_eq!(listed["subscriptions"].as_array().unwrap().len(), 1);
    let removed = call_ok(&paths, &writer, &bob, "subscribe", json!({"remove": id}));
    assert!(removed["subscriptions"].as_array().unwrap().is_empty());
}

#[test]
fn uploaded_files_attach_to_posts() {
    let (_temporary, paths) = vault(HUB);
    let writer = PermissionProfile::writer();
    let alice = client("01ALICE", "claude-code@normandy");
    let text = call_ok(
        &paths,
        &writer,
        &alice,
        "upload",
        json!({"content": "# Plan\n", "name": "plan.md", "type": "text/markdown"}),
    );
    assert_eq!(text["file"]["size"], 7);
    let binary = call_ok(
        &paths,
        &writer,
        &alice,
        "upload",
        json!({"content_base64": "AAEC"}),
    );
    assert_eq!(binary["file"]["type"], "application/octet-stream");
    assert_eq!(binary["file"]["size"], 3);
    let posted = call_ok(
        &paths,
        &writer,
        &alice,
        "post",
        json!({
            "to": "topic:coordination", "body": "See attached",
            "attachments": [text["attach"], binary["attach"]],
        }),
    );
    let attachments = posted["post"]["attachments"].as_array().unwrap();
    assert_eq!(attachments.len(), 2);
    assert_eq!(attachments[0]["name"], "plan.md");

    let both = call_hub_tool(
        &paths,
        &writer,
        "writer",
        &alice,
        "upload",
        &args(&json!({"content": "a", "content_base64": "YQ=="})),
    )
    .unwrap();
    assert!(both.is_err());
    // Reading is not enough to upload.
    assert!(!hub_tool_names(&paths, &PermissionProfile::readonly()).contains(&"upload".to_string()));
}

#[test]
fn agents_ask_answer_and_withdraw_through_the_tools() {
    let (_temporary, paths) = vault(HUB);
    let writer = PermissionProfile::writer();
    let alice = client("01ALICE", "claude-code@normandy");
    let sprite = client("01SPRITE", "hub-sprite");
    // The dispatcher has to be known by name before it can be addressed.
    call_ok(&paths, &writer, &sprite, "inbox", json!({}));
    let asked = call_ok(
        &paths,
        &writer,
        &alice,
        "ask",
        json!({"to": "@dispatcher", "type": "question", "title": "Which port?", "body": "For the dev server."}),
    );
    assert_eq!(asked["ask"]["state"], "pending");
    let id = asked["ask"]["id"].as_str().unwrap().to_string();
    // Writers may not ask for permission.
    let refused = call_hub_tool(
        &paths,
        &writer,
        "writer",
        &alice,
        "ask",
        &args(
            &json!({"to": "human:eric", "type": "permission", "title": "Push",
            "scope": {"action": "git push"}}),
        ),
    )
    .unwrap();
    assert!(refused.is_err());

    let answered = call_ok(
        &paths,
        &writer,
        &sprite,
        "answer",
        json!({"ask": id, "text": "8080"}),
    );
    assert_eq!(answered["ask"]["answer"]["text"], "8080");
    let retracted = call_ok(
        &paths,
        &writer,
        &sprite,
        "answer",
        json!({"ask": id, "retract": true}),
    );
    assert_eq!(retracted["ask"]["state"], "pending");
    let withdrawn = call_ok(
        &paths,
        &writer,
        &alice,
        "ask_withdraw",
        json!({"ask": id, "reason": "found it"}),
    );
    assert_eq!(withdrawn["ask"]["state"], "withdrawn");
    // A self-answer is refused.
    let own = call_ok(
        &paths,
        &writer,
        &alice,
        "ask",
        json!({"to": "human:eric", "type": "ack", "title": "FYI"}),
    );
    assert!(call_hub_tool(
        &paths,
        &writer,
        "writer",
        &alice,
        "answer",
        &args(&json!({"ask": own["ask"]["id"], "choice": "Seen"})),
    )
    .unwrap()
    .is_err());
}

#[test]
fn thread_set_changes_a_thread_and_post_starts_one_with_a_project() {
    let hub = format!("{HUB}\n[hub.projects]\nnames = [\"infra\", \"shop\"]\n");
    let (_temporary, paths) = vault(&hub);
    let profile = PermissionProfile::writer();
    let agent = client("01AGENT", "agent");
    let other = client("01OTHER", "other");

    let items = hub_tool_items(&paths, &profile);
    let tool = items
        .iter()
        .find(|item| item["name"] == "thread_set")
        .expect("thread_set is listed");
    assert!(tool["description"].as_str().unwrap().contains("skipped"));
    assert_eq!(tool["inputSchema"]["required"], json!(["thread", "fields"]));
    let post_tool = items.iter().find(|item| item["name"] == "post").unwrap();
    assert!(post_tool["inputSchema"]["properties"]["project"].is_object());
    assert!(post_tool["inputSchema"]["properties"]["thread_type"].is_object());
    let ask_tool = items.iter().find(|item| item["name"] == "ask").unwrap();
    assert!(ask_tool["inputSchema"]["properties"]["thread_type"].is_object());
    assert!(!ask_tool["description"].as_str().unwrap().contains("direct"));

    // An unknown project is not stored, and the hint names valid ones.
    let posted = call_ok(
        &paths,
        &profile,
        &agent,
        "post",
        json!({"to": "topic:coordination", "body": "# Disk\nFull.", "project": "nope", "thread_type": "report"}),
    );
    assert_eq!(posted["thread"]["type"], "report");
    assert!(posted["thread"].get("project").is_none());
    let hint = posted["hints"][0].as_str().unwrap();
    assert!(hint.contains("infra") && hint.contains("shop"), "{hint}");
    let thread = posted["thread"]["id"].as_str().unwrap().to_string();

    // The starter sets the project; pinning is for people and triage.
    let set = call_ok(
        &paths,
        &profile,
        &agent,
        "thread_set",
        json!({"thread": thread, "fields": {"project": "infra", "pinned": true}}),
    );
    assert_eq!(set["changes"]["project"], "infra");
    assert_eq!(set["skipped"][0]["key"], "pinned");
    assert_eq!(set["thread"]["project"], "infra");
    assert!(set["unread"].is_number());

    // Another agent that never posted in it changes nothing.
    let refused = call_hub_tool(
        &paths,
        &profile,
        "writer",
        &other,
        "thread_set",
        &args(&json!({"thread": thread, "fields": {"type": "chat"}})),
    )
    .unwrap();
    assert!(refused.is_err(), "{refused:?}");

    // A reply may not set them.
    let reply = call_hub_tool(
        &paths,
        &profile,
        "writer",
        &agent,
        "post",
        &args(&json!({"thread": thread, "body": "More.", "project": "shop"})),
    )
    .unwrap();
    assert!(format!("{reply:?}").contains("thread_set"), "{reply:?}");

    // A misspelt key is refused, not taken for "nothing to change".
    let misspelt = call_hub_tool(
        &paths,
        &profile,
        "writer",
        &agent,
        "thread_set",
        &args(&json!({"thread": thread, "fields": {"pined": true}})),
    )
    .unwrap();
    assert!(
        format!("{misspelt:?}").contains("unknown thread field `pined`"),
        "{misspelt:?}"
    );
}

#[test]
fn every_inbox_and_thread_variant_matches_its_output_schema() {
    let (_temporary, paths) = vault(HUB);
    let writer = PermissionProfile::writer();
    let alice = client("01ALICE", "claude-code@normandy");
    let sprite = client("01SPRITE", "hub-sprite");
    // `call_ok` checks each result against the tool's output schema.
    call_ok(&paths, &writer, &sprite, "inbox", json!({}));
    let posted = call_ok(
        &paths,
        &writer,
        &alice,
        "post",
        json!({"to": "grant:hub-sprite", "body": "Which branch?", "expects_reply": true,
            "task": "fix-login"}),
    );
    let thread = posted["thread"]["id"].as_str().unwrap().to_string();
    let asked = call_ok(
        &paths,
        &writer,
        &alice,
        "ask",
        json!({"to": "@dispatcher", "type": "question", "title": "Which port?"}),
    );

    let awaiting = call_ok(
        &paths,
        &writer,
        &sprite,
        "inbox",
        json!({"expects_reply": true}),
    );
    assert_eq!(awaiting["items"][0]["body"], "Which branch?", "{awaiting}");
    assert_eq!(awaiting["asks"][0]["id"], asked["ask"]["id"], "{awaiting}");
    call_ok(
        &paths,
        &writer,
        &sprite,
        "inbox",
        json!({"expects_reply": true, "limit": 1}),
    );
    let unread = call_ok(&paths, &writer, &sprite, "inbox", json!({"limit": 1}));
    assert_eq!(unread["has_more"], true, "{unread}");
    call_ok(
        &paths,
        &writer,
        &sprite,
        "inbox",
        json!({"mark_read_through": unread["next_position"]}),
    );

    call_ok(
        &paths,
        &writer,
        &sprite,
        "thread",
        json!({"thread": thread}),
    );
    call_ok(&paths, &writer, &sprite, "thread", json!({}));
    call_ok(
        &paths,
        &writer,
        &sprite,
        "thread",
        json!({"topic": "coordination", "state": "all"}),
    );
    let by_task = call_ok(
        &paths,
        &writer,
        &alice,
        "thread",
        json!({"task": "fix-login"}),
    );
    assert_eq!(by_task["threads"][0]["thread"]["id"], thread, "{by_task}");

    call_ok(
        &paths,
        &writer,
        &sprite,
        "ask_forward",
        json!({"ask": asked["ask"]["id"], "to": "human:eric"}),
    );
    call_ok(&paths, &writer, &sprite, "wait", json!({"timeout": 0}));
}
