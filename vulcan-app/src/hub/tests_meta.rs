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

fn meta_config() -> HubConfig {
    let mut config = config();
    config.roles.insert(
        "triage".to_string(),
        vec!["grant:triager".to_string()].into(),
    );
    config.roles.insert(
        "operator".to_string(),
        vec!["human:eric".to_string()].into(),
    );
    config.triage_roles = vec!["triage".to_string()];
    config.projects.names = vec!["infra".to_string(), "Shop-App".to_string()];
    config
}

fn set(
    project: Option<&str>,
    title: Option<&str>,
    archived: Option<bool>,
    pinned: Option<bool>,
) -> ThreadMetaFields {
    ThreadMetaFields {
        project: project.map(|p| Some(p.to_string())),
        thread_type: None,
        title: title.map(|t| Some(t.to_string())),
        archived,
        pinned,
    }
}

#[test]
fn the_writer_checks_each_key_as_the_fold_does() {
    let fixture = fixture(meta_config());
    let hub = &fixture.hub;
    let alice = writer("01ALICE", "alice");
    let bob = writer("01BOB", "bob");
    let carol = writer("01CAROL", "carol");
    let triager = writer("01TRIAGE", "triager");
    let id = hub
        .post(&alice, &post("topic:coordination", "# Start\nHi"), now())
        .unwrap()
        .thread
        .id;
    hub.post(&bob, &reply(&id, "Me too."), now()).unwrap();

    // A poster: the project is written, the rest skipped as not allowed.
    let outcome = hub
        .set_thread_meta(
            &bob,
            &id,
            &set(Some("INFRA"), Some("Bob's"), Some(true), Some(true)),
            false,
            now(),
        )
        .unwrap();
    assert_eq!(outcome.changes.keys().collect::<Vec<_>>(), ["project"]);
    assert_eq!(outcome.changes["project"], "infra");
    assert_eq!(
        outcome
            .skipped
            .iter()
            .map(|s| s.key.as_str())
            .collect::<Vec<_>>(),
        ["title", "archived", "pinned"]
    );
    assert!(outcome.skipped.iter().all(|s| s.refused));

    // Never posted: refused, naming the key.
    let refused = hub
        .set_thread_meta(
            &carol,
            &id,
            &set(Some("infra"), None, None, None),
            false,
            now(),
        )
        .unwrap_err();
    assert!(
        matches!(&refused, HubError::PermissionDenied(m) if m.contains("`project`")),
        "{refused:?}"
    );

    // A triage-role grant and a person set everything.
    let outcome = hub
        .set_thread_meta(
            &triager,
            &id,
            &set(None, Some("Triaged"), Some(true), Some(true)),
            false,
            now(),
        )
        .unwrap();
    assert_eq!(outcome.changes.len(), 3, "{outcome:?}");
    let outcome = hub
        .set_thread_meta(
            &HubCaller::human("anna"),
            &id,
            &set(Some("Shop-App"), None, Some(false), None),
            false,
            now(),
        )
        .unwrap();
    assert_eq!(outcome.changes.len(), 2, "{outcome:?}");

    // Keys that change nothing write nothing.
    let records = hub.store().read(0, 500).unwrap().records.len();
    let outcome = hub
        .set_thread_meta(
            &HubCaller::human("anna"),
            &id,
            &set(Some("shop-app"), None, None, Some(true)),
            false,
            now(),
        )
        .unwrap();
    assert!(outcome.changes.is_empty());
    assert_eq!(outcome.skipped.len(), 2);
    assert_eq!(hub.store().read(0, 500).unwrap().records.len(), records);

    let before = row(hub, &id, now());
    assert_eq!(before.project.as_deref(), Some("Shop-App"));
    assert_eq!(before.title, "Triaged");
    hub.rebuild(now()).unwrap();
    assert_eq!(row(hub, &id, now()), before);
}

#[test]
fn people_and_triage_change_threads_they_only_read() {
    let mut config = meta_config();
    config.open_reading = true;
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let alice = writer("01ALICE", "alice");
    let id = hub
        .post(&alice, &post("grant:alice", "Note to self"), now())
        .unwrap()
        .thread
        .id;
    // An operator reads the direct thread only through the operator view.
    let outcome = hub
        .set_thread_meta(
            &HubCaller::human("eric"),
            &id,
            &set(None, None, Some(true), None),
            false,
            now(),
        )
        .unwrap();
    assert_eq!(outcome.changes.len(), 1);
    // So does a triage grant on an open-reading hub; another agent may not.
    hub.set_thread_meta(
        &writer("01TRIAGE", "triager"),
        &id,
        &set(None, None, None, Some(true)),
        false,
        now(),
    )
    .unwrap();
    let refused = hub
        .set_thread_meta(
            &writer("01BOB", "bob"),
            &id,
            &set(Some("infra"), None, None, None),
            false,
            now(),
        )
        .unwrap_err();
    assert!(
        matches!(&refused, HubError::PermissionDenied(m) if m.contains("read-only")),
        "{refused:?}"
    );
}

#[test]
#[allow(clippy::too_many_lines)] // one hub, every way a thread starts
fn posts_and_asks_start_threads_with_a_project_and_a_type() {
    let fixture = fixture(meta_config());
    let hub = &fixture.hub;
    let alice = writer("01ALICE", "alice");
    let started = hub
        .post(
            &alice,
            &PostRequest {
                project: Some(" shop-app ".to_string()),
                thread_type: Some("Report".to_string()),
                ..post("topic:coordination", "Cart total is off")
            },
            now(),
        )
        .unwrap();
    assert!(started.hints.is_empty(), "{:?}", started.hints);
    let thread = row(hub, &started.thread.id, now());
    assert_eq!(thread.project.as_deref(), Some("Shop-App"));
    assert_eq!(thread.thread_type.as_deref(), Some("report"));

    // An unknown project is not stored; the result names the valid ones.
    let unknown = hub
        .post(
            &alice,
            &PostRequest {
                project: Some("nope".to_string()),
                ..post("topic:coordination", "Hello")
            },
            now(),
        )
        .unwrap();
    assert_eq!(row(hub, &unknown.thread.id, now()).project, None);
    assert_eq!(
        unknown.hints,
        ["not stored: unknown project `nope`; valid: infra, Shop-App"]
    );
    // A missing one gets the same advice.
    let missing = hub
        .post(&alice, &post("topic:coordination", "Hello"), now())
        .unwrap();
    assert!(missing.hints[0].starts_with("no project: give `project`"));

    // A reply cannot set them; `thread_set` does.
    let refused = hub
        .post(
            &alice,
            &PostRequest {
                project: Some("infra".to_string()),
                ..reply(&started.thread.id, "More")
            },
            now(),
        )
        .unwrap_err();
    assert!(matches!(
        refused,
        HubError::Argument {
            parameter: "project",
            ..
        }
    ));

    // Unknown types are refused; `incident` only for people and triage.
    let unknown = hub
        .post(
            &alice,
            &PostRequest {
                thread_type: Some("bogus".to_string()),
                ..post("topic:coordination", "Hello")
            },
            now(),
        )
        .unwrap_err();
    assert!(matches!(
        unknown,
        HubError::Argument {
            parameter: "thread_type",
            ..
        }
    ));
    let incident = PostRequest {
        project: Some("infra".to_string()),
        thread_type: Some("incident".to_string()),
        ..post("topic:coordination", "Disk pressure")
    };
    assert!(matches!(
        hub.post(&alice, &incident, now()),
        Err(HubError::PermissionDenied(_))
    ));
    hub.post(&writer("01TRIAGE", "triager"), &incident, now())
        .unwrap();
    hub.post(&HubCaller::human("eric"), &incident, now())
        .unwrap();
    // As a later change too.
    let id = started.thread.id;
    let refused = hub
        .set_thread_meta(
            &alice,
            &id,
            &ThreadMetaFields {
                thread_type: Some(Some("incident".to_string())),
                ..ThreadMetaFields::default()
            },
            false,
            now(),
        )
        .unwrap_err();
    assert!(matches!(refused, HubError::PermissionDenied(_)));

    // An ask starts its thread the same way.
    let asked = hub
        .ask(
            &writer("01ASKER", "asker"),
            &AskRequest {
                to: Some("human:eric".parse().unwrap()),
                kind: Some(AskType::Question),
                title: "Which port".to_string(),
                project: Some("infra".to_string()),
                thread_type: Some("handoff".to_string()),
                ..AskRequest::default()
            },
            now(),
        )
        .unwrap();
    let thread = row(hub, &asked.ask.thread, now());
    assert_eq!(thread.project.as_deref(), Some("infra"));
    assert_eq!(thread.thread_type.as_deref(), Some("handoff"));
}

#[test]
fn a_project_takes_three_pins_and_a_dry_run_writes_nothing() {
    let fixture = fixture(meta_config());
    let hub = &fixture.hub;
    let eric = HubCaller::human("eric");
    let alice = writer("01ALICE", "alice");
    let mut ids = Vec::new();
    for index in 0..4 {
        ids.push(
            hub.post(
                &alice,
                &PostRequest {
                    project: Some("infra".to_string()),
                    ..post("topic:coordination", &format!("Thread {index}"))
                },
                now(),
            )
            .unwrap()
            .thread
            .id,
        );
    }
    for id in &ids[..3] {
        hub.set_thread_meta(&eric, id, &set(None, None, None, Some(true)), false, now())
            .unwrap();
    }
    let refused = hub
        .set_thread_meta(
            &eric,
            &ids[3],
            &set(None, None, None, Some(true)),
            false,
            now(),
        )
        .unwrap_err();
    assert!(
        matches!(&refused, HubError::PermissionDenied(m) if m.contains("3 pinned threads")),
        "{refused:?}"
    );
    // Archiving a pinned thread frees its place.
    hub.set_thread_meta(
        &eric,
        &ids[0],
        &set(None, None, Some(true), None),
        false,
        now(),
    )
    .unwrap();
    let records = hub.store().read(0, 500).unwrap().records.len();
    let planned = hub
        .set_thread_meta(
            &eric,
            &ids[3],
            &set(None, Some("Renamed"), None, Some(true)),
            true,
            now(),
        )
        .unwrap();
    assert!(planned.dry_run);
    assert_eq!(planned.changes.len(), 2);
    assert_eq!(hub.store().read(0, 500).unwrap().records.len(), records);
    assert!(!row(hub, &ids[3], now()).pinned);
}

/// Four threads of `alice` in `infra`, the first three pinned by eric, and
/// one in Shop-App.
fn full_infra(hub: &Hub) -> (Vec<String>, String) {
    let eric = HubCaller::human("eric");
    let alice = writer("01ALICE", "alice");
    let start = |project: &str, title: &str| {
        hub.post(
            &alice,
            &PostRequest {
                project: Some(project.to_string()),
                ..post("topic:coordination", title)
            },
            now(),
        )
        .unwrap()
        .thread
        .id
    };
    let ids: Vec<String> = (0..3)
        .map(|i| start("infra", &format!("Pinned {i}")))
        .collect();
    for id in &ids {
        hub.set_thread_meta(&eric, id, &set(None, None, None, Some(true)), false, now())
            .unwrap();
    }
    (ids, start("Shop-App", "Elsewhere"))
}

#[test]
fn a_pin_and_a_move_in_one_call_count_the_target_project() {
    let fixture = fixture(meta_config());
    let hub = &fixture.hub;
    let eric = HubCaller::human("eric");
    let (_, shop) = full_infra(hub);
    let outcome = hub
        .set_thread_meta(
            &eric,
            &shop,
            &set(Some("infra"), None, None, Some(true)),
            false,
            now(),
        )
        .unwrap();
    // The move goes through; the pin, into a full project, does not.
    assert_eq!(outcome.changes.keys().collect::<Vec<_>>(), ["project"]);
    assert_eq!(outcome.skipped[0].key, "pinned");
    let thread = row(hub, &shop, now());
    assert_eq!(thread.project.as_deref(), Some("infra"));
    assert!(!thread.pinned);
}

#[test]
fn a_pinned_thread_is_not_moved_into_a_full_project() {
    let fixture = fixture(meta_config());
    let hub = &fixture.hub;
    let eric = HubCaller::human("eric");
    let (_, shop) = full_infra(hub);
    hub.set_thread_meta(
        &eric,
        &shop,
        &set(None, None, None, Some(true)),
        false,
        now(),
    )
    .unwrap();
    let refused = hub
        .set_thread_meta(
            &eric,
            &shop,
            &set(Some("infra"), None, None, None),
            false,
            now(),
        )
        .unwrap_err();
    assert!(
        matches!(&refused, HubError::PermissionDenied(m) if m.contains("3 pinned threads")),
        "{refused:?}"
    );
    assert_eq!(row(hub, &shop, now()).project.as_deref(), Some("Shop-App"));
    // Unpinned, it moves.
    hub.set_thread_meta(
        &eric,
        &shop,
        &set(Some("infra"), None, None, Some(false)),
        false,
        now(),
    )
    .unwrap();
    assert_eq!(row(hub, &shop, now()).project.as_deref(), Some("infra"));
}

#[test]
fn a_pinned_thread_back_from_the_archive_into_a_full_project_loses_its_pin() {
    let fixture = fixture(meta_config());
    let hub = &fixture.hub;
    let eric = HubCaller::human("eric");
    let alice = writer("01ALICE", "alice");
    let (ids, _) = full_infra(hub);
    // Archive a pinned thread, and pin another in its place.
    hub.set_thread_meta(
        &eric,
        &ids[0],
        &set(None, None, Some(true), None),
        false,
        now(),
    )
    .unwrap();
    let fourth = hub
        .post(
            &alice,
            &PostRequest {
                project: Some("infra".to_string()),
                ..post("topic:coordination", "Fourth")
            },
            now(),
        )
        .unwrap()
        .thread
        .id;
    hub.set_thread_meta(
        &eric,
        &fourth,
        &set(None, None, None, Some(true)),
        false,
        now(),
    )
    .unwrap();
    // Un-archiving it by hand is refused while the project is full.
    let refused = hub
        .set_thread_meta(
            &eric,
            &ids[0],
            &set(None, None, Some(false), None),
            false,
            now(),
        )
        .unwrap_err();
    assert!(
        matches!(refused, HubError::PermissionDenied(_)),
        "{refused:?}"
    );
    // A post by someone else brings it back, unpinned, and a rebuild agrees.
    hub.post(
        &alice,
        &PostRequest {
            thread: Some(ids[0].clone()),
            body: "Still happening".to_string(),
            ..PostRequest::default()
        },
        now(),
    )
    .unwrap();
    let thread = row(hub, &ids[0], now());
    assert!(thread.archived_by.is_none());
    assert!(!thread.pinned);
    hub.rebuild(now()).unwrap();
    let thread = row(hub, &ids[0], now());
    assert!(thread.archived_by.is_none());
    assert!(!thread.pinned);
}

#[test]
fn skipped_keys_say_whether_they_were_refused() {
    let fixture = fixture(meta_config());
    let hub = &fixture.hub;
    let alice = writer("01ALICE", "alice");
    let thread = hub
        .post(&alice, &post("topic:coordination", "Mine"), now())
        .unwrap()
        .thread
        .id;
    // The starter renames; pinning is not hers to do; the project it has
    // already is no refusal.
    hub.set_thread_meta(
        &alice,
        &thread,
        &set(Some("infra"), None, None, None),
        false,
        now(),
    )
    .unwrap();
    let outcome = hub
        .set_thread_meta(
            &alice,
            &thread,
            &set(Some("infra"), Some("Renamed"), None, Some(true)),
            false,
            now(),
        )
        .unwrap();
    let flags: Vec<(&str, bool)> = outcome
        .skipped
        .iter()
        .map(|skip| (skip.key.as_str(), skip.refused))
        .collect();
    assert_eq!(flags, [("project", false), ("pinned", true)]);
    // `incident` is refused to an agent outside triage, whatever the wording.
    let refused = hub
        .set_thread_meta(
            &alice,
            &thread,
            &ThreadMetaFields {
                thread_type: Some(Some("incident".to_string())),
                ..ThreadMetaFields::default()
            },
            false,
            now(),
        )
        .unwrap_err();
    assert!(
        matches!(refused, HubError::PermissionDenied(_)),
        "{refused:?}"
    );
}

#[test]
fn a_grant_s_thread_changes_are_rate_limited_and_a_person_s_are_not() {
    let mut config = meta_config();
    config.limits.meta_per_hour = 2;
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let alice = writer("01ALICE", "alice");
    let id = hub
        .post(&alice, &post("topic:coordination", "Hi"), now())
        .unwrap()
        .thread
        .id;
    for title in ["One", "Two"] {
        hub.set_thread_meta(
            &alice,
            &id,
            &set(None, Some(title), None, None),
            false,
            now(),
        )
        .unwrap();
    }
    let limited = hub
        .set_thread_meta(
            &alice,
            &id,
            &set(None, Some("Three"), None, None),
            false,
            now(),
        )
        .unwrap_err();
    assert!(
        matches!(&limited, HubError::RateLimited { message, .. } if message.contains("meta_per_hour")),
        "{limited:?}"
    );
    for title in ["A", "B", "C"] {
        hub.set_thread_meta(
            &HubCaller::human("eric"),
            &id,
            &set(None, Some(title), None, None),
            false,
            now(),
        )
        .unwrap();
    }
}

#[test]
fn threads_of_no_ask_types_make_no_asks() {
    let fixture = fixture(meta_config());
    let hub = &fixture.hub;
    let alice = writer("01ALICE", "alice");
    // An expects_reply post starting a standup to a person makes no ask,
    // nor does a later one in it.
    let mut standup = PostRequest {
        project: Some("infra".to_string()),
        thread_type: Some("standup".to_string()),
        ..post("human:eric", "Yesterday, today, blockers?")
    };
    standup.expects_reply = true;
    let started = hub.post(&alice, &standup, now()).unwrap();
    assert!(started.post.ask.is_none());
    let mut again = reply(&started.thread.id, "Anything?");
    again.expects_reply = true;
    assert!(hub.post(&alice, &again, now()).unwrap().post.ask.is_none());

    // The migration pass skips a `test` thread's old question too, and
    // still turns a chat thread's into an ask.
    let legacy = |thread_type: Option<&str>, body: &str| {
        let mut question = PostRequest {
            project: Some("infra".to_string()),
            thread_type: thread_type.map(str::to_string),
            ..post("human:eric", body)
        };
        question.expects_reply = true;
        let mut records = match hub.prepare_post(&alice, &question, now()).unwrap() {
            PreparedPost::New { records, .. } => records,
            PreparedPost::Replay(_) => unreachable!(),
        };
        for record in &mut records {
            if record.kind == TYPE_POST_CREATED {
                record.data.as_object_mut().unwrap().remove("ask");
            }
        }
        hub.store().append(&records).unwrap();
        records
            .iter()
            .find(|record| record.kind == TYPE_POST_CREATED)
            .unwrap()
            .id
            .clone()
    };
    let test_post = legacy(Some("test"), "Did the probe pass?");
    let chat_post = legacy(None, "Ship it?");
    assert!(hub
        .ask_detail(&HubCaller::human("eric"), &test_post, later(1))
        .is_err());
    assert_eq!(
        hub.ask_detail(&HubCaller::human("eric"), &chat_post, later(1))
            .unwrap()
            .state,
        "pending"
    );
    // The fold never reads the setting: a hub that skips chat threads
    // rebuilds the same asks.
    let mut other_config = meta_config();
    other_config.no_ask_types = Some(vec!["chat".to_string(), "test".to_string()]);
    let other = Hub::with_store(
        other_config,
        hub.store_arc(),
        HubIndex::at(fixture.directory.join("other.sqlite")),
    );
    assert_eq!(
        other
            .ask_detail(&HubCaller::human("eric"), &chat_post, later(2))
            .unwrap()
            .state,
        "pending"
    );
}

fn list(hub: &Hub, caller: &HubCaller, query: ThreadQuery) -> Vec<ThreadView> {
    hub.thread_rows(caller, &ThreadQuery { limit: 50, ..query }, now())
        .unwrap()
        .threads
}

fn ids(threads: &[ThreadView]) -> Vec<String> {
    threads.iter().map(|thread| thread.id.clone()).collect()
}

#[test]
fn rows_show_project_type_audience_waiting_on_and_no_owner() {
    let fixture = fixture(meta_config());
    let hub = &fixture.hub;
    let alice = writer("01ALICE", "alice");
    let bob = writer("01BOB", "bob");
    let eric = HubCaller::human("eric");

    // A report only its starter posted in has no owner, and its first
    // post's kind shows as a tag.
    let report = hub
        .post(
            &alice,
            &PostRequest {
                project: Some("infra".to_string()),
                thread_type: Some("report".to_string()),
                ..post("topic:coordination", "# Disk full\nOn the build host.")
            },
            now(),
        )
        .unwrap()
        .thread;
    assert_eq!(report.audience, "#coordination");
    assert_eq!(report.starter.as_ref().unwrap().grant, "alice");
    let shown = hub
        .thread(&eric, &report.id, None, 50, now())
        .unwrap()
        .thread;
    assert_eq!(shown.thread_type, "report");
    assert_eq!(shown.shown_type, "report");
    assert_eq!(shown.report_kind.as_deref(), Some("message"));
    assert_eq!(shown.project.as_deref(), Some("infra"));
    assert_eq!(shown.project_own.as_deref(), Some("infra"));
    assert!(shown.no_owner);
    // A second post by the starter keeps it so; a reply by anyone else
    // gives it an owner.
    hub.post(&alice, &reply(&report.id, "Still full."), now())
        .unwrap();
    assert!(
        hub.thread(&eric, &report.id, None, 50, now())
            .unwrap()
            .thread
            .no_owner
    );
    hub.post(&bob, &reply(&report.id, "Looking."), now())
        .unwrap();
    assert!(
        !hub.thread(&eric, &report.id, None, 50, now())
            .unwrap()
            .thread
            .no_owner
    );

    // A pending ask makes a chat thread show `ask`, waiting on its
    // addressee; resolving it withdraws the asker's own asks.
    let asked = hub
        .ask(
            &alice,
            &AskRequest {
                to: Some("@owner".parse().unwrap()),
                kind: Some(AskType::Decision),
                title: "Ship it?".to_string(),
                body: "Ship the release?".to_string(),
                choices: vec!["ship".to_string(), "hold".to_string()],
                ..AskRequest::default()
            },
            now(),
        )
        .unwrap();
    let thread = &asked.ask.thread;
    let as_eric = hub.thread(&eric, thread, None, 50, now()).unwrap();
    assert_eq!(as_eric.thread.audience, "@owner");
    assert_eq!(as_eric.thread.shown_type, "ask");
    assert_eq!(as_eric.thread.waiting_on.as_deref(), Some("@owner"));
    assert!(as_eric.thread.waiting_on_me);
    assert_eq!(as_eric.own_pending_asks, 0);
    let as_alice = hub.thread(&alice, thread, None, 50, now()).unwrap();
    assert!(!as_alice.thread.waiting_on_me);
    assert_eq!(as_alice.own_pending_asks, 1);
    let item = &hub.inbox(&eric, None, 50, now()).unwrap();
    let ask_item = item
        .items
        .iter()
        .find(|item| item.post.thread == *thread)
        .unwrap();
    assert_eq!(ask_item.thread_type, "chat");
    assert_eq!(ask_item.audience, "@owner");
    let pending = hub
        .asks(&eric, super::asks::AskFilter::NeedsMe, now())
        .unwrap();
    assert_eq!(pending.asks[0].audience, "@owner");
    assert_eq!(pending.asks[0].thread_type, "chat");
    assert_eq!(pending.asks[0].starter.as_ref().unwrap().grant, "alice");

    // A thread to a person is for them, by name: never "direct".
    let direct = hub
        .post(&alice, &post("human:eric", "A word?"), now())
        .unwrap()
        .thread;
    assert_eq!(direct.audience, "eric");
    let to_grant = hub
        .post(&alice, &post("grant:bob", "Yours?"), now())
        .unwrap()
        .thread;
    assert_eq!(to_grant.audience, "bob");
}

#[test]
#[allow(clippy::too_many_lines)] // one list, every filter
fn lists_filter_by_project_and_archive_and_put_pinned_threads_first() {
    let fixture = fixture(meta_config());
    let hub = &fixture.hub;
    let alice = writer("01ALICE", "alice");
    let eric = HubCaller::human("eric");
    let start = |project: Option<&str>, title: &str| {
        hub.post(
            &alice,
            &PostRequest {
                project: project.map(str::to_string),
                ..post("topic:coordination", &format!("# {title}\nBody."))
            },
            now(),
        )
        .unwrap()
        .thread
        .id
    };
    let first = start(Some("infra"), "First");
    let second = start(Some("Shop-App"), "Second");
    let third = start(None, "Third");
    let fourth = start(Some("infra"), "Fourth");

    // Newest activity first; a pinned thread before them.
    assert_eq!(
        ids(&list(hub, &eric, ThreadQuery::default())),
        [fourth.clone(), third.clone(), second.clone(), first.clone()]
    );
    hub.set_thread_meta(
        &eric,
        &first,
        &set(None, None, None, Some(true)),
        false,
        now(),
    )
    .unwrap();
    let rows = list(hub, &eric, ThreadQuery::default());
    assert_eq!(
        ids(&rows),
        [first.clone(), fourth.clone(), third.clone(), second.clone()]
    );
    assert!(rows[0].pinned);

    // By project, case-insensitively, and `none` for threads without one.
    let query = |project: &str| ThreadQuery {
        project: Some(project.to_string()),
        ..ThreadQuery::default()
    };
    assert_eq!(
        ids(&list(hub, &eric, query("INFRA"))),
        [first.clone(), fourth.clone()]
    );
    assert_eq!(
        ids(&list(hub, &eric, query("none"))),
        std::slice::from_ref(&third)
    );

    // Archived threads leave the default list.
    hub.set_thread_meta(
        &eric,
        &second,
        &set(None, None, Some(true), None),
        false,
        now(),
    )
    .unwrap();
    assert!(!ids(&list(hub, &eric, ThreadQuery::default())).contains(&second));
    let only = list(
        hub,
        &eric,
        ThreadQuery {
            archived: ArchivedFilter::Only,
            ..ThreadQuery::default()
        },
    );
    assert_eq!(ids(&only), std::slice::from_ref(&second));
    assert!(only[0].archived);
    assert_eq!(only[0].archived_by.as_deref(), Some("human:eric"));
    assert_eq!(
        list(
            hub,
            &eric,
            ThreadQuery {
                archived: ArchivedFilter::Include,
                ..ThreadQuery::default()
            }
        )
        .len(),
        4
    );
    assert!("never".parse::<ArchivedFilter>().is_err());

    // Paging by activity: pinned threads come on the first page only.
    let page = hub
        .thread_rows(
            &eric,
            &ThreadQuery {
                limit: 2,
                ..ThreadQuery::default()
            },
            now(),
        )
        .unwrap();
    assert_eq!(ids(&page.threads), [first.clone(), fourth.clone()]);
    let rest = hub
        .thread_rows(
            &eric,
            &ThreadQuery {
                limit: 2,
                before: page.next_before,
                ..ThreadQuery::default()
            },
            now(),
        )
        .unwrap();
    assert_eq!(ids(&rest.threads), std::slice::from_ref(&third));
}

#[test]
fn the_feed_is_for_you_when_the_thread_is_addressed_to_you() {
    let fixture = fixture(meta_config());
    let hub = &fixture.hub;
    let alice = writer("01ALICE", "alice");
    let eric = HubCaller::human("eric");
    let to_owner = hub
        .post(&alice, &post("@owner", "Owner, a word."), now())
        .unwrap()
        .thread
        .id;
    let in_topic = hub
        .post(&alice, &post("topic:coordination", "# News\nFYI."), now())
        .unwrap()
        .thread
        .id;
    let feed = hub.feed(&eric, 0, 50, now()).unwrap();
    let for_you = |thread: &str| {
        feed.events
            .iter()
            .find(|event| event.data["thread"] == thread)
            .map(|event| event.data["for_you"].clone())
    };
    assert_eq!(for_you(&to_owner), Some(serde_json::Value::Bool(true)));
    // A topic thread the reader never posted in is not theirs.
    assert_ne!(for_you(&in_topic), Some(serde_json::Value::Bool(true)));
    let event = feed
        .events
        .iter()
        .find(|event| event.data["thread"] == to_owner.as_str())
        .unwrap();
    assert_eq!(event.data["audience"], "@owner");
    assert_eq!(event.data["thread_type"], "chat");
    assert_eq!(event.data["addressed"], true);
    // Having posted makes a later post for the reader, not addressed.
    hub.post(
        &eric,
        &PostRequest {
            thread: Some(in_topic.clone()),
            body: "Noted.".to_string(),
            ..PostRequest::default()
        },
        now(),
    )
    .unwrap();
    let after = hub.feed(&eric, 0, 50, now()).unwrap().tail;
    hub.post(
        &alice,
        &PostRequest {
            thread: Some(in_topic.clone()),
            body: "Ship it?".to_string(),
            expects_reply: true,
            ..PostRequest::default()
        },
        now(),
    )
    .unwrap();
    let feed = hub.feed(&eric, after, 50, now()).unwrap();
    let event = feed
        .events
        .iter()
        .find(|event| event.data["thread"] == in_topic.as_str())
        .unwrap();
    assert_eq!(event.data["for_you"], true);
    assert_eq!(event.data["addressed"], false);
}
