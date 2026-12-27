//! The hub's `wait` tool: a bounded long poll for MCP clients that have no
//! channel or doorbell. It blocks until the caller's feed has something
//! that wakes it (the same posts, asks and settled asks that ring a doorbell
//! or reach `vulcan hub channel`), or until the timeout passes.

use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{json, Map, Value};
use vulcan_core::VaultPaths;

use crate::execution::ExecutionCancellationToken;
use crate::hub::{HubClient, HubError, DEFAULT_PAGE};
use crate::mcp_protocol::McpMethodError;

/// How often a local hub is read while waiting.
const LOCAL_INTERVAL: Duration = Duration::from_millis(500);
/// How often a remote hub is read while waiting.
const REMOTE_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitArgs {
    /// Read from the raw arguments before the tool's own.
    #[serde(default, rename = "session")]
    _session: Option<String>,
    #[serde(default)]
    timeout: Option<u64>,
    #[serde(default)]
    after: Option<u64>,
}

/// `wait` for this connection, with the vault's cap.
pub(super) fn call(
    paths: &VaultPaths,
    hub: &HubClient,
    arguments: &Map<String, Value>,
    cancellation: Option<&ExecutionCancellationToken>,
) -> Result<Value, McpMethodError> {
    let args: WaitArgs = super::parse(arguments)?;
    let cap = vulcan_core::load_vault_config(paths)
        .config
        .hub
        .limits
        .wait_seconds;
    wait(
        hub,
        &args,
        Duration::from_secs(u64::from(cap)),
        cancellation,
    )
    .map_err(super::hub_error)
}

/// Waits at most `timeout` seconds (cut to `cap`) for something after
/// `after` (by default the caller's read position) that wakes the caller.
fn wait(
    hub: &HubClient,
    args: &WaitArgs,
    cap: Duration,
    cancellation: Option<&ExecutionCancellationToken>,
) -> Result<Value, HubError> {
    let timeout = args
        .timeout
        .map_or(cap, |seconds| Duration::from_secs(seconds).min(cap));
    let interval = if hub.is_remote() {
        REMOTE_INTERVAL
    } else {
        LOCAL_INTERVAL
    };
    let started = Instant::now();
    let deadline = started + timeout;
    let mut cursor = match args.after {
        Some(after) => after,
        None => hub.inbox(None, 1)?.position,
    };
    loop {
        let page = hub.feed(cursor, DEFAULT_PAGE)?;
        // Posts the feed passes over (loop protection, posts that do not
        // wake an agent) move the cursor too.
        cursor = page.next;
        if !page.events.is_empty() {
            return Ok(json!({
                "arrived": true,
                "events": page.events,
                "next": cursor,
                "has_more": page.has_more,
                "waited_seconds": started.elapsed().as_secs(),
                "unread": hub.unread()?,
                "note": "Read and handle these with inbox (and mark them read there); pass `next` as `after` to wait for what comes after them.",
            }));
        }
        if page.has_more {
            continue;
        }
        let now = Instant::now();
        if now >= deadline || cancellation.is_some_and(ExecutionCancellationToken::is_cancelled) {
            return Ok(json!({
                "arrived": false,
                "events": [],
                "next": cursor,
                "has_more": false,
                "waited_seconds": started.elapsed().as_secs(),
                "unread": hub.unread()?,
                "note": format!(
                    "Nothing new in {} s. Call wait again (with `after`: `next`) to keep waiting.",
                    timeout.as_secs()
                ),
            }));
        }
        std::thread::sleep(interval.min(deadline - now));
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use serde_json::{json, Map, Value};
    use vulcan_core::{PermissionProfile, VaultPaths};
    use vulcan_test_support::patient;

    use crate::execution::ExecutionCancellationToken;
    use crate::mcp_authority::McpClientAttribution;
    use crate::mcp_hub::{call_hub_tool, call_hub_tool_with};

    const HUB: &str = r#"
[hub]
enabled = true

[hub.limits]
wait_seconds = 2

[hub.roles.dispatcher]
holders = ["grant:hub-sprite"]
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
    fn call(
        paths: &VaultPaths,
        client: &McpClientAttribution,
        name: &str,
        arguments: Value,
    ) -> Value {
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
        crate::mcp_hub::tests::assert_matches_output_schema(name, &structured);
        structured
    }

    #[test]
    fn wait_returns_nothing_new_at_the_cap() {
        let (_temporary, paths) = vault();
        let started = Instant::now();
        // A longer timeout is cut to `hub.limits.wait_seconds` (2 here).
        let result = call(&paths, &client("agent"), "wait", json!({ "timeout": 600 }));
        let waited = started.elapsed();
        assert_eq!(result["arrived"], json!(false));
        assert_eq!(result["events"], json!([]));
        assert!(result["note"]
            .as_str()
            .unwrap()
            .contains("Nothing new in 2 s"));
        assert!(waited >= Duration::from_secs(2), "{waited:?}");
        // Far below the 600 s asked for, so the cap applied.
        assert!(waited < patient(Duration::from_secs(10)), "{waited:?}");
    }

    #[test]
    fn wait_wakes_on_a_reply_and_moves_past_it_with_after() {
        let (_temporary, paths) = vault();
        let agent = client("agent");
        let posted = call(
            &paths,
            &agent,
            "post",
            json!({
                "to": "@dispatcher", "title": "Deploy", "body": "Deploying now.",
                "session": "s1"
            }),
        );
        let thread = posted["thread"]["id"].as_str().unwrap().to_string();
        // A long cap, so a reply that a loaded runner delivers late still
        // wakes the wait instead of racing its timeout.
        std::fs::write(
            paths.vulcan_dir().join("config.toml"),
            HUB.replace("wait_seconds = 2", "wait_seconds = 60"),
        )
        .unwrap();
        let replier = {
            let (paths, thread) = (paths.clone(), thread.clone());
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(600));
                call(
                    &paths,
                    &client("hub-sprite"),
                    "post",
                    json!({ "thread": thread, "body": "Yes, go ahead." }),
                );
            })
        };
        let started = Instant::now();
        let woken = call(
            &paths,
            &agent,
            "wait",
            json!({ "timeout": 60, "session": "s1" }),
        );
        replier.join().unwrap();
        assert_eq!(woken["arrived"], json!(true), "{woken}");
        // Woken by the reply, well before the 60 s timeout.
        assert!(started.elapsed() < patient(Duration::from_secs(20)));
        let event = &woken["events"][0];
        assert_eq!(event["type"], json!("post.created"));
        assert_eq!(event["data"]["thread"], json!(thread));
        assert_eq!(event["data"]["body"], json!("Yes, go ahead."));
        assert_eq!(woken["unread"], json!(1));

        // Unread, it wakes the next wait at once; past `next`, nothing.
        let again = call(
            &paths,
            &agent,
            "wait",
            json!({ "timeout": 1, "session": "s1" }),
        );
        assert_eq!(again["arrived"], json!(true));
        let after = call(
            &paths,
            &agent,
            "wait",
            json!({ "timeout": 1, "session": "s1", "after": woken["next"] }),
        );
        assert_eq!(after["arrived"], json!(false));
        // Reading it in the inbox marks it read, and the wait has nothing.
        let inbox = call(&paths, &agent, "inbox", json!({ "session": "s1" }));
        call(
            &paths,
            &agent,
            "inbox",
            json!({ "session": "s1", "mark_read_through": inbox["next_position"] }),
        );
        let read = call(
            &paths,
            &agent,
            "wait",
            json!({ "timeout": 1, "session": "s1" }),
        );
        assert_eq!(read["arrived"], json!(false));
    }

    #[test]
    fn a_cancelled_wait_returns_early() {
        let (_temporary, paths) = vault();
        // An uncancelled wait here would last a minute, so the bound below
        // proves the early return while leaving room for a loaded runner to
        // open the hub (the 2-second default left one second of slack).
        std::fs::write(
            paths.vulcan_dir().join("config.toml"),
            HUB.replace("wait_seconds = 2", "wait_seconds = 60"),
        )
        .unwrap();
        let cancellation = ExecutionCancellationToken::default();
        cancellation.cancel();
        let started = Instant::now();
        let result = call_hub_tool_with(
            &paths,
            &PermissionProfile::readonly(),
            "readonly",
            &client("agent"),
            "wait",
            &Map::new(),
            Some(&cancellation),
        )
        .expect("a hub tool")
        .unwrap();
        assert_eq!(result["structuredContent"]["arrived"], json!(false));
        assert!(started.elapsed() < patient(Duration::from_secs(10)));
    }
}
