//! Thread metadata (`meta.rs`, `docs/specs/hub-rethink.md` §4): the
//! `thread.meta_set` fold and its per-key checks.

use super::*;
use crate::hub::meta::{ThreadMetaFields, ThreadMetaSetData};
use crate::hub::record::TYPE_THREAD_META_SET;

/// The index row of thread `id`.
fn row(hub: &Hub, id: &str, at: jiff::Timestamp) -> IndexedThread {
    let connection = hub.connection(at).unwrap();
    connection
        .query_row("SELECT * FROM threads WHERE id = ?1", [id], thread_from_row)
        .unwrap()
}

/// Appends a `thread.meta_set` record as the stream would hold it.
fn meta_record(hub: &Hub, thread: &str, by: &str, fields: ThreadMetaFields, as_triage: bool) {
    let record = HubRecord::new(
        TYPE_THREAD_META_SET,
        Some(thread.to_string()),
        &ThreadMetaSetData {
            thread: thread.to_string(),
            by: by.to_string(),
            fields,
            as_triage,
        },
        now(),
    )
    .unwrap();
    hub.store().append(&[record]).unwrap();
}

fn everything() -> ThreadMetaFields {
    ThreadMetaFields {
        project: Some(Some("infra".to_string())),
        thread_type: Some(Some("incident".to_string())),
        title: Some(Some("Renamed".to_string())),
        archived: Some(true),
        pinned: Some(true),
    }
}

/// `(project, type, title, archived_by, pinned)` of a row.
fn shown(thread: &IndexedThread) -> (Option<String>, Option<String>, String, Option<String>, bool) {
    (
        thread.project.clone(),
        thread.thread_type.clone(),
        thread.title.clone(),
        thread.archived_by.clone(),
        thread.pinned,
    )
}

#[test]
fn the_fold_checks_each_key_and_applies_the_rest() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let alice = writer("01ALICE", "alice");
    let bob = writer("01BOB", "bob");
    let carol = writer("01CAROL", "carol");
    let started = hub
        .post(&alice, &post("topic:coordination", "# Start\nHi"), now())
        .unwrap();
    let id = started.thread.id.clone();
    hub.post(&bob, &reply(&id, "Me too."), now()).unwrap();

    // Bob only posted: his project applies, title, archive and pin do not.
    meta_record(hub, &id, "grant:01BOB", everything(), false);
    let thread = row(hub, &id, now());
    assert_eq!(
        shown(&thread),
        (
            Some("infra".to_string()),
            Some("incident".to_string()),
            "Start".to_string(),
            None,
            false
        )
    );

    // Carol never posted: nothing applies.
    meta_record(
        hub,
        &id,
        "grant:01CAROL",
        ThreadMetaFields {
            project: Some(Some("shop".to_string())),
            ..ThreadMetaFields::default()
        },
        false,
    );
    assert_eq!(row(hub, &id, now()).project.as_deref(), Some("infra"));
    let _ = carol;

    // The starter may rename, but not archive or pin.
    meta_record(hub, &id, "grant:01ALICE", everything(), false);
    let thread = row(hub, &id, now());
    assert_eq!(thread.title, "Renamed");
    assert_eq!(thread.archived_by, None);
    assert!(!thread.pinned);

    // A person sets everything; `null` clears, and a null title restores
    // the first one.
    meta_record(hub, &id, "human:eric", everything(), false);
    assert_eq!(
        row(hub, &id, now()).archived_by.as_deref(),
        Some("human:eric")
    );
    meta_record(
        hub,
        &id,
        "human:eric",
        ThreadMetaFields {
            project: Some(None),
            title: Some(None),
            pinned: Some(false),
            ..ThreadMetaFields::default()
        },
        false,
    );
    let thread = row(hub, &id, now());
    assert_eq!(thread.project, None);
    assert_eq!(thread.title, "Start");
    assert!(!thread.pinned);
    assert_eq!(thread.thread_type.as_deref(), Some("incident"));

    // A triage stamp lets a grant that never posted set everything.
    meta_record(
        hub,
        &id,
        "grant:01CAROL",
        ThreadMetaFields {
            archived: Some(false),
            pinned: Some(true),
            ..ThreadMetaFields::default()
        },
        true,
    );
    let thread = row(hub, &id, now());
    assert_eq!(thread.archived_by, None);
    assert!(thread.pinned);

    // A rebuild folds the same.
    let before = row(hub, &id, now());
    hub.rebuild(now()).unwrap();
    assert_eq!(row(hub, &id, now()), before);
}

#[test]
fn a_foreign_stream_cannot_inject_a_reserved_type_or_a_line_break() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let alice = writer("01ALICE", "alice");
    let id = hub
        .post(&alice, &post("topic:coordination", "Hi"), now())
        .unwrap()
        .thread
        .id;
    for value in ["main", "ask", "Bad Type"] {
        meta_record(
            hub,
            &id,
            "human:eric",
            ThreadMetaFields {
                thread_type: Some(Some(value.to_string())),
                ..ThreadMetaFields::default()
            },
            false,
        );
    }
    meta_record(
        hub,
        &id,
        "human:eric",
        ThreadMetaFields {
            project: Some(Some("in\nfra\u{202E}".to_string())),
            title: Some(Some("two\nlines".to_string())),
            ..ThreadMetaFields::default()
        },
        false,
    );
    let thread = row(hub, &id, now());
    assert_eq!(thread.thread_type, None);
    assert_eq!(thread.project.as_deref(), Some("in fra"));
    assert_eq!(thread.title, "two lines");

    // `main` on a thread start is dropped too; a project is cleaned.
    let start = HubRecord::new(
        TYPE_POST_CREATED,
        Some("01FOREIGN".to_string()),
        &serde_json::json!({
            "thread": "01FOREIGN",
            "start": {
                "topic": "coordination",
                "title": "Main",
                "to": "topic:coordination",
                "type": "main",
                "project": "shop\napp",
            },
            "sender": {"grant_key": "01ALICE", "grant": "alice"},
            "kind": "message",
            "body": "Hello",
        }),
        now(),
    )
    .unwrap();
    hub.store().append(&[start]).unwrap();
    let thread = row(hub, "01FOREIGN", now());
    assert_eq!(thread.thread_type, None);
    assert_eq!(thread.project.as_deref(), Some("shop app"));
}

#[test]
fn a_post_by_anyone_but_the_archiver_unarchives_without_a_record() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let alice = writer("01ALICE", "alice");
    let mut alice_session = writer("01ALICE", "alice");
    alice_session.session = Some("worker".to_string());
    let bob = writer("01BOB", "bob");
    let id = hub
        .post(&alice, &post("topic:coordination", "Hi"), now())
        .unwrap()
        .thread
        .id;
    meta_record(
        hub,
        &id,
        "grant:01ALICE",
        ThreadMetaFields {
            archived: Some(true),
            ..ThreadMetaFields::default()
        },
        true,
    );
    assert_eq!(
        row(hub, &id, now()).archived_by.as_deref(),
        Some("grant:01ALICE")
    );
    // The archiver's own posts, from any of its sessions, keep it archived.
    hub.post(&alice, &reply(&id, "Note to self."), now())
        .unwrap();
    hub.post(&alice_session, &reply(&id, "From a session."), now())
        .unwrap();
    assert!(row(hub, &id, now()).archived_by.is_some());
    hub.post(&bob, &reply(&id, "Still relevant."), now())
        .unwrap();
    assert_eq!(row(hub, &id, now()).archived_by, None);
    // No record un-archived it: the only `meta_set` is the archive.
    let metas = hub
        .store()
        .read(0, 500)
        .unwrap()
        .records
        .iter()
        .filter(|(_, record)| record.kind == TYPE_THREAD_META_SET)
        .count();
    assert_eq!(metas, 1);
    let before = row(hub, &id, now());
    hub.rebuild(now()).unwrap();
    assert_eq!(row(hub, &id, now()), before);
}

#[test]
fn the_start_carries_project_type_and_starter() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let alice = writer("01ALICE", "alice");
    let id = hub
        .post(&alice, &post("topic:coordination", "Hi"), now())
        .unwrap()
        .thread
        .id;
    let thread = row(hub, &id, now());
    assert_eq!(thread.project, None);
    assert_eq!(thread.thread_type, None);
    assert_eq!(
        thread.starter.as_ref().map(|s| s.grant_key.as_str()),
        Some("01ALICE")
    );

    // An older reader's index skips the record type: it is unknown there.
    let record = HubRecord::new(
        "dev.tionis.vulcan.hub.thread.meta_set.v9",
        None,
        &serde_json::json!({}),
        now(),
    )
    .unwrap();
    assert_eq!(record.event().unwrap(), None);
}
