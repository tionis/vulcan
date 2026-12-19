//! Per-thread read positions (`reads.rs`).

use super::*;

#[test]
fn opening_a_thread_marks_only_that_thread_read() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent_a = writer("01A", "claude-code@normandy");
    let eric = HubCaller::human_via("eric", "web");

    let first = hub
        .post(&agent_a, &post("@owner", "Standup"), now())
        .unwrap();
    hub.post(&agent_a, &reply(&first.thread.id, "- **done**"), now())
        .unwrap();
    let second = hub.post(&agent_a, &post("@owner", "Later"), now()).unwrap();
    assert_eq!(hub.unread(&eric, now()).unwrap(), 3);

    // The older thread is read; the newer one stays unread, and the stream
    // position does not move past it.
    let read = hub
        .mark_thread_read(&eric, &first.thread.id, None, now())
        .unwrap();
    assert_eq!(read.thread, first.thread.id);
    assert_eq!(read.unread, 1);
    let listed = hub.inbox_threads(&eric, 10, now()).unwrap();
    let ids: Vec<_> = listed
        .threads
        .iter()
        .map(|t| t.thread.id.as_str())
        .collect();
    assert_eq!(ids, [second.thread.id.as_str()]);
    assert_eq!(listed.position, 0);
    let page = hub.inbox(&eric, None, 10, now()).unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].post.body, "Later");

    // A new post brings the thread back; marking it again is idempotent and
    // a position never moves back.
    hub.post(&agent_a, &reply(&first.thread.id, "one more"), now())
        .unwrap();
    assert_eq!(hub.unread(&eric, now()).unwrap(), 2);
    let back = hub
        .mark_thread_read(&eric, &first.thread.id, Some(1), now())
        .unwrap();
    assert_eq!(back.unread, 2);
    hub.mark_thread_read(&eric, &first.thread.id, None, now())
        .unwrap();
    hub.mark_thread_read(&eric, &first.thread.id, None, now())
        .unwrap();
    assert_eq!(hub.unread(&eric, now()).unwrap(), 1);

    // A person reads as themselves on every transport; a thread the caller
    // may not see is refused.
    assert_eq!(hub.unread(&HubCaller::human("eric"), now()).unwrap(), 1);
    let stranger = writer("01S", "stranger");
    assert!(matches!(
        hub.mark_thread_read(&stranger, &second.thread.id, None, now()),
        Err(HubError::Argument { .. })
    ));

    // The fold survives a rebuild of the index from the stream.
    let reopened = open_at(&fixture.directory, config());
    std::fs::remove_file(fixture.directory.join("index.sqlite")).unwrap();
    assert_eq!(reopened.unread(&eric, now()).unwrap(), 1);
}
