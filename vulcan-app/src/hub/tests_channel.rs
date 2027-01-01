//! The channel's durable cursor against a real hub
//! (`docs/design/hub-channel-replay.md` §7).

use std::path::Path;

use serde_json::{json, Value};

use super::*;
use crate::hub::channel::{ChannelServer, LocalChannelSource, PollError};

const AGENT: &str = "claude@host";

/// A channel of grant `k-claude`, session `gandalf`, over `hub`, keeping its
/// cursor in `cursors`; started (the process start) but not initialized.
fn channel_on(hub: Hub, cursors: &Path, replay: usize) -> ChannelServer<LocalChannelSource> {
    let mut caller = writer("k-claude", AGENT);
    caller.session = Some("gandalf".to_string());
    hub.note_grant_name("k-claude", AGENT, now()).unwrap();
    let source = LocalChannelSource::new(hub, caller, "grimoire".to_string());
    let mut server = ChannelServer::new(source).with_replay(cursors.to_path_buf(), replay);
    server.start(now()).unwrap();
    server
}

fn channel(fixture: &Fixture, cursors: &Path) -> ChannelServer<LocalChannelSource> {
    channel_on(open_at(&fixture.directory, config()), cursors, 50)
}

fn initialize(server: &mut ChannelServer<LocalChannelSource>) {
    server.handle(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}));
    server.handle(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
}

fn send(hub: &Hub, body: &str) {
    hub.note_grant_name("k-claude", AGENT, now()).unwrap();
    hub.post(
        &HubCaller::human("eric"),
        &post(&format!("grant:{AGENT}"), body),
        now(),
    )
    .unwrap();
}

fn contents(pushed: &[Value]) -> Vec<String> {
    pushed
        .iter()
        .map(|message| message["params"]["content"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn posts_sent_while_the_channel_was_down_arrive_once_after_it_starts() {
    let fixture = fixture(config());
    let cursors = fixture.directory.with_file_name("cursors");
    let mut first = channel(&fixture, &cursors);
    initialize(&mut first);
    send(&fixture.hub, "Before the restart.");
    assert_eq!(contents(&first.poll().unwrap()), ["Before the restart."]);
    drop(first);

    send(&fixture.hub, "While down, one.");
    send(&fixture.hub, "While down, two.");
    let mut second = channel(&fixture, &cursors);
    initialize(&mut second);
    assert_eq!(
        contents(&second.poll().unwrap()),
        ["While down, one.", "While down, two."]
    );
    assert!(second.poll().unwrap().is_empty());
    send(&fixture.hub, "Live.");
    assert_eq!(contents(&second.poll().unwrap()), ["Live."]);
    assert!(second.take_problems().is_empty());
}

#[test]
fn the_first_start_pushes_what_came_after_the_process_started_and_no_history() {
    let fixture = fixture(config());
    let cursors = fixture.directory.with_file_name("cursors");
    send(&fixture.hub, "History.");
    let mut server = channel(&fixture, &cursors);
    send(&fixture.hub, "During start-up.");
    // Nothing before the client is ready.
    assert!(server.poll().unwrap().is_empty());
    initialize(&mut server);
    send(&fixture.hub, "In the first interval.");
    assert_eq!(
        contents(&server.poll().unwrap()),
        ["During start-up.", "In the first interval."]
    );
    assert!(server.poll().unwrap().is_empty());
}

#[test]
fn an_event_that_may_not_have_reached_the_client_is_pushed_again_and_nothing_else() {
    let fixture = fixture(config());
    let cursors = fixture.directory.with_file_name("cursors");
    let mut first = channel(&fixture, &cursors);
    initialize(&mut first);
    assert!(first.poll().unwrap().is_empty());
    send(&fixture.hub, "One.");
    send(&fixture.hub, "Two.");
    // The process dies while handing over "Two.": written or not, its
    // cursor was not saved.
    let mut written = Vec::new();
    let outcome = first.poll_into(&mut |message| {
        written.push(message["params"]["content"].as_str().unwrap().to_string());
        if written.len() == 2 {
            return Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe));
        }
        Ok(())
    });
    assert!(matches!(outcome, Err(PollError::Output(_))));
    assert_eq!(written, ["One.", "Two."]);
    drop(first);

    let mut second = channel(&fixture, &cursors);
    initialize(&mut second);
    assert_eq!(contents(&second.poll().unwrap()), ["Two."]);
    assert!(second.poll().unwrap().is_empty());
}

#[test]
fn a_long_backlog_is_one_notice_and_the_newest_posts() {
    let fixture = fixture(config());
    let cursors = fixture.directory.with_file_name("cursors");
    let mut first = channel(&fixture, &cursors);
    initialize(&mut first);
    assert!(first.poll().unwrap().is_empty());
    drop(first);
    for number in 1..=8 {
        send(&fixture.hub, &format!("Post {number}."));
    }
    let mut second = channel_on(open_at(&fixture.directory, config()), &cursors, 3);
    initialize(&mut second);
    let pushed = second.poll().unwrap();
    assert_eq!(pushed[0]["params"]["meta"]["kind"], "backlog");
    assert_eq!(pushed[0]["params"]["meta"]["count"], "5");
    assert!(pushed[0]["params"]["content"]
        .as_str()
        .unwrap()
        .contains("call inbox"));
    assert_eq!(contents(&pushed[1..]), ["Post 6.", "Post 7.", "Post 8."]);
    // The skipped posts stay unread.
    let mut reader = writer("k-claude", AGENT);
    reader.session = Some("gandalf".to_string());
    let inbox = fixture.hub.inbox(&reader, None, 50, now()).unwrap();
    assert_eq!(inbox.items.len(), 8);
    drop(second);
    // The cursor was saved at the start tail: a restart replays nothing.
    let mut third = channel(&fixture, &cursors);
    initialize(&mut third);
    assert!(third.poll().unwrap().is_empty());
}

#[test]
fn replay_zero_keeps_no_cursor() {
    let fixture = fixture(config());
    let cursors = fixture.directory.with_file_name("cursors");
    let mut server = channel_on(open_at(&fixture.directory, config()), &cursors, 0);
    initialize(&mut server);
    send(&fixture.hub, "Live.");
    assert_eq!(contents(&server.poll().unwrap()), ["Live."]);
    assert!(!cursors.exists());
}

#[test]
fn a_newer_channel_of_the_same_reader_takes_over_delivery() {
    let fixture = fixture(config());
    let cursors = fixture.directory.with_file_name("cursors");
    let mut old = channel(&fixture, &cursors);
    initialize(&mut old);
    assert!(old.poll().unwrap().is_empty());
    // Claude Code restarts the session: the new channel starts before the
    // old one has exited.
    let mut new = channel(&fixture, &cursors);
    initialize(&mut new);
    send(&fixture.hub, "After the restart.");
    assert!(old.poll().unwrap().is_empty());
    let problems = old.take_problems();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("took over"));
    assert!(old.poll().unwrap().is_empty());
    assert!(old.take_problems().is_empty());
    assert_eq!(contents(&new.poll().unwrap()), ["After the restart."]);
    // The old channel still answers MCP, replies included.
    let thread = fixture
        .hub
        .inbox(&HubCaller::human("eric"), None, 1, now())
        .map(|_| ())
        .and_then(|()| {
            let mut reader = writer("k-claude", AGENT);
            reader.session = Some("gandalf".to_string());
            fixture.hub.inbox(&reader, None, 1, now())
        })
        .unwrap()
        .items[0]
        .post
        .thread
        .clone();
    let replied = old
        .handle(
            &json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {
                "name": "reply", "arguments": {"thread": thread, "body": "Seen."}
            }}),
        )
        .unwrap();
    assert_ne!(replied["result"]["isError"], true, "{replied}");
}

#[test]
fn a_cursor_the_stream_trimmed_past_delivers_what_the_index_still_holds() {
    let temporary = tempfile::tempdir().unwrap();
    let directory = temporary.path().join("hub");
    let store = Arc::new(tests::TrimmingStore {
        inner: LocalLogStore::open(directory.join("local")).unwrap(),
        start: std::sync::atomic::AtomicU64::new(0),
    });
    let hub_with =
        |index: &str| Hub::with_store(config(), store.clone(), HubIndex::at(directory.join(index)));
    let hub = hub_with("index.sqlite");
    let intact_cursors = temporary.path().join("intact");
    let rebuilt_cursors = temporary.path().join("rebuilt");
    for cursors in [&intact_cursors, &rebuilt_cursors] {
        let mut server = channel_on(hub_with("index.sqlite"), cursors, 50);
        initialize(&mut server);
        assert!(server.poll().unwrap().is_empty());
    }
    send(&hub, "Before the trim, one.");
    send(&hub, "Before the trim, two.");
    store.trim_to(store.bounds().unwrap().next);
    send(&hub, "After the trim.");

    // The index folded the old posts before the store trimmed them.
    let mut intact = channel_on(hub_with("index.sqlite"), &intact_cursors, 50);
    initialize(&mut intact);
    let problems = intact.take_problems();
    assert!(
        problems.iter().any(|p| p.contains("trimmed")),
        "{problems:?}"
    );
    assert_eq!(
        contents(&intact.poll().unwrap()),
        [
            "Before the trim, one.",
            "Before the trim, two.",
            "After the trim."
        ]
    );

    // An index rebuilt from the trimmed stream no longer has them, and
    // neither has the inbox; what remains arrives.
    let fresh = hub_with("fresh.sqlite");
    fresh.rebuild(now()).unwrap();
    let mut rebuilt = channel_on(fresh, &rebuilt_cursors, 50);
    initialize(&mut rebuilt);
    assert!(rebuilt
        .take_problems()
        .iter()
        .any(|p| p.contains("trimmed")));
    assert_eq!(contents(&rebuilt.poll().unwrap()), ["After the trim."]);
}

#[test]
fn a_replaced_stream_starts_at_its_end() {
    let temporary = tempfile::tempdir().unwrap();
    let cursors = temporary.path().join("cursors");
    let first = fixture(config());
    send(&first.hub, "Old stream.");
    let mut server = channel_on(open_at(&first.directory, config()), &cursors, 50);
    initialize(&mut server);
    assert!(server.poll().unwrap().is_empty());
    drop(server);
    // The same reader on a new stream: its key differs, so it starts fresh
    // (nothing from the new stream's history).
    let second = fixture(config());
    send(&second.hub, "New stream history.");
    let mut server = channel_on(open_at(&second.directory, config()), &cursors, 50);
    initialize(&mut server);
    send(&second.hub, "New stream live.");
    assert_eq!(contents(&server.poll().unwrap()), ["New stream live."]);
}

#[test]
fn feed_pages_report_the_stream_start_and_reader() {
    let fixture = fixture(config());
    let mut reader = writer("k-claude", AGENT);
    reader.session = Some("gandalf".to_string());
    let page = fixture.hub.feed(&reader, 0, 10, now()).unwrap();
    assert_eq!(page.start, Some(0));
    assert_eq!(page.reader.as_deref(), Some("session:gandalf/k-claude"));
    let stream = page.stream.unwrap();
    assert_eq!(stream.len(), 32);
    assert_eq!(
        stream,
        feed::stream_fingerprint(&fixture.hub.store().identity())
    );
    assert!(!stream.contains("local:"));
    // Older hubs send none of them, and their pages still parse.
    let old: FeedPage =
        serde_json::from_value(json!({"events": [], "next": 3, "tail": 3, "has_more": false}))
            .unwrap();
    assert_eq!((old.start, old.stream, old.reader), (None, None, None));
}
