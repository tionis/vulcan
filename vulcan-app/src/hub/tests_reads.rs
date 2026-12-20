//! Per-thread read positions (`reads.rs`).

use super::*;

fn web() -> HubCaller {
    HubCaller::human_via("eric", "web")
}

fn seconds(count: i64) -> jiff::Timestamp {
    now()
        .checked_add(jiff::SignedDuration::from_secs(count))
        .unwrap()
}

/// The records in the stream, by type.
fn records_of(fixture: &Fixture, kind: &str) -> Vec<serde_json::Value> {
    fixture
        .hub
        .store()
        .read(0, 500)
        .unwrap()
        .records
        .into_iter()
        .filter(|(_, record)| record.kind == kind)
        .map(|(_, record)| record.data)
        .collect()
}

/// The index's thread positions, as `(reader, thread, position)`.
fn thread_positions(hub: &Hub, at: jiff::Timestamp) -> Vec<(String, String, u64)> {
    let connection = hub.connection(at).unwrap();
    let mut statement = connection
        .prepare("SELECT reader, thread, position FROM thread_positions ORDER BY reader, thread")
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

#[test]
fn opening_a_thread_marks_only_that_thread_read() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent_a = writer("01A", "claude-code@normandy");
    let eric = web();

    let older = hub.post(&agent_a, &post("@owner", "Older"), now()).unwrap();
    let first = hub
        .post(&agent_a, &post("@owner", "Standup"), now())
        .unwrap();
    hub.post(&agent_a, &reply(&first.thread.id, "- **done**"), now())
        .unwrap();
    assert_eq!(hub.unread(&eric, now()).unwrap(), 3);

    // The newer thread is read; the older one stays unread, and the stream
    // position stops just below it.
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
    assert_eq!(ids, [older.thread.id.as_str()]);
    assert_eq!(listed.position, older.post.position - 1);
    let page = hub.inbox(&eric, None, 10, now()).unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].post.body, "Older");

    // A new post brings the thread back. Asking for less than is in force
    // answers what is in force; marking it again writes nothing more.
    let more = hub
        .post(&agent_a, &reply(&first.thread.id, "one more"), now())
        .unwrap();
    assert_eq!(hub.unread(&eric, now()).unwrap(), 2);
    let back = hub
        .mark_thread_read(&eric, &first.thread.id, Some(0), now())
        .unwrap();
    assert_eq!((back.position, back.unread), (read.position, 2));
    hub.mark_thread_read(&eric, &first.thread.id, None, now())
        .unwrap();
    let written = records_of(&fixture, record::TYPE_THREAD_READ).len();
    let again = hub
        .mark_thread_read(&eric, &first.thread.id, None, now())
        .unwrap();
    assert_eq!(again.position, more.post.position);
    assert_eq!(
        records_of(&fixture, record::TYPE_THREAD_READ).len(),
        written
    );
    assert_eq!(hub.unread(&eric, now()).unwrap(), 1);

    // A person reads as themselves on every transport; a thread the caller
    // may not see is refused.
    assert_eq!(hub.unread(&HubCaller::human("eric"), now()).unwrap(), 1);
    let stranger = writer("01S", "stranger");
    assert!(matches!(
        hub.mark_thread_read(&stranger, &older.thread.id, None, now()),
        Err(HubError::Argument { .. })
    ));

    // The fold survives a rebuild of the index from the stream.
    let reopened = open_at(&fixture.directory, config());
    std::fs::remove_file(fixture.directory.join("index.sqlite")).unwrap();
    assert_eq!(reopened.unread(&eric, now()).unwrap(), 1);
}

#[test]
fn a_thread_with_nothing_unread_writes_no_record() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent_a = writer("01A", "claude-code@normandy");
    // Eric's own thread, and a topic thread outside his inbox.
    let own = hub
        .post(&web(), &post("topic:coordination", "Mine"), now())
        .unwrap();
    let topic = hub
        .post(&agent_a, &post("topic:coordination", "Not for Eric"), now())
        .unwrap();
    for thread in [&own.thread.id, &topic.thread.id] {
        let read = hub.mark_thread_read(&web(), thread, None, now()).unwrap();
        assert_eq!(read.unread, 0);
    }
    assert!(records_of(&fixture, record::TYPE_THREAD_READ).is_empty());
    assert!(records_of(&fixture, record::TYPE_POSITION_SET).is_empty());
}

#[test]
fn a_thread_read_still_reaches_the_feed() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent_a = writer("01A", "claude-code@normandy");
    let tail = hub.store().bounds().unwrap().next.saturating_sub(1);
    let started = hub
        .post(&agent_a, &post("@owner", "Deploy?"), now())
        .unwrap();
    hub.mark_thread_read(&web(), &started.thread.id, None, now())
        .unwrap();
    assert_eq!(hub.unread(&web(), now()).unwrap(), 0);
    // Telegram, webhooks and the channel read the feed with their own
    // cursor: the post is delivered there all the same.
    let telegram = HubCaller::human_via("eric", "telegram");
    let feed = hub.feed(&telegram, tail, 10, now()).unwrap();
    let posts: Vec<_> = feed
        .events
        .iter()
        .filter(|event| event.kind == "post.created")
        .collect();
    assert_eq!(posts.len(), 1, "{feed:?}");
}

#[test]
fn a_thread_read_stops_before_an_answer_that_may_be_taken_back() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent_a = agent("01A", "agent@host", &HubPermissionConfig::everything());
    let asked = hub
        .ask(
            &agent_a,
            &AskRequest {
                to: Some("human:eric".parse().unwrap()),
                kind: Some(AskType::Decision),
                title: "Ship?".to_string(),
                choices: vec!["Ship".to_string(), "Wait".to_string()],
                ..AskRequest::default()
            },
            now(),
        )
        .unwrap();
    let answered = hub
        .answer_ask(
            &web(),
            &asked.ask.id,
            &AnswerInput {
                choice: Some("Ship".to_string()),
                text: None,
            },
            seconds(1),
        )
        .unwrap();
    let held = answered.post.as_ref().unwrap().position;
    // A reply after the answer, still inside its retract window.
    let later = hub
        .post(&agent_a, &reply(&asked.ask.thread, "Thanks"), seconds(2))
        .unwrap();
    let read = hub
        .mark_thread_read(&web(), &asked.ask.thread, None, seconds(2))
        .unwrap();
    assert!(read.position < held, "{read:?} held at {held}");
    // Once the window closed, the reply is unread.
    let listed = hub.inbox_threads(&web(), 10, seconds(30)).unwrap();
    assert_eq!(listed.threads.len(), 1, "{listed:?}");
    assert_eq!(listed.threads[0].last_position, later.post.position);
}

#[test]
fn subscribed_changes_stay_unread_and_bound_the_stream_position() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent_a = writer("01A", "claude-code@normandy");
    hub.subscribe(&web(), &subscribe(|r| r.paths = vec!["**".into()]), now())
        .unwrap();
    hub.record_wiki_changes(
        &[WikiChange {
            path: "A.md".to_string(),
            change: ChangeKind::Modified,
            from: None,
        }],
        None,
        now(),
    )
    .unwrap();
    let started = hub.post(&agent_a, &post("@owner", "Hi"), now()).unwrap();
    assert_eq!(hub.unread(&web(), now()).unwrap(), 2);
    hub.mark_thread_read(&web(), &started.thread.id, None, now())
        .unwrap();
    let page = hub.inbox(&web(), None, 10, now()).unwrap();
    assert_eq!(page.events.len(), 1, "{page:?}");
    assert!(page.position < page.events[0].position);
    assert_eq!(hub.unread(&web(), now()).unwrap(), 1);
}

#[test]
fn thread_positions_belong_to_their_reader_and_are_dropped() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let poster = writer("01P", "poster@host");
    let mut reader = writer("01R", "reader@host");
    reader.session = Some("one".to_string());
    let mut other_session = reader.clone();
    other_session.session = Some("two".to_string());
    // The grant makes itself known to the hub by posting.
    hub.post(&reader, &post("topic:coordination", "Hello"), now())
        .unwrap();
    let older = hub
        .post(&poster, &post("grant:reader@host", "First"), now())
        .unwrap();
    let newer = hub
        .post(&poster, &post("grant:reader@host", "Second"), now())
        .unwrap();
    hub.mark_thread_read(&reader, &newer.thread.id, None, now())
        .unwrap();
    assert_eq!(hub.unread(&reader, now()).unwrap(), 1);
    // Another session of the grant has its own positions (and reads session
    // one's hello as unread).
    assert_eq!(hub.unread(&other_session, now()).unwrap(), 3);
    let rows = thread_positions(hub, now());
    assert_eq!(
        rows,
        [(
            "session:one/01R".to_string(),
            newer.thread.id.clone(),
            newer.post.position
        )]
    );

    // Marking the inbox read passes the thread position, which is dropped.
    hub.inbox(&reader, Some(newer.post.position), 10, now())
        .unwrap();
    assert!(thread_positions(hub, now()).is_empty());

    // Revoking the grant drops its positions. (An unread post older than
    // the marked thread keeps the stream position from passing it.)
    hub.post(&poster, &reply(&older.thread.id, "Again"), now())
        .unwrap();
    let third = hub
        .post(&poster, &post("grant:reader@host", "Third"), now())
        .unwrap();
    hub.mark_thread_read(&reader, &third.thread.id, None, now())
        .unwrap();
    assert_eq!(thread_positions(hub, now()).len(), 1);
    hub.note_grant_revoked("01R", now()).unwrap();
    assert!(thread_positions(hub, now()).is_empty());
}

#[test]
fn a_session_thread_position_is_forgotten_after_ninety_days() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let poster = writer("01P", "poster@host");
    let mut reader = writer("01R", "reader@host");
    reader.session = Some("one".to_string());
    hub.post(&reader, &post("topic:coordination", "Hello"), now())
        .unwrap();
    hub.post(&poster, &post("grant:reader@host", "First"), now())
        .unwrap();
    let newer = hub
        .post(&poster, &post("grant:reader@host", "Second"), now())
        .unwrap();
    hub.mark_thread_read(&reader, &newer.thread.id, None, now())
        .unwrap();
    assert_eq!(thread_positions(hub, now()).len(), 1);
    let much_later = now()
        .checked_add(jiff::SignedDuration::from_hours(91 * 24))
        .unwrap();
    // The prune runs when the index folds; any new record does.
    hub.post(&poster, &post("topic:coordination", "Tick"), much_later)
        .unwrap();
    assert!(thread_positions(hub, much_later).is_empty());
}

#[test]
fn thread_reads_are_rate_limited_per_reader() {
    // Each mark here reads the only unread thread, so compaction folds it
    // into the stream position and deletes its row at once: the limit must
    // count the marks themselves. Topic threads come from several agents,
    // each under its own post limit.
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let reader = agent("01R", "reader@host", &HubPermissionConfig::everything());
    hub.subscribe(
        &reader,
        &subscribe(|request| request.topics = vec!["coordination".into()]),
        now(),
    )
    .unwrap();
    let agents: Vec<HubCaller> = (0..6)
        .map(|index| writer(&format!("01P{index}"), &format!("agent{index}@host")))
        .collect();
    let mut thread = String::new();
    for index in 0..=MAX_THREAD_READS_PER_HOUR {
        let agent = &agents[usize::try_from(index).unwrap() % agents.len()];
        thread = hub
            .post(agent, &post("topic:coordination", "Hi"), now())
            .unwrap()
            .thread
            .id;
        if index == MAX_THREAD_READS_PER_HOUR {
            break;
        }
        hub.mark_thread_read(&reader, &thread, None, now()).unwrap();
    }
    let rows: u64 = hub
        .connection(now())
        .unwrap()
        .query_row("SELECT COUNT(*) FROM thread_positions", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(rows, 0, "compaction deleted the rows");
    assert!(matches!(
        hub.mark_thread_read(&reader, &thread, None, now()),
        Err(HubError::RateLimited { .. })
    ));
    // A new session label of the same grant counts with it.
    let mut session = reader.clone();
    session.session = Some("fresh-label".to_string());
    assert!(matches!(
        hub.mark_thread_read(&session, &thread, None, now()),
        Err(HubError::RateLimited { .. })
    ));
    // The marks were made in the 18:00 hour, so they count through 19:59:
    // refused an hour on, with the true time to retry.
    let refused = hub.mark_thread_read(&reader, &thread, None, later(61));
    let Err(HubError::RateLimited {
        message,
        retry_after,
    }) = refused
    else {
        panic!("not refused: {refused:?}");
    };
    assert_eq!(retry_after, "2026-12-06T20:00:00.000Z");
    assert!(
        message.contains("this and the last clock hour"),
        "{message}"
    );
    // A rebuilt index counts the same marks.
    let rebuilt = Hub::with_store(
        config(),
        hub.store_arc(),
        HubIndex::at(fixture.directory.join("rebuilt.sqlite")),
    );
    assert!(matches!(
        rebuilt.mark_thread_read(&reader, &thread, None, later(61)),
        Err(HubError::RateLimited { .. })
    ));
    // At `retry_after` it is allowed.
    assert!(hub
        .mark_thread_read(&reader, &thread, None, later(120))
        .is_ok());
}

#[test]
fn thread_reads_by_people_are_not_limited() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent_a = writer("01A", "claude-code@normandy");
    let started = hub.post(&agent_a, &post("@owner", "Hi"), now()).unwrap();
    {
        let connection = hub.connection(now()).unwrap();
        connection
            .execute(
                "INSERT INTO thread_read_counts (principal, hour, count) VALUES (?1, ?2, ?3)",
                rusqlite::params![
                    "human:eric",
                    index::read_hour(now()),
                    MAX_THREAD_READS_PER_HOUR
                ],
            )
            .unwrap();
    }
    assert!(hub
        .mark_thread_read(&web(), &started.thread.id, None, now())
        .is_ok());
}

#[test]
fn the_inbox_lists_and_clears_what_the_unread_count_counts() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent_a = agent("01A", "agent@host", &HubPermissionConfig::everything());
    hub.subscribe(&web(), &subscribe(|r| r.paths = vec!["**".into()]), now())
        .unwrap();
    let started = hub.post(&agent_a, &post("@owner", "Hi"), now()).unwrap();
    hub.record_wiki_changes(
        &[WikiChange {
            path: "A.md".to_string(),
            change: ChangeKind::Modified,
            from: None,
        }],
        None,
        now(),
    )
    .unwrap();
    // The reproduction: the only unread thread is opened, a change is left.
    hub.mark_thread_read(&web(), &started.thread.id, None, now())
        .unwrap();
    let listed = hub.inbox_threads(&web(), 10, now()).unwrap();
    assert!(listed.threads.is_empty());
    assert_eq!(listed.events.len(), 1, "{listed:?}");
    assert_eq!(listed.unread_items, hub.unread(&web(), now()).unwrap());
    assert_eq!(listed.unread_items, 1);
    assert_eq!(listed.read_through, listed.events[0].position);
    hub.inbox(&web(), Some(listed.read_through), 1, now())
        .unwrap();
    assert_eq!(hub.unread(&web(), now()).unwrap(), 0);

    // An asker's settled ask is listed and cleared the same way.
    let asked = hub
        .ask(
            &agent_a,
            &AskRequest {
                to: Some("human:eric".parse().unwrap()),
                kind: Some(AskType::Decision),
                title: "Ship?".to_string(),
                choices: vec!["Ship".to_string(), "Wait".to_string()],
                ..AskRequest::default()
            },
            now(),
        )
        .unwrap();
    hub.inbox(&agent_a, Some(asked.ask.position), 10, seconds(1))
        .unwrap();
    hub.answer_ask(
        &web(),
        &asked.ask.id,
        &AnswerInput {
            choice: Some("Ship".to_string()),
            text: None,
        },
        seconds(1),
    )
    .unwrap();
    let later = seconds(30);
    let listed = hub.inbox_threads(&agent_a, 10, later).unwrap();
    assert_eq!(listed.unread_items, hub.unread(&agent_a, later).unwrap());
    assert_eq!(listed.asks.len(), 1, "{listed:?}");
    hub.inbox(&agent_a, Some(listed.read_through), 1, later)
        .unwrap();
    assert_eq!(hub.unread(&agent_a, later).unwrap(), 0);
}

#[test]
fn marks_of_the_last_hour_alone_free_up_when_the_next_starts() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent_a = writer("01A", "claude-code@normandy");
    let reader = agent("01R", "reader@host", &HubPermissionConfig::everything());
    hub.post(&reader, &post("topic:coordination", "Here"), now())
        .unwrap();
    let started = hub.post(&agent_a, &post("grant:reader@host", "Hi"), now());
    let thread = started.unwrap().thread.id;
    {
        let connection = hub.connection(now()).unwrap();
        connection
            .execute(
                "INSERT INTO thread_read_counts (principal, hour, count) VALUES ('grant:01R', ?1, ?2)",
                rusqlite::params![
                    index::read_hour(later(-30)),
                    MAX_THREAD_READS_PER_HOUR
                ],
            )
            .unwrap();
    }
    // 600 marks in the 17:00 hour, none in this one: retry at 19:00.
    let refused = hub.mark_thread_read(&reader, &thread, None, later(10));
    assert!(
        matches!(&refused, Err(HubError::RateLimited { retry_after, .. }) if retry_after == "2026-12-06T19:00:00.000Z"),
        "{refused:?}"
    );
    assert!(hub
        .mark_thread_read(&reader, &thread, None, later(60))
        .is_ok());
}

#[test]
fn a_rotated_token_keeps_its_predecessor_s_mark_budget() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let poster = writer("01A", "claude-code@normandy");
    let old = agent("01OLD", "old@host", &HubPermissionConfig::everything());
    hub.subscribe(
        &old,
        &subscribe(|request| request.topics = vec!["coordination".into()]),
        now(),
    )
    .unwrap();
    hub.post(&poster, &post("topic:coordination", "One"), now())
        .unwrap();
    let second = hub
        .post(&poster, &post("topic:coordination", "Two"), now())
        .unwrap()
        .thread
        .id;
    // Opening the second leaves the first unread, so its row survives
    // compaction and the rebind carries it.
    hub.mark_thread_read(&old, &second, None, now()).unwrap();
    let new = agent("01NEW", "new@host", &HubPermissionConfig::everything());
    hub.bind_principal("01NEW", "01OLD", "cli@test", now())
        .unwrap();
    let counts = |principal: &str| -> u64 {
        hub.connection(now())
            .unwrap()
            .query_row(
                "SELECT IFNULL(SUM(count), 0) FROM thread_read_counts WHERE principal = ?1",
                [principal],
                |row| row.get(0),
            )
            .unwrap()
    };
    // The carried mark is not counted again under the new grant.
    assert_eq!(counts("grant:01OLD"), 1);
    assert_eq!(counts("grant:01NEW"), 0);
    // The old grant's marks count for the new one: at the limit, refused.
    hub.connection(now())
        .unwrap()
        .execute(
            "UPDATE thread_read_counts SET count = ?1 WHERE principal = 'grant:01OLD'",
            [MAX_THREAD_READS_PER_HOUR],
        )
        .unwrap();
    let third = hub
        .post(&poster, &post("topic:coordination", "Three"), now())
        .unwrap()
        .thread
        .id;
    assert!(hub.unread(&new, now()).unwrap() > 0);
    let refused = hub.mark_thread_read(&new, &third, None, now());
    assert!(
        matches!(refused, Err(HubError::RateLimited { .. })),
        "{refused:?}"
    );
}
