use std::collections::BTreeMap;
use std::sync::Arc;

use vulcan_core::{
    HubAccess, HubConfig, HubGrant, HubHumanConfig, HubLimitsConfig, HubNameScopeConfig,
    HubPermissionConfig, HubPermissionRules, HubTopicConfig,
};

use super::*;
use crate::hub::store::{AppendAck, ReadBatch, StreamBounds};

fn config() -> HubConfig {
    let mut config = HubConfig {
        enabled: true,
        ..HubConfig::default()
    };
    config.topics.insert(
        "coordination".to_string(),
        HubTopicConfig {
            description: "Cross-project coordination.".to_string(),
            kinds: Vec::new(),
        },
    );
    config.topics.insert(
        "feedback".to_string(),
        HubTopicConfig {
            description: "Problems with the setup.".to_string(),
            kinds: vec!["bug".to_string(), "idea".to_string()],
        },
    );
    config.humans.insert(
        "eric".to_string(),
        HubHumanConfig {
            me: Some("https://eric.example/".to_string()),
            delivery: vec!["web".to_string()],
            profile: None,
        },
    );
    config
        .roles
        .insert("owner".to_string(), vec!["human:eric".to_string()].into());
    config.webhooks.allowed_hosts = vec!["*.sprites.app".to_string()];
    config
}

fn webhook(url: &str) -> webhooks::WebhookRequest {
    webhooks::WebhookRequest {
        url: url.to_string(),
        secret: "0123456789abcdef0123".to_string(),
        ttl: None,
    }
}

struct Fixture {
    _temporary: tempfile::TempDir,
    directory: std::path::PathBuf,
    hub: Hub,
}

fn fixture(config: HubConfig) -> Fixture {
    let temporary = tempfile::tempdir().unwrap();
    let directory = temporary.path().join("hub");
    let hub = open_at(&directory, config);
    Fixture {
        _temporary: temporary,
        directory,
        hub,
    }
}

fn open_at(directory: &std::path::Path, config: HubConfig) -> Hub {
    let store = LocalLogStore::open(directory.join("local")).unwrap();
    Hub::with_store(
        config,
        Arc::new(store),
        HubIndex::at(directory.join("index.sqlite")),
    )
}

fn agent(key: &str, name: &str, permission: &HubPermissionConfig) -> HubCaller {
    HubCaller {
        grant_key: key.to_string(),
        grant_name: name.to_string(),
        session: None,
        human: None,
        access: HubGrant::from_config(permission),
        read_paths: None,
        read_profiles: Vec::new(),
        read_hooked: false,
    }
}

fn writer(key: &str, name: &str) -> HubCaller {
    agent(key, name, &HubPermissionConfig::post_all())
}

fn now() -> jiff::Timestamp {
    "2026-12-06T18:00:00Z".parse().unwrap()
}

fn later(minutes: i64) -> jiff::Timestamp {
    now()
        .checked_add(jiff::SignedDuration::from_mins(minutes))
        .unwrap()
}

fn post(to: &str, body: &str) -> PostRequest {
    PostRequest {
        to: Some(to.parse().unwrap()),
        body: body.to_string(),
        ..PostRequest::default()
    }
}

fn reply(thread: &str, body: &str) -> PostRequest {
    PostRequest {
        thread: Some(thread.to_string()),
        body: body.to_string(),
        ..PostRequest::default()
    }
}

#[test]
fn a_disabled_hub_does_not_open() {
    let temporary = tempfile::tempdir().unwrap();
    let paths = VaultPaths::new(temporary.path());
    assert_eq!(
        Hub::open(&paths, &HubConfig::default()).err(),
        Some(HubError::Disabled)
    );
}

#[test]
fn topic_threads_replies_and_the_inbox() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let alice = writer("01ALICE", "claude-code@normandy");
    let bob = writer("01BOB", "claude.ai");

    let started = hub
        .post(
            &alice,
            &post("topic:coordination", "# Sync design\nShall we?"),
            now(),
        )
        .unwrap();
    assert_eq!(started.thread.title, "Sync design");
    assert_eq!(started.thread.topic.as_deref(), Some("coordination"));
    assert_eq!(started.post.sender.display, "claude-code@normandy");
    assert!(!started.replayed);

    // Bob is not a participant, so the new topic thread is not in his inbox,
    // but he can find it in the topic and read it.
    assert_eq!(hub.unread(&bob, now()).unwrap(), 0);
    let listed = hub
        .threads(
            &bob,
            Some("coordination"),
            ThreadStateFilter::Open,
            None,
            10,
            now(),
        )
        .unwrap();
    assert_eq!(listed.threads.len(), 1);
    assert_eq!(
        listed.threads[0].participants,
        ["grant:claude-code@normandy"]
    );
    let read = hub
        .thread(&bob, &started.thread.id, None, 10, now())
        .unwrap();
    assert_eq!(read.posts.len(), 1);

    // His reply makes him a participant and lands in Alice's inbox.
    hub.post(&bob, &reply(&started.thread.id, "Yes."), now())
        .unwrap();
    assert_eq!(hub.unread(&alice, now()).unwrap(), 1);
    let inbox = hub.inbox(&alice, None, 10, now()).unwrap();
    assert_eq!(inbox.items.len(), 1);
    assert_eq!(inbox.items[0].post.body, "Yes.");
    assert_eq!(inbox.items[0].thread_title, "Sync design");
    assert_eq!(inbox.unread, 1);
    assert_eq!(inbox.position, 0);

    // Marking read moves the position; it never moves back.
    let marked = hub
        .inbox(&alice, Some(inbox.next_position), 10, now())
        .unwrap();
    assert!(marked.items.is_empty());
    assert_eq!(marked.unread, 0);
    assert_eq!(marked.position, inbox.next_position);
    let again = hub.inbox(&alice, Some(0), 10, now()).unwrap();
    assert_eq!(again.position, inbox.next_position);
    assert!(hub.inbox(&alice, Some(999), 10, now()).is_err());

    // Alice's own reply is not unread for her, but is for Bob.
    hub.post(&alice, &reply(&started.thread.id, "Good."), now())
        .unwrap();
    assert_eq!(hub.unread(&alice, now()).unwrap(), 0);
    assert_eq!(hub.unread(&bob, now()).unwrap(), 1);
}

#[test]
fn the_first_post_of_a_new_hub_reaches_its_reader() {
    let mut config = config();
    config.humans.insert(
        "ana".to_string(),
        HubHumanConfig {
            me: None,
            delivery: Vec::new(),
            profile: None,
        },
    );
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let eric = HubCaller::human("eric");
    // A person's post writes no grant record ahead of it, so it would be
    // the stream's first record without the header.
    let first = hub
        .post(&HubCaller::human("ana"), &post("@owner", "Hello"), now())
        .unwrap();
    assert!(first.post.position > 0);
    let records = hub.store().read(0, 10).unwrap().records;
    assert_eq!(records[0].1.kind, crate::hub::record::TYPE_STREAM_STARTED);
    let inbox = hub.inbox(&eric, None, 10, now()).unwrap();
    assert_eq!(inbox.items.len(), 1);
    assert_eq!(inbox.items[0].post.body, "Hello");
    assert_eq!(hub.unread(&eric, now()).unwrap(), 1);
    let feed = hub.feed(&eric, 0, 10, now()).unwrap();
    assert_eq!(feed.events.len(), 1);
    // Only a new stream gets a header.
    hub.post(&HubCaller::human("ana"), &post("@owner", "Again"), now())
        .unwrap();
    let records = hub.store().read(0, 10).unwrap().records;
    let headers = records
        .iter()
        .filter(|(_, record)| record.kind == crate::hub::record::TYPE_STREAM_STARTED)
        .count();
    assert_eq!(headers, 1);
}

#[test]
fn the_stream_records_its_format_and_newer_formats_are_refused() {
    use crate::hub::record::{HubFormatData, HubRecord, HUB_FORMAT, TYPE_HUB_FORMAT};
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let alice = writer("01A", "alice@host");
    hub.post(&alice, &post("topic:coordination", "One"), now())
        .unwrap();
    hub.post(&alice, &post("topic:coordination", "Two"), now())
        .unwrap();
    let formats = |hub: &Hub| {
        hub.store()
            .read(0, 100)
            .unwrap()
            .records
            .into_iter()
            .filter(|(_, record)| record.kind == TYPE_HUB_FORMAT)
            .map(|(_, record)| record.data)
            .collect::<Vec<_>>()
    };
    let written = formats(hub);
    assert_eq!(written.len(), 1, "{written:?}");
    assert_eq!(written[0]["format"], HUB_FORMAT);
    // Posts need no newer reader; asks raise it (tests_asks.rs).
    assert_eq!(written[0]["min_reader"], 1);
    assert_eq!(written[0]["writer"], env!("CARGO_PKG_VERSION"));

    // A stream written before the format record gets one on its next write.
    let legacy = fixture_store_without_format();
    assert!(formats(&legacy.hub).is_empty());
    legacy
        .hub
        .post(&alice, &post("topic:coordination", "Later"), now())
        .unwrap();
    assert_eq!(formats(&legacy.hub).len(), 1);

    // A newer writer raises min_reader: this version refuses to serve the
    // hub instead of skipping what it cannot read.
    let newer = HubRecord::new(
        TYPE_HUB_FORMAT,
        None,
        &HubFormatData {
            format: HUB_FORMAT + 1,
            min_reader: HUB_FORMAT + 1,
            writer: "9.9.0".to_string(),
        },
        now(),
    )
    .unwrap();
    hub.store().append(&[newer]).unwrap();
    hub.store()
        .append(&[HubRecord::new(
            crate::hub::record::TYPE_POST_CREATED,
            None,
            &serde_json::json!({"unknown": "shape"}),
            now(),
        )
        .unwrap()])
        .unwrap();
    let error = hub
        .inbox(&HubCaller::human("eric"), None, 10, now())
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("hub stream needs Vulcan ≥ 9.9.0"),
        "{error}"
    );
    assert!(hub
        .post(&alice, &post("topic:coordination", "Three"), now())
        .is_err());
    // A rebuilt index refuses as well.
    let reopened = open_at(&fixture.directory, config());
    assert!(reopened.rebuild(now()).is_err());
}

/// A local log whose first retained sequence can be raised, as a trimming
/// store (`PicoMQ`) would.
pub(crate) struct TrimmingStore {
    pub(crate) inner: LocalLogStore,
    pub(crate) start: std::sync::atomic::AtomicU64,
}

impl TrimmingStore {
    pub(crate) fn trim_to(&self, start: u64) {
        self.start.store(start, std::sync::atomic::Ordering::SeqCst);
    }
}

impl HubStreamStore for TrimmingStore {
    fn append(&self, records: &[HubRecord]) -> Result<AppendAck, HubError> {
        self.inner.append(records)
    }
    fn read(&self, from: u64, limit: usize) -> Result<ReadBatch, HubError> {
        if from < self.start.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(HubError::Trimmed);
        }
        self.inner.read(from, limit)
    }
    fn bounds(&self) -> Result<StreamBounds, HubError> {
        let mut bounds = self.inner.bounds()?;
        bounds.start = bounds
            .start
            .max(self.start.load(std::sync::atomic::Ordering::SeqCst));
        Ok(bounds)
    }
    fn identity(&self) -> String {
        self.inner.identity()
    }
}

#[test]
fn the_format_is_announced_again_once_trimming_passes_it() {
    use crate::hub::record::TYPE_HUB_FORMAT;
    let temporary = tempfile::tempdir().unwrap();
    let directory = temporary.path().join("hub");
    let store = Arc::new(TrimmingStore {
        inner: LocalLogStore::open(directory.join("local")).unwrap(),
        start: std::sync::atomic::AtomicU64::new(0),
    });
    let hub = Hub::with_store(
        config(),
        store.clone(),
        HubIndex::at(directory.join("index.sqlite")),
    );
    let formats = || {
        store
            .inner
            .read(0, 1000)
            .unwrap()
            .records
            .into_iter()
            .filter(|(_, record)| record.kind == TYPE_HUB_FORMAT)
            .map(|(sequence, _)| sequence)
            .collect::<Vec<_>>()
    };
    let alice = writer("01A", "alice@host");
    hub.post(&alice, &post("topic:coordination", "One"), now())
        .unwrap();
    hub.post(&alice, &post("topic:coordination", "Two"), now())
        .unwrap();
    assert_eq!(formats().len(), 1);

    // Trimming passes the format record: the next write announces it again.
    store.trim_to(store.bounds().unwrap().next);
    hub.post(&alice, &post("topic:coordination", "Three"), now())
        .unwrap();
    let announced = formats();
    assert_eq!(announced.len(), 2, "{announced:?}");
    hub.post(&alice, &post("topic:coordination", "Four"), now())
        .unwrap();
    assert_eq!(formats().len(), 2);

    // An index built from what is left still knows the format.
    let fresh = Hub::with_store(
        config(),
        store.clone(),
        HubIndex::at(directory.join("fresh.sqlite")),
    );
    fresh.rebuild(now()).unwrap();
    let connection = HubIndex::at(directory.join("fresh.sqlite"))
        .connect()
        .unwrap();
    assert_eq!(
        crate::hub::index::stream_format(&connection).unwrap(),
        crate::hub::record::HUB_FORMAT
    );
}

#[test]
fn an_unreadable_format_record_refuses_the_hub_instead_of_stopping_it() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let alice = writer("01A", "alice@host");
    hub.post(&alice, &post("topic:coordination", "One"), now())
        .unwrap();
    hub.store()
        .append(&[HubRecord::new(
            crate::hub::record::TYPE_HUB_FORMAT,
            None,
            &serde_json::json!({"format": "two", "min_reader": 99_999_999_999_u64}),
            now(),
        )
        .unwrap()])
        .unwrap();
    for _ in 0..2 {
        let error = hub
            .inbox(&HubCaller::human("eric"), None, 10, now())
            .unwrap_err();
        assert!(error.to_string().contains("cannot read"), "{error}");
    }
}

/// A hub whose stream was written by a version before the format record.
fn fixture_store_without_format() -> Fixture {
    let fixture = fixture(config());
    let header = crate::hub::record::HubRecord::new(
        crate::hub::record::TYPE_STREAM_STARTED,
        None,
        &crate::hub::record::StreamStartedData::default(),
        now(),
    )
    .unwrap();
    fixture.hub.store().append(&[header]).unwrap();
    fixture
}

#[test]
fn a_post_id_finds_its_thread_for_those_who_may_read_it() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let alice = writer("01A", "alice@host");
    let started = hub.post(&alice, &post("@owner", "Direct"), now()).unwrap();
    let page = hub
        .post_thread(&HubCaller::human("eric"), &started.post.id, now())
        .unwrap();
    assert_eq!(page.thread.id, started.thread.id);
    assert!(page.posts.iter().any(|each| each.id == started.post.id));
    assert!(matches!(
        hub.post_thread(&HubCaller::human("eric"), "01NOPE", now()),
        Err(HubError::NotFound(_))
    ));
    // A post far down a long thread is still on its page.
    let mut last = None;
    for number in 0..150 {
        let reply = hub
            .post(
                &alice,
                &reply(&started.thread.id, &format!("Reply {number}")),
                later(number),
            )
            .unwrap();
        last = Some(reply.post.id);
    }
    let late = last.unwrap();
    let page = hub
        .post_thread(&HubCaller::human("eric"), &late, later(200))
        .unwrap();
    assert!(page.posts.iter().any(|each| each.id == late));
    // Read access is the thread's own: none, nothing found.
    let none = agent("01N", "n@host", &HubPermissionConfig::default());
    assert!(hub.post_thread(&none, &started.post.id, now()).is_err());
}

#[test]
fn questions_to_a_role_reach_the_human_and_answers_come_back() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent_a = writer("01A", "claude-code@normandy");
    let eric = HubCaller::human("eric");

    let question = hub
        .post(
            &agent_a,
            &PostRequest {
                kind: Some("question".to_string()),
                expects_reply: true,
                priority: Priority::High,
                ..post("@owner", "Deploy now?")
            },
            now(),
        )
        .unwrap();
    assert_eq!(question.thread.started_for, "@owner");
    assert!(question.post.expects_reply);

    let inbox = hub.inbox(&eric, None, 10, now()).unwrap();
    assert_eq!(inbox.items.len(), 1);
    assert_eq!(inbox.items[0].post.kind, "question");
    assert_eq!(inbox.items[0].post.priority, Priority::High);

    let answer = hub
        .post(&eric, &reply(&question.thread.id, "Yes, go."), now())
        .unwrap();
    assert_eq!(answer.post.sender.human.as_deref(), Some("eric"));
    assert!(answer.post.sender.display.starts_with("eric via cli@"));
    // The reply answers the question it carries; it may be taken back for
    // five seconds, so it reaches the agent after that.
    assert!(answer.post.ask_answer.is_some());
    assert!(hub
        .inbox(&agent_a, None, 10, now())
        .unwrap()
        .items
        .is_empty());
    let agent_inbox = hub.inbox(&agent_a, None, 10, later(1)).unwrap();
    assert_eq!(agent_inbox.items.len(), 1);
    assert_eq!(agent_inbox.items[0].post.body, "Yes, go.");
    assert_eq!(agent_inbox.asks.len(), 1);
    assert_eq!(agent_inbox.asks[0].state, "answered");
    // Eric's own answer is not unread for him.
    assert_eq!(hub.unread(&eric, later(1)).unwrap(), 1);
}

#[test]
fn direct_threads_stay_between_their_participants() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let a = writer("01A", "a@host");
    let b = writer("01B", "b@host");
    let c = writer("01C", "c@host");
    // b must have used the hub to be addressable by name.
    hub.note_grant_name("01B", "b@host", now()).unwrap();

    let direct = hub
        .post(&a, &post("grant:b@host", "Private."), now())
        .unwrap();
    assert_eq!(hub.unread(&b, now()).unwrap(), 1);
    assert_eq!(hub.unread(&c, now()).unwrap(), 0);
    let error = hub
        .thread(&c, &direct.thread.id, None, 10, now())
        .unwrap_err();
    assert_eq!(error.code(), "invalid_argument");
    assert!(hub
        .threads(&c, None, ThreadStateFilter::All, None, 10, now())
        .unwrap()
        .threads
        .is_empty());
    assert!(hub
        .post(&c, &reply(&direct.thread.id, "Hi"), now())
        .is_err());
    assert_eq!(
        hub.threads(&b, None, ThreadStateFilter::All, None, 10, now())
            .unwrap()
            .threads
            .len(),
        1
    );

    let unknown = hub.post(&a, &post("grant:nobody", "?"), now()).unwrap_err();
    assert!(unknown.to_string().contains("no grant named `nobody`"));
}

#[test]
fn role_holders_see_threads_to_their_role_and_operators_read_every_thread() {
    let mut config = config();
    config
        .humans
        .insert("ana".to_string(), HubHumanConfig::default());
    config.roles.insert(
        "operator".to_string(),
        vec!["human:eric".to_string()].into(),
    );
    config.roles.insert(
        "dispatcher".to_string(),
        vec!["grant:hub-sprite".to_string()].into(),
    );
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let claude = writer("01CLAUDE", "claude.ai-v2");
    let mut sprite = writer("01SPRITE", "hub-sprite");
    sprite.session = Some("dispatcher".to_string());
    let other = writer("01OTHER", "other");
    let eric = HubCaller::human("eric");
    let ana = HubCaller::human("ana");
    hub.note_grant_name("01OTHER", "other", now()).unwrap();

    let direct = hub
        .post(&claude, &post("@dispatcher", "Please fix CI."), now())
        .unwrap();
    let thread = direct.thread.id.clone();
    // The role's holder sees it, in any session.
    assert_eq!(hub.unread(&sprite, now()).unwrap(), 1);
    assert_eq!(
        hub.thread(&sprite, &thread, None, 10, now())
            .unwrap()
            .posts
            .len(),
        1
    );
    hub.post(&sprite, &reply(&thread, "On it."), now()).unwrap();

    // An operator lists and reads it, but it is not in his inbox and he
    // may not post in it.
    let listed = hub
        .threads(&eric, None, ThreadStateFilter::All, None, 10, now())
        .unwrap();
    assert!(listed.threads.iter().any(|item| item.id == thread));
    let page = hub.thread(&eric, &thread, None, 10, now()).unwrap();
    assert_eq!(page.posts.len(), 2);
    assert!(page.read_only);
    assert!(
        !hub.thread(&sprite, &thread, None, 10, now())
            .unwrap()
            .read_only
    );
    // Opening it marks nothing and fails nothing.
    let read = hub.mark_thread_read(&eric, &thread, None, now()).unwrap();
    assert_eq!(read.position, 0);
    // An ask the page shows is readable too, but not answerable.
    let mut question = reply(&thread, "Which branch?");
    question.expects_reply = true;
    let asked = hub.post(&claude, &question, now()).unwrap();
    let ask = hub.ask_detail(&eric, &asked.post.id, now()).unwrap();
    assert!(!ask.answerable);
    assert!(hub.post_thread(&eric, &direct.post.id, now()).is_ok());
    assert!(
        hub.thread_tail(&eric, &thread, 10, now())
            .unwrap()
            .read_only
    );
    assert!(
        !hub.thread_tail(&sprite, &thread, 10, now())
            .unwrap()
            .read_only
    );
    assert_eq!(hub.unread(&eric, now()).unwrap(), 0);
    assert!(hub.post(&eric, &reply(&thread, "Me too."), now()).is_err());
    // A direct thread between two agents is read-only for him too.
    let private = hub
        .post(&claude, &post("grant:other", "Between us."), now())
        .unwrap();
    assert!(hub
        .thread(&eric, &private.thread.id, None, 10, now())
        .is_ok());
    assert!(hub
        .post(&eric, &reply(&private.thread.id, "Hi"), now())
        .is_err());

    // Neither a person who is no operator nor another agent sees it.
    assert!(hub.thread(&ana, &thread, None, 10, now()).is_err());
    assert!(hub
        .threads(&ana, None, ThreadStateFilter::All, None, 10, now())
        .unwrap()
        .threads
        .is_empty());
    assert!(hub.thread(&other, &thread, None, 10, now()).is_err());
}

#[test]
fn open_reading_gives_every_grant_the_operator_read_view() {
    let mut config = config();
    config
        .humans
        .insert("ana".to_string(), HubHumanConfig::default());
    for open in [false, true] {
        let mut config = config.clone();
        config.open_reading = open;
        let fixture = fixture(config);
        let hub = &fixture.hub;
        let claude = writer("01CLAUDE", "claude.ai");
        let sprite = writer("01SPRITE", "sprite");
        let reader = agent(
            "01READER",
            "reader",
            &HubPermissionConfig::Access(HubAccess::Read),
        );
        let ana = HubCaller::human("ana");
        hub.note_grant_name("01SPRITE", "sprite", now()).unwrap();
        hub.note_grant_name("01CLAUDE", "claude.ai", now()).unwrap();
        let eric = HubCaller::human("eric");
        let direct = hub
            .post(&eric, &post("grant:claude.ai", "Only for you."), now())
            .unwrap();
        let thread = direct.thread.id.clone();
        let between = hub
            .post(&claude, &post("grant:sprite", "Between us."), now())
            .unwrap();

        for (other, in_between) in [(&sprite, true), (&reader, false)] {
            let listed = hub
                .threads(other, None, ThreadStateFilter::All, None, 10, now())
                .unwrap();
            assert_eq!(
                listed.threads.iter().any(|item| item.id == thread),
                open,
                "open_reading = {open}"
            );
            // The list marks each thread the caller only reads.
            for item in &listed.threads {
                assert_eq!(
                    item.read_only,
                    item.id == thread || (item.id == between.thread.id && !in_between),
                    "{}",
                    item.id
                );
            }
            let page = hub.thread(other, &thread, None, 10, now());
            if open {
                let page = page.unwrap();
                assert!(page.read_only);
                assert_eq!(page.posts.len(), 1);
                assert!(
                    hub.thread_tail(other, &thread, 10, now())
                        .unwrap()
                        .read_only
                );
                // Reading it marks nothing.
                assert_eq!(
                    hub.mark_thread_read(other, &thread, None, now())
                        .unwrap()
                        .position,
                    0
                );
            } else {
                assert!(page.is_err());
            }
        }
        // Posting stays with the participants, and says why.
        let refused = hub
            .post(&sprite, &reply(&thread, "Me too."), now())
            .unwrap_err();
        if open {
            assert!(
                matches!(refused, HubError::PermissionDenied(ref message) if message.contains("read-only")),
                "{refused:?}"
            );
        } else {
            assert!(matches!(refused, HubError::Argument { .. }), "{refused:?}");
        }
        // The thread is in no other grant's inbox.
        assert_eq!(hub.unread(&reader, now()).unwrap(), 0);
        // A participant's own view is unchanged.
        let own = hub
            .thread(&sprite, &between.thread.id, None, 10, now())
            .unwrap();
        assert!(!own.read_only);
        // People who are no operators keep their view.
        assert!(hub.thread(&ana, &thread, None, 10, now()).is_err());
    }
}

#[test]
fn a_bounded_operator_keeps_the_topic_threads_he_takes_part_in() {
    let mut config = config();
    config.roles.insert(
        "operator".to_string(),
        vec!["human:eric".to_string()].into(),
    );
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let eric = HubCaller::human("eric");
    let started = hub
        .post(&eric, &post("topic:coordination", "Plan"), now())
        .unwrap();
    // Eric through a profile that reads only `feedback`.
    let mut bounded = HubCaller::human("eric");
    bounded.access.topics = vulcan_core::SourceScope {
        all: false,
        names: ["feedback".to_string()].into_iter().collect(),
    };
    let page = hub
        .thread(&bounded, &started.thread.id, None, 10, now())
        .unwrap();
    assert!(!page.read_only);
}

#[test]
fn session_addresses_reach_one_session_of_a_grant() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let sender = writer("01S", "s@host");
    let mut session = writer("01R", "r@host");
    session.session = Some("gandalf-ec".to_string());
    let grant_level = writer("01R", "r@host");
    let mut other_session = writer("01R", "r@host");
    other_session.session = Some("other".to_string());
    hub.note_grant_name("01R", "r@host", now()).unwrap();

    hub.post(
        &sender,
        &post("session:gandalf-ec/r@host", "For you."),
        now(),
    )
    .unwrap();
    assert_eq!(hub.unread(&session, now()).unwrap(), 1);
    assert_eq!(hub.unread(&grant_level, now()).unwrap(), 0);
    assert_eq!(hub.unread(&other_session, now()).unwrap(), 0);

    hub.post(&sender, &post("grant:r@host", "For all of you."), now())
        .unwrap();
    assert_eq!(hub.unread(&session, now()).unwrap(), 2);
    assert_eq!(hub.unread(&grant_level, now()).unwrap(), 1);

    // A session without its own position starts from the grant's.
    let page = hub.inbox(&grant_level, None, 10, now()).unwrap();
    hub.inbox(&grant_level, Some(page.next_position), 10, now())
        .unwrap();
    assert_eq!(hub.unread(&other_session, now()).unwrap(), 0);
    assert_eq!(hub.unread(&session, now()).unwrap(), 2);
}

#[test]
fn permissions_bound_reading_posting_topics_and_addresses() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let none = agent("01N", "n@host", &HubPermissionConfig::default());
    let reader = agent(
        "01R",
        "r@host",
        &HubPermissionConfig::Access(HubAccess::Read),
    );
    let narrow = agent(
        "01X",
        "x@host",
        &HubPermissionConfig::Rules(HubPermissionRules {
            access: HubAccess::Post,
            topics: HubNameScopeConfig::Names(vec!["coordination".to_string()]),
            address: HubNameScopeConfig::Names(Vec::new()),
            urgent: false,
            choices: false,
            asks: true,
            ask_permission: false,
        }),
    );
    assert_eq!(
        hub.inbox(&none, None, 10, now()).unwrap_err().code(),
        "permission_denied"
    );
    assert_eq!(hub.unread(&none, now()).unwrap(), 0);
    assert!(hub.topics(&none).is_empty());
    assert_eq!(
        hub.post(&reader, &post("topic:coordination", "x"), now())
            .unwrap_err()
            .code(),
        "permission_denied"
    );
    assert_eq!(
        hub.post(&narrow, &post("topic:feedback", "x"), now())
            .unwrap_err()
            .code(),
        "permission_denied"
    );
    assert_eq!(
        hub.post(&narrow, &post("@owner", "x"), now())
            .unwrap_err()
            .code(),
        "permission_denied"
    );
    assert_eq!(
        hub.topics(&narrow)
            .into_iter()
            .map(|topic| topic.name)
            .collect::<Vec<_>>(),
        ["coordination"]
    );

    // Someone who may address the owner starts a thread; the owner's reply
    // reaches `narrow` only if it is a participant, and it may reply in a
    // thread it can see without needing `address`.
    let eric = HubCaller::human("eric");
    let thread = hub
        .post(&eric, &post("topic:coordination", "Hello agents"), now())
        .unwrap();
    hub.post(&narrow, &reply(&thread.thread.id, "Hello"), now())
        .unwrap();
}

#[test]
fn kinds_are_validated_against_the_hub_and_topic() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let a = writer("01A", "a@host");
    let unknown = hub
        .post(
            &a,
            &PostRequest {
                kind: Some("rant".to_string()),
                ..post("topic:coordination", "x")
            },
            now(),
        )
        .unwrap_err();
    assert_eq!(unknown.parameter(), Some("kind"));
    let wrong_topic = hub
        .post(
            &a,
            &PostRequest {
                kind: Some("question".to_string()),
                ..post("topic:feedback", "x")
            },
            now(),
        )
        .unwrap_err();
    assert!(wrong_topic.to_string().contains("bug, idea"));
    hub.post(
        &a,
        &PostRequest {
            kind: Some("bug".to_string()),
            refs: vec!["request:01J".to_string()],
            ..post("topic:feedback", "The search timed out.")
        },
        now(),
    )
    .unwrap();
}

#[test]
fn idempotency_keys_replay_or_conflict() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let a = writer("01A", "a@host");
    let request = PostRequest {
        idempotency_key: Some("k1".to_string()),
        ..post("topic:coordination", "Once")
    };
    let first = hub.post(&a, &request, now()).unwrap();
    let second = hub.post(&a, &request, now()).unwrap();
    assert!(second.replayed);
    assert_eq!(first.post.id, second.post.id);
    let conflict = hub
        .post(
            &a,
            &PostRequest {
                body: "Twice".to_string(),
                ..request
            },
            now(),
        )
        .unwrap_err();
    assert_eq!(conflict.code(), "conflict");
}

#[test]
fn rate_limits_count_posts_and_human_posts_per_grant() {
    let mut config = config();
    config.limits.posts_per_hour = 3;
    config.limits.human_posts_per_hour = 1;
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let a = writer("01A", "a@host");
    hub.post(&a, &post("@owner", "One"), now()).unwrap();
    let limited = hub.post(&a, &post("@owner", "Two"), later(1)).unwrap_err();
    assert_eq!(limited.code(), "rate_limited");
    assert!(limited.to_string().contains("2026-12-06T19:00:00.000Z"));
    hub.post(&a, &post("topic:coordination", "Two"), later(2))
        .unwrap();
    hub.post(&a, &post("topic:coordination", "Three"), later(3))
        .unwrap();
    assert_eq!(
        hub.post(&a, &post("topic:coordination", "Four"), later(4))
            .unwrap_err()
            .code(),
        "rate_limited"
    );
    // An hour later the window has moved on; people are never limited.
    hub.post(&a, &post("@owner", "Again"), later(61)).unwrap();
    let eric = HubCaller::human("eric");
    for index in 0..5 {
        hub.post(
            &eric,
            &post("topic:coordination", &format!("{index}")),
            later(5),
        )
        .unwrap();
    }
}

#[test]
fn resolving_and_reopening_threads() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let a = writer("01A", "a@host");
    let thread = hub
        .post(&a, &post("topic:coordination", "Decide X"), now())
        .unwrap();
    let resolved = hub
        .post(
            &a,
            &PostRequest {
                resolve: Some(true),
                ..reply(&thread.thread.id, "Decided: X.")
            },
            now(),
        )
        .unwrap();
    assert_eq!(resolved.thread.state, "resolved");
    assert!(hub
        .threads(
            &a,
            Some("coordination"),
            ThreadStateFilter::Open,
            None,
            10,
            now()
        )
        .unwrap()
        .threads
        .is_empty());
    let reopened = hub
        .post(&a, &reply(&thread.thread.id, "Wait."), now())
        .unwrap();
    assert_eq!(reopened.thread.state, "open");
}

#[test]
fn topics_take_their_address_form_and_replies_take_their_thread_s_kind() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let alice = writer("g1", "alice");

    // A new thread in a topic that takes no messages must choose a kind.
    let error = hub
        .post(&alice, &post("topic:feedback", "the search is slow"), now())
        .unwrap_err();
    assert!(error.to_string().contains("pass `kind`"), "{error}");
    let opened = hub
        .post(
            &alice,
            &PostRequest {
                kind: Some("idea".to_string()),
                ..post("topic:feedback", "cache the search")
            },
            now(),
        )
        .unwrap();

    // A reply without a kind takes the thread's.
    let reply = hub
        .post(
            &writer("g2", "bob"),
            &PostRequest {
                thread: Some(opened.thread.id.clone()),
                body: "agreed".to_string(),
                ..PostRequest::default()
            },
            now(),
        )
        .unwrap();
    assert_eq!(reply.post.kind, "idea");
    // Elsewhere the default stays a message.
    let plain = hub
        .post(&alice, &post("topic:coordination", "hello"), now())
        .unwrap();
    assert_eq!(plain.post.kind, "message");

    // `thread` and `subscribe` name a topic either way.
    for name in ["feedback", "topic:feedback"] {
        let list = hub
            .threads(&alice, Some(name), ThreadStateFilter::All, None, 10, now())
            .unwrap();
        assert_eq!(list.threads.len(), 1, "{name}");
    }
    let subscribed = hub
        .subscribe(
            &alice,
            &SubscribeRequest {
                topics: vec!["topic:coordination".to_string()],
                ..SubscribeRequest::default()
            },
            now(),
        )
        .unwrap();
    let text = serde_json::to_string(&subscribed).unwrap();
    assert!(text.contains("\"coordination\""), "{text}");
    assert!(!text.contains("topic:coordination"), "{text}");
}

#[test]
fn an_index_of_an_older_shape_is_recreated_on_open_and_by_rebuild() {
    let fixture = fixture(config());
    let alice = writer("g1", "alice");
    let say = |hub: &Hub, body: &str| hub.post(&alice, &post("topic:coordination", body), now());
    say(&fixture.hub, "before the upgrade").unwrap();
    let path = fixture.directory.join("index.sqlite");
    let downgrade = |schema: &str| {
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch("ALTER TABLE posts DROP COLUMN attachments")
            .unwrap();
        connection
            .execute("UPDATE meta SET value = ?1 WHERE key = 'schema'", [schema])
            .unwrap();
    };

    // An index written by a build before the attachments column.
    downgrade("2");
    let reopened = open_at(&fixture.directory, config());
    reopened
        .inbox(&alice, None, 10, now())
        .expect("replayed into fresh tables");
    say(&reopened, "after the upgrade").unwrap();
    drop(reopened);

    // A table out of shape under the current version: rebuild repairs it.
    downgrade(&super::index::SCHEMA_VERSION.to_string());
    let damaged = open_at(&fixture.directory, config());
    assert!(say(&damaged, "x").is_err(), "the damaged table fails");
    damaged.rebuild(now()).unwrap();
    say(&damaged, "after the rebuild").unwrap();
}

#[test]
fn the_index_rebuilds_and_ignores_duplicate_records() {
    let fixture = fixture(config());
    let a = writer("01A", "a@host");
    let b = writer("01B", "b@host");
    let thread = fixture
        .hub
        .post(&a, &post("topic:coordination", "Hello"), now())
        .unwrap();
    fixture
        .hub
        .post(&b, &reply(&thread.thread.id, "Hi"), now())
        .unwrap();
    // A retried append stored the reply twice.
    let store = LocalLogStore::open(fixture.directory.join("local")).unwrap();
    let batch = store.read(0, 100).unwrap();
    let (_, duplicate) = batch.records.last().unwrap().clone();
    store.append(&[duplicate]).unwrap();
    assert_eq!(fixture.hub.unread(&a, now()).unwrap(), 1);

    std::fs::remove_file(fixture.directory.join("index.sqlite")).unwrap();
    let reopened = open_at(&fixture.directory, config());
    assert_eq!(reopened.unread(&a, now()).unwrap(), 1);
    assert_eq!(reopened.rebuild(now()).unwrap(), 2);
    let page = reopened
        .thread(&a, &thread.thread.id, None, 10, now())
        .unwrap();
    assert_eq!(page.posts.len(), 2);

    // A different stream (a new local log) replaces what the index held.
    std::fs::remove_dir_all(fixture.directory.join("local")).unwrap();
    let fresh = open_at(&fixture.directory, config());
    assert_eq!(fresh.unread(&a, now()).unwrap(), 0);
    assert!(fresh
        .threads(&a, None, ThreadStateFilter::All, None, 10, now())
        .unwrap()
        .threads
        .is_empty());
}

#[test]
fn renamed_grants_keep_their_threads_and_are_addressed_by_the_new_name() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let sender = writer("01S", "s@host");
    let old = writer("01G", "old-name");
    hub.post(&old, &post("topic:coordination", "Hi"), now())
        .unwrap();
    hub.note_grant_name("01G", "new-name", now()).unwrap();
    let renamed = writer("01G", "new-name");
    let direct = hub
        .post(&sender, &post("grant:new-name", "Still you?"), now())
        .unwrap();
    assert_eq!(hub.unread(&renamed, now()).unwrap(), 1);
    assert!(direct
        .thread
        .participants
        .contains(&"grant:new-name".to_string()));
    assert!(hub
        .post(&sender, &post("grant:old-name", "?"), now())
        .is_err());
}

#[test]
fn a_replaced_token_carries_on_as_its_predecessor_and_a_reused_name_does_not() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let eric = HubCaller::human("eric");
    let old = writer("01OLD", "gandalf-agent");
    let mut old_session = writer("01OLD", "gandalf-agent");
    old_session.session = Some("ec".to_string());
    let started = hub
        .post(&old, &post("@owner", "May I deploy?"), now())
        .unwrap();
    let thread = started.thread.id.clone();
    hub.post(&eric, &reply(&thread, "Yes."), now()).unwrap();
    hub.post(&eric, &reply(&thread, "Go ahead."), now())
        .unwrap();
    // The old token read the first answer, its session both.
    let page = hub.inbox(&old, None, 1, now()).unwrap();
    hub.inbox(&old, Some(page.next_position), 10, now())
        .unwrap();
    let page = hub.inbox(&old_session, None, 10, now()).unwrap();
    hub.inbox(&old_session, Some(page.next_position), 10, now())
        .unwrap();
    assert_eq!(hub.unread(&old, now()).unwrap(), 1);

    // Rotation: bind the new token, then record the old one's revocation.
    hub.note_grant_name("01NEW", "gandalf-agent", now())
        .unwrap();
    let principal = hub
        .bind_principal("01NEW", "01OLD", "cli@box", now())
        .unwrap();
    assert_eq!(principal, "grant:01OLD");
    hub.note_grant_revoked("01OLD", now()).unwrap();
    let new = writer("01NEW", "gandalf-agent");
    let mut new_session = writer("01NEW", "gandalf-agent");
    new_session.session = Some("ec".to_string());
    assert_eq!(
        hub.thread(&new, &thread, None, 10, now())
            .unwrap()
            .posts
            .len(),
        3
    );
    assert!(hub
        .threads(&new, None, ThreadStateFilter::All, None, 10, now())
        .unwrap()
        .threads
        .iter()
        .any(|item| item.id == thread));
    // Read positions came along: only what the old token had not read.
    assert_eq!(hub.unread(&new, now()).unwrap(), 1);
    assert_eq!(hub.unread(&new_session, now()).unwrap(), 0);
    hub.post(&new_session, &reply(&thread, "Deploying."), now())
        .unwrap();
    hub.post(&eric, &reply(&thread, "Thanks."), now()).unwrap();
    assert_eq!(hub.unread(&new_session, now()).unwrap(), 1);
    // The name now addresses the new token.
    let direct = hub
        .post(&eric, &post("grant:gandalf-agent", "Status?"), now())
        .unwrap();
    assert!(hub.thread(&new, &direct.thread.id, None, 10, now()).is_ok());

    // A later grant that merely reuses the name inherits nothing.
    hub.note_grant_revoked("01NEW", now()).unwrap();
    let reused = writer("01REUSED", "gandalf-agent");
    assert!(hub.thread(&reused, &thread, None, 10, now()).is_err());
    assert_eq!(hub.unread(&reused, now()).unwrap(), 0);
}

#[test]
fn a_rebind_carries_asks_subscriptions_doorbells_and_thread_marks() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let eric = HubCaller::human("eric");
    let other = writer("01OTHER", "other");
    let old = writer("01OLD", "gandalf-agent");
    // A pending ask, a topic subscription and a doorbell of the old token.
    let mut question = post("@owner", "Deploy tonight?");
    question.expects_reply = true;
    let asked = hub.post(&old, &question, now()).unwrap();
    hub.subscribe(
        &old,
        &subscribe(|r| r.topics = vec!["coordination".into()]),
        now(),
    )
    .unwrap();
    hub.register_webhook(&old, &webhook("https://hub.sprites.app/wake"), now())
        .unwrap();
    // Two threads with unread posts; the old token reads only the later.
    hub.note_grant_name("01OLD", "gandalf-agent", now())
        .unwrap();
    hub.post(&other, &post("grant:gandalf-agent", "First"), now())
        .unwrap();
    let second = hub
        .post(&other, &post("grant:gandalf-agent", "Second"), now())
        .unwrap();
    hub.mark_thread_read(&old, &second.thread.id, None, now())
        .unwrap();
    assert_eq!(hub.unread(&old, now()).unwrap(), 1);

    hub.note_grant_name("01NEW", "gandalf-agent", now())
        .unwrap();
    hub.bind_principal("01NEW", "01OLD", "cli@box", now())
        .unwrap();
    hub.note_grant_revoked("01OLD", now()).unwrap();
    hub.apply_due(later(1)).unwrap();
    let new = writer("01NEW", "gandalf-agent");
    // The ask stays pending: the new token acts for its asker.
    let ask = hub.ask_detail(&eric, &asked.post.id, later(1)).unwrap();
    assert_eq!(ask.state, "pending");
    // The thread mark came along: only the first thread is unread.
    assert_eq!(hub.unread(&new, later(1)).unwrap(), 1);
    // The subscription and the doorbell too.
    hub.post(&other, &post("topic:coordination", "Odd error"), later(2))
        .unwrap();
    assert!(hub
        .inbox(&new, None, 50, later(2))
        .unwrap()
        .items
        .iter()
        .any(|item| item.post.body == "Odd error"));
    let webhooks = hub.active_webhooks(later(2)).unwrap();
    assert_eq!(webhooks.len(), 1);
    assert_eq!(webhooks[0].caller.grant_key, "01NEW");
    // With the new token gone as well, the ask has nobody left.
    hub.note_grant_revoked("01NEW", later(3)).unwrap();
    hub.apply_due(later(3)).unwrap();
    let ask = hub.ask_detail(&eric, &asked.post.id, later(3)).unwrap();
    assert_eq!(ask.state, "withdrawn");
}

#[test]
fn a_rebind_after_the_revocation_starts_at_the_tail() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let other = writer("01OTHER", "other");
    let old = writer("01OLD", "gandalf-agent");
    hub.note_grant_name("01OLD", "gandalf-agent", now())
        .unwrap();
    for body in ["One", "Two", "Three", "Four", "Five"] {
        hub.post(&other, &post("grant:gandalf-agent", body), now())
            .unwrap();
    }
    let page = hub.inbox(&old, None, 50, now()).unwrap();
    hub.inbox(&old, Some(page.next_position), 50, now())
        .unwrap();
    // The revocation reaches the hub first and drops the positions.
    hub.note_grant_revoked("01OLD", now()).unwrap();
    hub.bind_principal("01NEW", "01OLD", "cli@box", now())
        .unwrap();
    let new = writer("01NEW", "gandalf-agent");
    assert_eq!(hub.unread(&new, now()).unwrap(), 0);
    assert_eq!(
        hub.threads(&new, None, ThreadStateFilter::All, None, 10, now())
            .unwrap()
            .threads
            .len(),
        5
    );
}

#[test]
fn a_used_grant_rebound_onto_a_revoked_one_keeps_its_unread_posts() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let other = writer("01OTHER", "other");
    hub.note_grant_name("01OLD", "gandalf-agent", now())
        .unwrap();
    hub.note_grant_revoked("01OLD", now()).unwrap();
    // The new connection has used the hub already: it read one post and
    // has another waiting.
    let new = writer("01NEW", "gandalf-reconnect");
    hub.note_grant_name("01NEW", "gandalf-reconnect", now())
        .unwrap();
    hub.post(&other, &post("grant:gandalf-reconnect", "Read"), now())
        .unwrap();
    let page = hub.inbox(&new, None, 50, now()).unwrap();
    hub.inbox(&new, Some(page.next_position), 50, now())
        .unwrap();
    hub.post(&other, &post("grant:gandalf-reconnect", "Waiting"), now())
        .unwrap();
    assert_eq!(hub.unread(&new, now()).unwrap(), 1);
    hub.bind_principal("01NEW", "01OLD", "cli@box", now())
        .unwrap();
    assert_eq!(hub.unread(&new, now()).unwrap(), 1);
}

#[test]
fn bodies_titles_and_targets_are_validated() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let a = writer("01A", "a@host");
    assert_eq!(
        hub.post(&a, &post("topic:coordination", "  "), now())
            .unwrap_err()
            .parameter(),
        Some("body")
    );
    assert_eq!(
        hub.post(
            &a,
            &post("topic:coordination", &"x".repeat(MAX_BODY_BYTES + 1)),
            now()
        )
        .unwrap_err()
        .parameter(),
        Some("body")
    );
    assert_eq!(
        hub.post(
            &a,
            &PostRequest {
                body: "x".into(),
                ..PostRequest::default()
            },
            now()
        )
        .unwrap_err()
        .parameter(),
        Some("to")
    );
    assert!(hub
        .post(&a, &post("topic:nope", "x"), now())
        .unwrap_err()
        .to_string()
        .contains("topics: coordination, feedback"));
    let long = hub
        .post(&a, &post("topic:coordination", &"t".repeat(300)), now())
        .unwrap();
    assert_eq!(long.thread.title.chars().count(), MAX_TITLE_CHARS);
    let _ = BTreeMap::<String, String>::new();
}

#[test]
fn checking_a_post_validates_without_writing() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let alice = writer("01A", "alice@host");
    let before = hub.store().bounds().unwrap().next;
    let plan = hub
        .check_post(&alice, &post("@owner", "Ship it?"), now())
        .unwrap();
    assert!(plan.starts_thread && plan.reaches_human && !plan.replay);
    assert!(plan.participants.contains(&"role:owner".to_string()));
    assert_eq!(hub.store().bounds().unwrap().next, before);
    assert!(hub
        .check_post(&alice, &post("topic:nowhere", "x"), now())
        .is_err());

    let mut keyed = post("topic:coordination", "Once");
    keyed.idempotency_key = Some("k".to_string());
    hub.post(&alice, &keyed, now()).unwrap();
    assert!(hub.check_post(&alice, &keyed, now()).unwrap().replay);
}

/// The published schemas (registered with the stream namespace) accept
/// their own examples and the records this code writes.
#[test]
#[allow(clippy::too_many_lines)] // one walk through every record type
fn records_match_their_published_schemas() {
    fn validator(source: &str) -> jsonschema::Validator {
        let schema: serde_json::Value = serde_json::from_str(source).unwrap();
        for example in schema["examples"].as_array().unwrap() {
            let validator = jsonschema::draft202012::new(&schema).unwrap();
            assert!(validator.is_valid(example), "example {example}");
        }
        jsonschema::draft202012::new(&schema).unwrap()
    }
    let transition = || {
        validator(include_str!(
            "../../../docs/specs/agent-hub-schemas/hub.ask.transition.v1.json"
        ))
    };
    let schemas = [
        (
            crate::hub::record::TYPE_POST_CREATED,
            validator(include_str!(
                "../../../docs/specs/agent-hub-schemas/hub.post.created.v1.json"
            )),
        ),
        (
            crate::hub::record::TYPE_POSITION_SET,
            validator(include_str!(
                "../../../docs/specs/agent-hub-schemas/hub.position.set.v1.json"
            )),
        ),
        (
            crate::hub::record::TYPE_THREAD_READ,
            validator(include_str!(
                "../../../docs/specs/agent-hub-schemas/hub.thread.read.v1.json"
            )),
        ),
        (
            crate::hub::record::TYPE_SUBSCRIPTION_SET,
            validator(include_str!(
                "../../../docs/specs/agent-hub-schemas/hub.subscription.set.v1.json"
            )),
        ),
        (
            crate::hub::record::TYPE_SUBSCRIPTION_REMOVED,
            validator(include_str!(
                "../../../docs/specs/agent-hub-schemas/hub.subscription.removed.v1.json"
            )),
        ),
        (
            crate::hub::record::TYPE_WIKI_CHANGED,
            validator(include_str!(
                "../../../docs/specs/agent-hub-schemas/hub.wiki.changed.v1.json"
            )),
        ),
        (
            crate::hub::record::TYPE_SOURCE_CHANGED,
            validator(include_str!(
                "../../../docs/specs/agent-hub-schemas/hub.source.changed.v1.json"
            )),
        ),
        (
            crate::hub::record::TYPE_GRANT_NAMED,
            validator(include_str!(
                "../../../docs/specs/agent-hub-schemas/hub.grant.named.v1.json"
            )),
        ),
        (
            crate::hub::record::TYPE_WEBHOOK_SET,
            validator(include_str!(
                "../../../docs/specs/agent-hub-schemas/hub.webhook.set.v1.json"
            )),
        ),
        (
            crate::hub::record::TYPE_WEBHOOK_REMOVED,
            validator(include_str!(
                "../../../docs/specs/agent-hub-schemas/hub.webhook.removed.v1.json"
            )),
        ),
        (
            crate::hub::record::TYPE_POST_SCHEDULED,
            validator(include_str!(
                "../../../docs/specs/agent-hub-schemas/hub.post.scheduled.v1.json"
            )),
        ),
        (
            crate::hub::record::TYPE_POST_CANCELLED,
            validator(include_str!(
                "../../../docs/specs/agent-hub-schemas/hub.post.cancelled.v1.json"
            )),
        ),
        (
            crate::hub::record::TYPE_STREAM_STARTED,
            validator(include_str!(
                "../../../docs/specs/agent-hub-schemas/hub.stream.started.v1.json"
            )),
        ),
        (
            crate::hub::record::TYPE_HUB_FORMAT,
            validator(include_str!(
                "../../../docs/specs/agent-hub-schemas/hub.format.v1.json"
            )),
        ),
        (
            crate::hub::record::TYPE_PRINCIPAL_BOUND,
            validator(include_str!(
                "../../../docs/specs/agent-hub-schemas/hub.principal.bound.v1.json"
            )),
        ),
        (
            crate::hub::record::TYPE_PRINCIPAL_UNBOUND,
            validator(include_str!(
                "../../../docs/specs/agent-hub-schemas/hub.principal.unbound.v1.json"
            )),
        ),
        (
            crate::hub::record::TYPE_ASK_ATTACHED,
            validator(include_str!(
                "../../../docs/specs/agent-hub-schemas/hub.ask.attached.v1.json"
            )),
        ),
        (crate::hub::record::TYPE_ASK_ANSWERED, transition()),
        (crate::hub::record::TYPE_ASK_RETRACTED, transition()),
        (crate::hub::record::TYPE_ASK_WITHDRAWN, transition()),
        (crate::hub::record::TYPE_ASK_EXPIRED, transition()),
        (crate::hub::record::TYPE_ASK_FORWARDED, transition()),
        (crate::hub::record::TYPE_ASK_OUTCOME, transition()),
        (
            crate::hub::record::TYPE_THREAD_TASK_SET,
            validator(include_str!(
                "../../../docs/specs/agent-hub-schemas/hub.thread.task_set.v1.json"
            )),
        ),
        (
            crate::hub::record::TYPE_HUB_MIGRATION,
            validator(include_str!(
                "../../../docs/specs/agent-hub-schemas/hub.migration.v1.json"
            )),
        ),
        (
            crate::hub::record::TYPE_ASK_LEASE,
            validator(include_str!(
                "../../../docs/specs/agent-hub-schemas/hub.ask.lease.v1.json"
            )),
        ),
    ];
    let _ = validator(include_str!(
        "../../../docs/specs/agent-hub-schemas/hub.grant.revoked.v1.json"
    ));
    let request = validator(include_str!(
        "../../../docs/specs/agent-hub-schemas/request.logged.v1.json"
    ));

    let fixture = fixture(config());
    let hub = &fixture.hub;
    let mut alice = writer("01A", "alice@host");
    alice.session = Some("gandalf-ec".to_string());
    let mut asked = post("@owner", "Ship it?");
    asked.task = Some("ship-it".to_string());
    let started = hub.post(&alice, &asked, now()).unwrap();
    hub.set_thread_task(&alice, &started.thread.id, None, now())
        .unwrap();
    let mut answer = reply(&started.thread.id, "Yes");
    answer.resolve = Some(true);
    answer.refs = vec!["request:01X".to_string()];
    hub.post(&HubCaller::human("eric"), &answer, now()).unwrap();
    hub.inbox(&alice, Some(started.post.position), 10, now())
        .unwrap();
    let watcher = hub
        .subscribe(&alice, &subscribe(|r| r.paths = vec!["**".into()]), now())
        .unwrap();
    hub.record_wiki_changes(
        &[WikiChange {
            path: "A.md".to_string(),
            change: ChangeKind::Renamed,
            from: Some("B.md".to_string()),
        }],
        Some("c0ffee"),
        now(),
    )
    .unwrap();
    hub.subscribe(
        &alice,
        &subscribe(|r| r.remove = watcher.set.clone()),
        now(),
    )
    .unwrap();
    let sources = hub
        .subscribe(
            &alice,
            &subscribe(|r| r.paths = vec!["source:personal".into()]),
            now(),
        )
        .unwrap();
    assert!(hub
        .record_source_change(&source_change("personal", 3), now())
        .unwrap());
    hub.subscribe(
        &alice,
        &subscribe(|r| r.remove = sources.set.clone()),
        now(),
    )
    .unwrap();
    let rung = hub
        .register_webhook(&alice, &webhook("https://hub.sprites.app/wake"), now())
        .unwrap();
    hub.remove_webhook(&alice, &rung.id, now()).unwrap();
    let mut delayed = post("topic:coordination", "Later");
    delayed.not_before = Some("1h".to_string());
    hub.post(&writer("01N", "new@host"), &delayed, now())
        .unwrap();
    let mut called_off = post("topic:coordination", "Never");
    called_off.not_before = Some("2h".to_string());
    let called_off = hub
        .post(&writer("01N", "new@host"), &called_off, now())
        .unwrap();
    hub.cancel_scheduled(&writer("01N", "new@host"), &called_off.post.id, now())
        .unwrap();
    write_asks(&fixture);
    // A person marks a thread read (writing `thread.read` and `position.set`).
    let unread = hub.post(&alice, &post("@owner", "Read me"), now()).unwrap();
    hub.mark_thread_read(&HubCaller::human("eric"), &unread.thread.id, None, now())
        .unwrap();
    hub.append(
        &[crate::hub::record::HubRecord::new(
            crate::hub::record::TYPE_HUB_MIGRATION,
            None,
            &crate::hub::record::HubMigrationData {
                migration: "thread_tasks".to_string(),
            },
            now(),
        )
        .unwrap()],
        now(),
    )
    .unwrap();
    let batch = hub.store().read(0, 200).unwrap();
    let mut seen = std::collections::BTreeSet::new();
    for (_, record) in &batch.records {
        let (_, validator) = schemas
            .iter()
            .find(|(kind, _)| *kind == record.kind)
            .unwrap_or_else(|| panic!("no schema for {}", record.kind));
        assert!(
            validator.is_valid(&record.data),
            "{}: {}",
            record.kind,
            record.data
        );
        seen.insert(record.kind.clone());
        if record.kind == crate::hub::record::TYPE_POST_SCHEDULED {
            // The records it releases are checked as themselves.
            for inner in record.data["records"].as_array().unwrap() {
                let inner: crate::hub::record::HubRecord =
                    serde_json::from_value(inner.clone()).unwrap();
                let (_, validator) = schemas
                    .iter()
                    .find(|(kind, _)| *kind == inner.kind)
                    .unwrap();
                assert!(validator.is_valid(&inner.data), "{}", inner.data);
            }
        }
    }
    assert_eq!(seen.len(), 25, "{seen:?}");

    let logged = crate::request_log::RequestRecord {
        id: "01X".to_string(),
        time: crate::hub::format_time(now()),
        server: "stdio".to_string(),
        vault: "/vault".to_string(),
        grant: Some("stdio@box".to_string()),
        grant_name: Some("stdio@box".to_string()),
        session: None,
        client: Some("Probe 1".to_string()),
        profile: "writer".to_string(),
        method: "tools/call".to_string(),
        tool: Some("note_get".to_string()),
        arguments: serde_json::json!({"note": "A"}),
        outcome: "ok".to_string(),
        latency_ms: 1,
        result_bytes: 2,
        truncated: false,
        paged: false,
    };
    assert!(request.is_valid(&serde_json::to_value(&logged).unwrap()));
}

/// Writes every ask and principal record kind (§3.1, §4.1, §9.2).
fn write_asks(fixture: &Fixture) {
    let hub = &fixture.hub;
    let agent = writer("01ASK", "asker@host");
    let eric = HubCaller::human_via("eric", "web");
    let request = |title: &str| crate::hub::AskRequest {
        to: Some("human:eric".parse().unwrap()),
        kind: Some(crate::hub::AskType::Decision),
        title: title.to_string(),
        body: format!("{title} today?"),
        choices: vec!["Now".to_string(), "Later".to_string()],
        ..crate::hub::AskRequest::default()
    };
    let answered = hub.ask(&agent, &request("Ship"), now()).unwrap().ask.id;
    let now_choice = crate::hub::AnswerInput {
        choice: Some("Now".to_string()),
        text: None,
    };
    hub.answer_ask(&eric, &answered, &now_choice, now())
        .unwrap();
    hub.retract_answer(&eric, &answered, now()).unwrap();
    hub.answer_ask(&eric, &answered, &now_choice, now())
        .unwrap();
    hub.record_outcome(&agent, &answered, "applied", None, later(1))
        .unwrap();
    let withdrawn = hub.ask(&agent, &request("Tag"), later(1)).unwrap().ask.id;
    hub.withdraw_ask(&agent, &withdrawn, Some("done"), later(1))
        .unwrap();
    let forwarded = hub.ask(&agent, &request("Merge"), later(1)).unwrap().ask.id;
    hub.forward_ask(&eric, &forwarded, &"@owner".parse().unwrap(), later(1))
        .unwrap();
    let mut short = request("Deploy");
    short.deadline = Some("1h".to_string());
    let expiring = hub.ask(&agent, &short, later(1)).unwrap().ask.id;
    hub.ask_detail(&agent, &expiring, later(120)).unwrap();
    // A channel shim's ask and the lease its feed read renews.
    let mut shim = writer("01SHIM", "claude-code@host");
    shim.session = Some("gandalf".to_string());
    let mut prompt = request("Bash");
    prompt.origin = Some(crate::hub::AskOrigin::Channel);
    hub.ask(&shim, &prompt, later(120)).unwrap();
    hub.feed(&shim, 0, 10, later(122)).unwrap();
    // A question written before asks, migrated.
    let mut question = post("@owner", "Old question?");
    question.expects_reply = true;
    let PreparedPost::New { mut records, .. } =
        hub.prepare_post(&agent, &question, later(120)).unwrap()
    else {
        unreachable!()
    };
    for record in &mut records {
        record.data.as_object_mut().unwrap().remove("ask");
    }
    hub.store().append(&records).unwrap();
    hub.inbox(&agent, None, 1, later(120)).unwrap();
    hub.bind_principal("01ASK2", "01ASK", "eric", later(120))
        .unwrap();
    hub.unbind_principal("01ASK2", "eric", later(120)).unwrap();
}

fn subscribe(terms: impl FnOnce(&mut SubscribeRequest)) -> SubscribeRequest {
    let mut request = SubscribeRequest::default();
    terms(&mut request);
    request
}

#[test]
fn topic_thread_and_principal_subscriptions_bring_posts() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let alice = writer("01ALICE", "alice");
    let bob = writer("01BOB", "bob");
    let early = hub
        .post(&alice, &post("topic:coordination", "Before"), now())
        .unwrap();

    let list = hub
        .subscribe(
            &bob,
            &subscribe(|r| r.topics = vec!["coordination".into()]),
            now(),
        )
        .unwrap();
    let id = list.set.clone().unwrap();
    assert_eq!(list.subscriptions.len(), 1);
    assert_eq!(list.subscriptions[0].owner, "grant:01BOB");
    // Subscribing again with the same terms changes nothing.
    let next = hub.store().bounds().unwrap().next;
    hub.subscribe(
        &bob,
        &subscribe(|r| {
            r.id = Some(id.clone());
            r.topics = vec!["coordination".into()];
        }),
        now(),
    )
    .unwrap();
    assert_eq!(hub.store().bounds().unwrap().next, next);

    // Only posts after the subscription; Bob's own posts never.
    hub.post(&alice, &reply(&early.thread.id, "After"), now())
        .unwrap();
    hub.post(&bob, &post("topic:coordination", "Mine"), now())
        .unwrap();
    let inbox = hub.inbox(&bob, None, 20, now()).unwrap();
    let bodies: Vec<&str> = inbox.items.iter().map(|i| i.post.body.as_str()).collect();
    assert_eq!(bodies, ["After"]);
    assert_eq!(hub.unread(&bob, now()).unwrap(), 1);

    // Removing it takes the matches out.
    let removed = hub
        .subscribe(&bob, &subscribe(|r| r.remove = Some(id.clone())), now())
        .unwrap();
    assert_eq!(removed.removed.as_deref(), Some(id.as_str()));
    assert!(removed.subscriptions.is_empty());
    assert_eq!(hub.unread(&bob, now()).unwrap(), 0);

    // A direct thread Bob is not in can't be subscribed to, and Alice can't
    // remove Bob's subscriptions.
    let direct = hub
        .post(&alice, &post("human:eric", "Private"), now())
        .unwrap();
    let error = hub
        .subscribe(
            &bob,
            &subscribe(|r| r.threads = vec![direct.thread.id.clone()]),
            now(),
        )
        .unwrap_err();
    assert_eq!(error.code(), "invalid_argument");
    let principal = hub
        .subscribe(
            &bob,
            &subscribe(|r| r.principals = vec!["grant:alice".into()]),
            now(),
        )
        .unwrap();
    assert_eq!(principal.subscriptions[0].principals, ["grant:01ALICE"]);
    let error = hub
        .subscribe(
            &alice,
            &subscribe(|r| r.remove = principal.set.clone()),
            now(),
        )
        .unwrap_err();
    assert_eq!(error.code(), "invalid_argument");

    // A principal subscription brings Alice's visible posts, not her
    // direct mail.
    hub.post(&alice, &reply(&early.thread.id, "Seen"), now())
        .unwrap();
    hub.post(&alice, &reply(&direct.thread.id, "Hidden"), now())
        .unwrap();
    let inbox = hub.inbox(&bob, None, 20, now()).unwrap();
    let bodies: Vec<&str> = inbox.items.iter().map(|i| i.post.body.as_str()).collect();
    assert_eq!(bodies, ["Seen"]);
}

#[test]
fn path_subscriptions_bring_wiki_changes_the_reader_may_see() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let change = |path: &str| WikiChange {
        path: path.to_string(),
        change: ChangeKind::Modified,
        from: None,
    };
    // Nobody watches paths: nothing is recorded.
    assert_eq!(
        hub.record_wiki_changes(&[change("Projects/A.md")], None, now())
            .unwrap(),
        0
    );
    let mut reader = writer("01READER", "reader");
    reader.read_paths = Some(vulcan_core::PathPermission::from_config(
        &vulcan_core::PathPermissionConfig::Rules(vulcan_core::PathPermissionRules {
            allow: vec!["folder:Projects/**".to_string()],
            deny: Vec::new(),
        }),
    ));
    let error = hub
        .subscribe(
            &reader,
            &subscribe(|r| r.paths = vec!["**/*.md".into()]),
            now(),
        )
        .unwrap_err();
    assert_eq!(error.code(), "permission_denied");
    let list = hub
        .subscribe(
            &reader,
            &subscribe(|r| r.paths = vec!["Projects/**".into()]),
            now(),
        )
        .unwrap();
    let id = list.set.unwrap();
    let error = hub
        .subscribe(
            &reader,
            &subscribe(|r| r.paths = vec!["../x".into()]),
            now(),
        )
        .unwrap_err();
    assert_eq!(error.code(), "invalid_argument");

    let recorded = hub
        .record_wiki_changes(
            &[change("Projects/A.md"), change("Journal/B.md")],
            Some("abc123"),
            now(),
        )
        .unwrap();
    assert_eq!(recorded, 1);
    let inbox = hub.inbox(&reader, None, 20, now()).unwrap();
    assert!(inbox.items.is_empty());
    assert_eq!(inbox.events.len(), 1);
    let event = &inbox.events[0];
    assert_eq!(event.kind, "wiki.changed");
    assert_eq!(event.subscription, id);
    assert_eq!(event.changes, [change("Projects/A.md")]);
    assert_eq!(event.commit.as_deref(), Some("abc123"));
    assert_eq!(inbox.unread, 1);
    assert_eq!(inbox.next_position, event.position);

    // Marking it read clears it; the index rebuilds to the same state.
    hub.inbox(&reader, Some(event.position), 20, now()).unwrap();
    assert_eq!(hub.unread(&reader, now()).unwrap(), 0);
    hub.rebuild(now()).unwrap();
    assert_eq!(hub.unread(&reader, now()).unwrap(), 0);
    assert_eq!(hub.subscriptions(&reader, now()).unwrap().len(), 1);
}

fn source_change(source: &str, generation: u64) -> crate::hub::record::SourceChangedData {
    crate::hub::record::SourceChangedData {
        vault: "notes".to_string(),
        source: source.to_string(),
        generation,
        baseline: false,
        added: 1,
        changed: 2,
        removed: 0,
    }
}

#[test]
fn source_subscriptions_bring_source_changes_the_reader_may_read() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    // Nobody watches the source: nothing is recorded.
    assert!(!hub
        .record_source_change(&source_change("personal", 1), now())
        .unwrap());

    let profile = |sources: &str| -> vulcan_core::PermissionProfile {
        toml::from_str(&format!("sources = {{ read = {sources} }}")).unwrap()
    };
    let mut reader = writer("01READER", "reader");
    reader.read_profiles = vec![("agent".to_string(), profile(r#"["personal"]"#))];
    for (term, code) in [
        ("source:work", "permission_denied"),
        ("source:*", "permission_denied"),
        ("source:", "invalid_argument"),
        ("source:a/b", "invalid_argument"),
    ] {
        let error = hub
            .subscribe(&reader, &subscribe(|r| r.paths = vec![term.into()]), now())
            .unwrap_err();
        assert_eq!(error.code(), code, "{term}");
    }
    let id = hub
        .subscribe(
            &reader,
            &subscribe(|r| r.paths = vec!["source:personal".into()]),
            now(),
        )
        .unwrap()
        .set
        .unwrap();
    let mut everything = writer("01ALL", "all");
    everything.read_profiles = vec![("all".to_string(), profile(r#""all""#))];
    hub.subscribe(
        &everything,
        &subscribe(|r| r.paths = vec!["source:*".into()]),
        now(),
    )
    .unwrap();

    // Baselines and empty deltas are never recorded.
    let mut baseline = source_change("personal", 2);
    baseline.baseline = true;
    assert!(!hub.record_source_change(&baseline, now()).unwrap());
    let mut empty = source_change("personal", 2);
    (empty.added, empty.changed) = (0, 0);
    assert!(!hub.record_source_change(&empty, now()).unwrap());

    assert!(hub
        .record_source_change(&source_change("personal", 2), now())
        .unwrap());
    assert!(hub
        .record_source_change(&source_change("work", 7), now())
        .unwrap());
    let inbox = hub.inbox(&reader, None, 20, now()).unwrap();
    assert_eq!(inbox.events.len(), 1);
    let event = &inbox.events[0];
    assert_eq!(event.kind, "source.changed");
    assert_eq!(event.subscription, id);
    assert!(event.changes.is_empty());
    assert_eq!(event.source, Some(source_change("personal", 2)));
    let all = hub.inbox(&everything, None, 20, now()).unwrap();
    let names: Vec<&str> = all
        .events
        .iter()
        .filter_map(|event| event.source.as_ref())
        .map(|source| source.source.as_str())
        .collect();
    assert_eq!(names, ["personal", "work"]);

    // A person's feed carries it as a subscription match (agents' feeds
    // leave subscription matches in the inbox); the index rebuilds to the
    // same state.
    let eric = HubCaller::human("eric");
    hub.subscribe(
        &eric,
        &subscribe(|r| r.paths = vec!["source:personal".into()]),
        now(),
    )
    .unwrap();
    assert!(hub
        .record_source_change(&source_change("personal", 3), now())
        .unwrap());
    let feed = hub.feed(&eric, 0, 20, now()).unwrap();
    assert!(feed
        .events
        .iter()
        .any(|event| event.kind == "subscription.matched"
            && event.data["source"]["source"] == "personal"));
    hub.rebuild(now()).unwrap();
    assert_eq!(hub.inbox(&reader, None, 20, now()).unwrap().events.len(), 2);
    assert_eq!(
        hub.subscriptions(&reader, now()).unwrap()[0].paths,
        ["source:personal"]
    );
}

#[test]
fn inbox_pages_interleave_posts_and_events_by_position() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let eric = HubCaller::human("eric");
    let agent = writer("01A", "agent");
    hub.subscribe(&eric, &subscribe(|r| r.paths = vec!["*.md".into()]), now())
        .unwrap();
    let change = WikiChange {
        path: "Home.md".to_string(),
        change: ChangeKind::Created,
        from: None,
    };
    hub.post(&agent, &post("human:eric", "One"), now()).unwrap();
    hub.record_wiki_changes(std::slice::from_ref(&change), None, now())
        .unwrap();
    hub.post(&agent, &post("human:eric", "Two"), now()).unwrap();
    let first = hub.inbox(&eric, None, 2, now()).unwrap();
    assert_eq!(first.items.len(), 1);
    assert_eq!(first.events.len(), 1);
    assert!(first.has_more);
    assert_eq!(first.unread, 3);
    let second = hub
        .inbox(&eric, Some(first.next_position), 2, now())
        .unwrap();
    assert_eq!(second.items.len(), 1);
    assert_eq!(second.items[0].post.body, "Two");
    assert!(second.events.is_empty());
    assert!(!second.has_more);
}

#[test]
fn a_limit_out_of_range_is_clamped_and_never_stops_the_hub() {
    let temporary = tempfile::tempdir().unwrap();
    let paths = VaultPaths::new(temporary.path());
    let mut config = config();
    config.limits.posts_per_hour = 1000;
    config.limits.open_asks = 0;
    config.limits.pending_timers = 1000;
    config.limits.min_timer_delay_minutes = 0;
    let hub = Hub::open(&paths, &config).unwrap();
    let limits = &hub.config().limits;
    assert_eq!(
        (
            limits.open_asks,
            limits.pending_timers,
            limits.min_timer_delay_minutes
        ),
        (1, 100, 1)
    );
    // The clamped delay applies: under a minute is still refused.
    let agent = writer("01LOOP", "looper");
    let mut request = post("grant:looper", "Wake me.");
    request.not_before = Some("30s".to_string());
    let refused = hub.post(&agent, &request, now()).unwrap_err();
    assert!(
        refused.to_string().ends_with("at least 1 minute"),
        "{refused}"
    );
}

#[test]
fn the_watcher_echo_of_a_synced_change_is_dropped() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    std::fs::create_dir_all(root.join(".vulcan")).unwrap();
    std::fs::write(
        root.join(".vulcan/config.toml"),
        "[hub]\nenabled = true\n[hub.humans.eric]\n",
    )
    .unwrap();
    std::fs::write(root.join("Home.md"), "# Home\n").unwrap();
    let paths = VaultPaths::new(root);
    let config = vulcan_core::load_vault_config(&paths).config.hub;
    let hub = Hub::open(&paths, &config).unwrap();
    let eric = HubCaller::human("eric");
    hub.subscribe(
        &eric,
        &subscribe(|r| r.paths = vec!["**".into()]),
        jiff::Timestamp::now(),
    )
    .unwrap();

    assert_eq!(
        record_vault_changes(&paths, ["Home.md", "Gone.md"], Some("c0ffee")).unwrap(),
        1
    );
    // The watcher then sees the same files: nothing new.
    assert_eq!(record_vault_changes(&paths, ["Home.md"], None).unwrap(), 0);
    assert_eq!(
        record_vault_changes(&paths, [".vulcan/cache.db"], None).unwrap(),
        0
    );
    let inbox = hub.inbox(&eric, None, 20, jiff::Timestamp::now()).unwrap();
    assert_eq!(inbox.events.len(), 1);
    let kinds: Vec<(String, ChangeKind)> = inbox.events[0]
        .changes
        .iter()
        .map(|change| (change.path.clone(), change.change))
        .collect();
    assert_eq!(
        kinds,
        [
            ("Home.md".to_string(), ChangeKind::Modified),
            ("Gone.md".to_string(), ChangeKind::Deleted)
        ]
    );
    // A vault without a hub records nothing.
    let other = tempfile::tempdir().unwrap();
    assert_eq!(
        record_vault_changes(&VaultPaths::new(other.path()), ["A.md"], None).unwrap(),
        0
    );
}

#[test]
fn the_feed_carries_inbox_items_and_holds_back_agent_loops() {
    let mut config = config();
    config.limits.agent_only_streak = 2;
    config.limits.posts_per_hour = 1000;
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let alice = writer("01ALICE", "alice");
    let bob = writer("01BOB", "bob");
    hub.subscribe(
        &bob,
        &subscribe(|r| r.topics = vec!["coordination".into()]),
        now(),
    )
    .unwrap();
    // A topic thread Bob did not start only reaches his inbox: agents are
    // woken by asks, direct posts and threads they started (§5.4).
    let other = hub
        .post(&alice, &post("topic:coordination", "Elsewhere"), now())
        .unwrap();
    assert!(hub.feed(&bob, 0, 20, now()).unwrap().events.is_empty());
    assert_eq!(hub.unread(&bob, now()).unwrap(), 1);
    let started = hub
        .post(&bob, &post("topic:coordination", "Zero"), now())
        .unwrap();
    let thread = started.thread.id.clone();
    hub.post(&alice, &reply(&thread, "One"), now()).unwrap();
    hub.post(&bob, &reply(&thread, "Two"), now()).unwrap();
    hub.post(&alice, &reply(&thread, "Three"), now()).unwrap();
    hub.post(&bob, &reply(&thread, "Four"), now()).unwrap();
    hub.post(&alice, &reply(&thread, "Five"), now()).unwrap();

    // Bob's feed: One (a run of 2) pushes; Three and Five end runs of 4
    // and 6 agent posts, so they are held back but stay in the inbox.
    let page = hub.feed(&bob, other.post.position, 20, now()).unwrap();
    let bodies = |page: &FeedPage| -> Vec<String> {
        page.events
            .iter()
            .map(|event| event.data["body"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(bodies(&page), ["One"]);
    assert_eq!(page.events[0].kind, "post.created");
    // Bob started the thread: its posts are for him.
    assert_eq!(page.events[0].data["for_you"], true);
    assert_eq!(page.next, page.tail);
    assert_eq!(hub.unread(&bob, now()).unwrap(), 4);

    // A human post ends the run.
    hub.post(&HubCaller::human("eric"), &reply(&thread, "Stop"), now())
        .unwrap();
    hub.post(&alice, &reply(&thread, "Six"), now()).unwrap();
    let page = hub.feed(&bob, page.next, 20, now()).unwrap();
    assert_eq!(bodies(&page), ["Stop", "Six"]);
    assert!(page
        .events
        .iter()
        .all(|event| event.data["for_you"] == true));
    // The feed never moves the read position.
    assert_eq!(hub.unread(&bob, now()).unwrap(), 6);
    // A direct thread always is.
    hub.post(&alice, &post("grant:bob", "Direct"), now())
        .unwrap();
    let direct = hub.feed(&bob, page.next, 20, now()).unwrap();
    assert_eq!(bodies(&direct), ["Direct"]);
    assert_eq!(direct.events[0].data["for_you"], true);
}

#[test]
#[allow(clippy::too_many_lines)] // one choice story, end to end
fn people_answer_choices_once_and_only_on_the_open_latest_question() {
    let mut config = config();
    config.humans.insert(
        "ana".to_string(),
        HubHumanConfig {
            me: None,
            delivery: Vec::new(),
            profile: None,
        },
    );
    config.roles.insert(
        "owner".to_string(),
        vec!["human:eric".to_string(), "human:ana".to_string()].into(),
    );
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let offer = |choices: &[&str], expects_reply: bool| PostRequest {
        expects_reply,
        choices: choices.iter().map(ToString::to_string).collect(),
        ..post("@owner", "Ship the release?")
    };
    let plain = writer("01PLAIN", "plain");
    let refused = hub
        .post(&plain, &offer(&["Ship", "Wait"], true), now())
        .unwrap_err();
    assert_eq!(refused.code(), "permission_denied");
    let asker = agent(
        "01ASK",
        "asker",
        &HubPermissionConfig::Rules(HubPermissionRules {
            choices: true,
            ..HubPermissionConfig::post_all().rules()
        }),
    );
    for bad in [
        offer(&["Ship"], false),
        offer(&["Yes"], true),
        offer(&["no 7f3a"], true),
        offer(&["Mute"], true),
        offer(&["Ship", "ship"], true),
        offer(&["A", "B", "C", "D", "E"], true),
        offer(&["two\nlines"], true),
        offer(&[""], true),
    ] {
        let error = hub.post(&asker, &bad, now()).unwrap_err();
        assert_eq!(error.code(), "invalid_argument", "{bad:?}: {error}");
    }
    let offered = hub
        .post(&asker, &offer(&["Ship", " Wait a day "], true), now())
        .unwrap();
    assert_eq!(offered.post.choices, ["Ship", "Wait a day"]);
    let thread = offered.thread.id.clone();
    let question = offered.post.id.clone();

    let eric = HubCaller::human("eric");
    let wrong = hub
        .answer(&eric, &thread, &question, "Maybe", now())
        .unwrap_err();
    assert!(wrong.to_string().contains("Ship, Wait a day"), "{wrong}");
    let agent_tap = hub
        .answer(&asker, &thread, &question, "Ship", now())
        .unwrap_err();
    assert_eq!(agent_tap.code(), "permission_denied");

    let answered = hub
        .answer(&eric, &thread, &question, "Ship", now())
        .unwrap();
    assert_eq!(answered.post.body, "Answered “Ship”");
    assert_eq!(answered.post.reply_to.as_deref(), Some(question.as_str()));
    let recorded = answered.post.ask_answer.clone().unwrap();
    assert_eq!(recorded.ask, question);
    assert_eq!(recorded.choice.as_deref(), Some("Ship"));
    // Tapping again gives the first answer back; another choice is refused.
    let again = hub
        .answer(&eric, &thread, &question, "Ship", later(1))
        .unwrap();
    assert!(again.replayed);
    assert_eq!(again.post.id, answered.post.id);
    assert!(hub
        .answer(&eric, &thread, &question, "Wait a day", later(1))
        .is_err());
    // Someone else cannot answer what is answered.
    let late = hub
        .answer(
            &HubCaller::human("ana"),
            &thread,
            &question,
            "Wait a day",
            later(1),
        )
        .unwrap_err();
    assert!(
        late.to_string().contains("Already answered") || late.code() == "not_found",
        "{late}"
    );
    // An answer is never mistaken for a verdict, and survives a rebuild.
    hub.rebuild(now()).unwrap();
    let page = hub.thread(&eric, &thread, None, 10, now()).unwrap();
    assert_eq!(page.posts[0].choices, ["Ship", "Wait a day"]);
    assert_eq!(
        page.posts[1].ask_answer.as_ref().unwrap().choice.as_deref(),
        Some("Ship")
    );
    // A post cannot claim to be an answer through the ordinary path.
    let forged = hub
        .post(
            &asker,
            &PostRequest {
                answer: Some(ChoiceAnswer {
                    post: question.clone(),
                    choice: "Ship".to_string(),
                }),
                ..reply(&thread, "Chose “Ship”")
            },
            now(),
        )
        .unwrap_err();
    assert_eq!(forged.code(), "permission_denied");
}

#[test]
fn urgent_posts_need_the_capability_and_have_their_own_limit() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let urgent = |to: &str| PostRequest {
        priority: Priority::Urgent,
        ..post(to, "Disk full")
    };
    let plain = writer("01PLAIN", "plain");
    let refused = hub.post(&plain, &urgent("@owner"), now()).unwrap_err();
    assert_eq!(refused.code(), "permission_denied");
    assert!(refused.to_string().contains("urgent = true"), "{refused}");

    let capable = agent(
        "01PAGER",
        "pager",
        &HubPermissionConfig::Rules(HubPermissionRules {
            urgent: true,
            ..HubPermissionConfig::post_all().rules()
        }),
    );
    assert!(capable.access.urgent);
    hub.post(&capable, &urgent("@owner"), now()).unwrap();
    hub.post(&capable, &urgent("@owner"), later(1)).unwrap();
    let limited = hub.post(&capable, &urgent("@owner"), later(2)).unwrap_err();
    assert_eq!(limited.code(), "rate_limited");
    // High still goes through, and the limit is per hour.
    hub.post(
        &capable,
        &PostRequest {
            priority: Priority::High,
            ..post("@owner", "Disk nearly full")
        },
        later(2),
    )
    .unwrap();
    hub.post(&capable, &urgent("@owner"), later(61)).unwrap();
    // Read access cannot carry the capability.
    let reader = HubGrant::from_config(&HubPermissionConfig::Rules(HubPermissionRules {
        access: HubAccess::Read,
        urgent: true,
        ..HubPermissionConfig::post_all().rules()
    }));
    assert!(!reader.urgent);
    // People are not limited by it.
    hub.post(&HubCaller::human("eric"), &urgent("grant:pager"), now())
        .unwrap();
}

#[test]
fn the_channel_relays_approval_prompts_through_a_real_hub() {
    use super::channel::{ChannelServer, LocalChannelSource};

    let fixture = fixture(config());
    let source = LocalChannelSource::new(
        open_at(&fixture.directory, config()),
        writer("k-claude", "claude-code@normandy"),
        "grimoire".to_string(),
    );
    let mut server = ChannelServer::with_permission_relay(source, "eric");
    server.handle(&serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}));
    server.handle(&serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    assert!(server.poll().unwrap().is_empty());
    server.handle(&serde_json::json!({
        "jsonrpc": "2.0",
        "method": "notifications/claude/channel/permission_request",
        "params": {"request_id": "qrstu", "tool_name": "Bash",
            "description": "List files", "input_preview": "ls -la"},
    }));
    assert!(server.take_problems().is_empty());

    // Eric sees the prompt in his inbox and answers it from Telegram.
    let eric = HubCaller::human_via("eric", "telegram");
    let inbox = fixture.hub.inbox(&eric, None, 10, later(1)).unwrap();
    let prompt = &inbox.items[0];
    assert!(
        prompt.post.body.contains("`yes qrstu`"),
        "{}",
        prompt.post.body
    );
    assert!(prompt.post.expects_reply);
    // A person at the device's shell is not an authenticated approver.
    fixture
        .hub
        .post(
            &HubCaller::human("eric"),
            &reply(&prompt.post.thread, "yes qrstu"),
            later(2),
        )
        .unwrap();
    fixture
        .hub
        .post(&eric, &reply(&prompt.post.thread, "no qrstu"), later(3))
        .unwrap();

    let pushed = server.poll().unwrap();
    assert_eq!(pushed.len(), 2, "{pushed:?}");
    assert_eq!(pushed[0]["method"], "notifications/claude/channel");
    assert_eq!(
        pushed[1],
        serde_json::json!({"jsonrpc": "2.0",
            "method": "notifications/claude/channel/permission",
            "params": {"request_id": "qrstu", "behavior": "deny"}})
    );
}

#[test]
fn agents_register_renew_and_drop_leased_webhooks() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let mut alice = writer("01A", "alice@host");
    alice.session = Some("dispatcher".to_string());
    let bob = writer("01B", "bob@host");

    let first = hub
        .register_webhook(&alice, &webhook("https://hub.sprites.app/wake"), now())
        .unwrap();
    assert_eq!(first.owner, "session:dispatcher/01A");
    assert_eq!(first.expires_at, "2026-12-13T18:00:00.000Z");
    // Registering the same URL again renews the lease of the same webhook.
    let mut renewal = webhook("https://hub.sprites.app/wake");
    renewal.ttl = Some("10d".to_string());
    let renewed = hub.register_webhook(&alice, &renewal, later(60)).unwrap();
    assert_eq!(renewed.id, first.id);
    assert_eq!(renewed.expires_at, "2026-12-16T19:00:00.000Z");
    assert_eq!(hub.webhooks(&alice, later(60)).unwrap().len(), 1);
    assert!(hub.webhooks(&bob, later(60)).unwrap().is_empty());

    // Delivery sees it with its secret, read as alice's session.
    let active = hub.active_webhooks(later(60)).unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].secret, "0123456789abcdef0123");
    assert_eq!(active[0].caller.session.as_deref(), Some("dispatcher"));
    // Past the lease it is gone.
    let after_lease = later(11 * 24 * 60);
    assert!(hub.active_webhooks(after_lease).unwrap().is_empty());
    assert!(hub.webhooks(&alice, after_lease).unwrap().is_empty());

    // Others cannot drop it; its owner can, through subscribe too.
    assert!(hub.remove_webhook(&bob, &first.id, later(61)).is_err());
    let listed = hub
        .subscribe(
            &alice,
            &subscribe(|r| r.remove_webhook = Some(first.id.clone())),
            later(61),
        )
        .unwrap();
    assert!(listed.webhooks.is_empty());
    let listed = hub
        .subscribe(
            &alice,
            &subscribe(|r| r.webhook = Some(webhook("https://other.sprites.app/"))),
            later(62),
        )
        .unwrap();
    assert_eq!(listed.webhooks.len(), 1, "{listed:?}");

    // Hosts off the allowlist, people, short secrets and long leases are refused.
    for (caller, request, code) in [
        (&bob, webhook("https://evil.example/"), "permission_denied"),
        (
            &HubCaller::human("eric"),
            webhook("https://hub.sprites.app/"),
            "invalid_argument",
        ),
        (
            &bob,
            webhooks::WebhookRequest {
                secret: "short".to_string(),
                ..webhook("https://hub.sprites.app/")
            },
            "invalid_argument",
        ),
        (
            &bob,
            webhooks::WebhookRequest {
                ttl: Some("60d".to_string()),
                ..webhook("https://hub.sprites.app/")
            },
            "invalid_argument",
        ),
    ] {
        let error = hub.register_webhook(caller, &request, now()).unwrap_err();
        assert_eq!(error.code(), code, "{error}");
    }
    let mut closed = config();
    closed.webhooks.allowed_hosts.clear();
    let closed = super::Hub::with_store(
        closed,
        hub.store.clone(),
        HubIndex::at(fixture.directory.join("index.sqlite")),
    );
    assert!(closed
        .register_webhook(&bob, &webhook("https://hub.sprites.app/"), now())
        .unwrap_err()
        .to_string()
        .contains("takes no webhooks"));

    // The index rebuilds the registry from the stream.
    let lease = hub.active_webhooks(later(63)).unwrap();
    hub.rebuild(later(63)).unwrap();
    assert_eq!(hub.active_webhooks(later(63)).unwrap().len(), lease.len());
}

#[test]
fn a_delayed_post_is_written_now_and_reaches_inboxes_when_due() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let alice = writer("01A", "alice@host");
    let bob = writer("01B", "bob@host");
    let started = hub
        .post(&alice, &post("topic:coordination", "Kick-off"), now())
        .unwrap();
    hub.inbox(&bob, Some(started.post.position), 10, now())
        .unwrap();

    let mut timer = reply(&started.thread.id, "Check the build again.");
    timer.not_before = Some("2h".to_string());
    timer.idempotency_key = Some("check-build".to_string());
    let scheduled = hub.post(&bob, &timer, now()).unwrap();
    assert_eq!(scheduled.post.position, 0);
    assert_eq!(
        scheduled.not_before.as_deref(),
        Some("2026-12-06T20:00:00.000Z")
    );
    // Repeating it before it is due answers with the same scheduled post.
    let again = hub.post(&bob, &timer, later(5)).unwrap();
    assert!(again.replayed);
    assert_eq!(again.post.id, scheduled.post.id);
    // Not yet due: in no inbox and not in the thread.
    assert!(hub
        .inbox(&alice, None, 10, later(60))
        .unwrap()
        .items
        .iter()
        .all(|item| item.post.id != scheduled.post.id));

    // Due: released by the next look, once, with its own id and time.
    let due = later(121);
    let inbox = hub.inbox(&alice, None, 10, due).unwrap();
    let delivered: Vec<_> = inbox
        .items
        .iter()
        .filter(|item| item.post.id == scheduled.post.id)
        .collect();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].post.time, "2026-12-06T20:00:00.000Z");
    assert!(delivered[0].post.position > started.post.position);
    // A second hub on the same store finding it due adds nothing.
    let other = open_at(&fixture.directory, config());
    other.release_due(later(122)).unwrap();
    let thread = hub
        .thread(&alice, &started.thread.id, None, 50, later(123))
        .unwrap();
    assert_eq!(thread.posts.len(), 2);
    // Repeating it after delivery returns the delivered post.
    let replayed = hub.post(&bob, &timer, later(130)).unwrap();
    assert!(replayed.replayed);
    assert_eq!(replayed.post.id, scheduled.post.id);
    assert_eq!(replayed.not_before, None);

    // Absolute times work; past ones post now; more than 30 days is refused.
    let mut absolute = reply(&started.thread.id, "At noon.");
    absolute.not_before = Some("2026-12-07T12:00:00Z".to_string());
    assert_eq!(
        hub.post(&bob, &absolute, later(130))
            .unwrap()
            .not_before
            .as_deref(),
        Some("2026-12-07T12:00:00.000Z")
    );
    let mut past = reply(&started.thread.id, "Now.");
    past.not_before = Some("2026-12-01T12:00:00Z".to_string());
    assert!(hub.post(&bob, &past, later(130)).unwrap().post.position > 0);
    let mut far = reply(&started.thread.id, "Later.");
    far.not_before = Some("31d".to_string());
    assert!(matches!(
        hub.post(&bob, &far, later(130)),
        Err(HubError::Argument {
            parameter: "not_before",
            ..
        })
    ));
    far.not_before = Some("soon".to_string());
    assert!(hub.post(&bob, &far, later(130)).is_err());
}

#[test]
fn a_delayed_post_to_oneself_reaches_and_wakes_its_sender_when_due() {
    let mut config = config();
    config.roles.insert(
        "dispatcher".to_string(),
        vec!["grant:hub-sprite".to_string()].into(),
    );
    let fixture = fixture(config);
    let hub = &fixture.hub;
    // A dispatched agent without a session label, which has never posted:
    // its own name resolves to itself.
    let gandalf = writer("01GANDALF", "gandalf-agent");
    let mut timer = post("grant:gandalf-agent", "Wake up: check the deploy.");
    timer.not_before = Some("2h".to_string());
    let scheduled = hub.post(&gandalf, &timer, now()).unwrap();
    assert_eq!(hub.unread(&gandalf, later(60)).unwrap(), 0);
    assert!(hub
        .feed(&gandalf, 0, 20, later(60))
        .unwrap()
        .events
        .is_empty());
    let due = later(121);
    assert_eq!(hub.unread(&gandalf, due).unwrap(), 1);
    let feed = hub.feed(&gandalf, 0, 20, due).unwrap();
    assert_eq!(feed.events.len(), 1);
    assert_eq!(feed.events[0].data["id"], scheduled.post.id);
    // An ordinary post to oneself is still one's own.
    hub.post(&gandalf, &post("grant:gandalf-agent", "A note."), due)
        .unwrap();
    assert_eq!(hub.unread(&gandalf, due).unwrap(), 1);

    // A session's timer to itself, and a role holder's to its role.
    let mut session = writer("01GANDALF", "gandalf-agent");
    session.session = Some("ec".to_string());
    let mut timer = post("session:ec/gandalf-agent", "Session timer.");
    timer.not_before = Some("1h".to_string());
    hub.post(&session, &timer, due).unwrap();
    let sprite = writer("01SPRITE", "hub-sprite");
    let mut timer = post("@dispatcher", "Standup time.");
    timer.not_before = Some("1h".to_string());
    hub.post(&sprite, &timer, due).unwrap();
    let after = later(200);
    assert!(hub
        .inbox(&session, None, 20, after)
        .unwrap()
        .items
        .iter()
        .any(|item| item.post.body == "Session timer."));
    let feed = hub.feed(&sprite, 0, 20, after).unwrap();
    assert_eq!(feed.events.len(), 1);
    assert_eq!(feed.events[0].data["body"], "Standup time.");
    // A delayed post to someone else does not come back to its sender.
    let mut later_post = post("@dispatcher", "From Gandalf, later.");
    later_post.not_before = Some("1h".to_string());
    hub.post(&gandalf, &later_post, after).unwrap();
    let much_later = later(300);
    assert!(hub
        .inbox(&gandalf, None, 50, much_later)
        .unwrap()
        .items
        .iter()
        .all(|item| item.post.body != "From Gandalf, later."));
}

#[test]
fn timers_wait_long_enough_and_are_few_so_they_cannot_loop() {
    let mut config = config();
    config.limits.posts_per_hour = 1000;
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let agent = writer("01LOOP", "looper");
    let timer = |delay: &str| {
        let mut request = post("grant:looper", "Wake me.");
        request.not_before = Some(delay.to_string());
        request
    };
    // A wake loop of 30 one-second timers stops at the first.
    let refused = hub.post(&agent, &timer("1s"), now()).unwrap_err();
    assert_eq!(refused.code(), "invalid_argument");
    assert!(refused.to_string().contains("at least 5 minutes"));
    // A loop at the shortest delay wakes at most 12 times an hour: each
    // wake sets the next timer.
    let mut clock = now();
    let mut wakes = 0;
    for _ in 0..30 {
        hub.post(&agent, &timer("5m"), clock).unwrap();
        clock = clock
            .checked_add(jiff::SignedDuration::from_mins(5))
            .unwrap();
        let page = hub.inbox(&agent, None, 50, clock).unwrap();
        wakes += page.items.len();
        hub.inbox(&agent, Some(page.next_position), 50, clock)
            .unwrap();
    }
    assert_eq!(wakes, 30);
    assert!(clock.duration_since(now()) >= jiff::SignedDuration::from_mins(150));
    // A burst of timers stops at the cap.
    for _ in 0..HubLimitsConfig::default().pending_timers {
        hub.post(&agent, &timer("1h"), clock).unwrap();
    }
    let capped = hub.post(&agent, &timer("1h"), clock).unwrap_err();
    assert!(capped.to_string().contains("timers waiting"), "{capped}");
    // A delayed post to someone else is no timer.
    let mut other = post("topic:coordination", "Later.");
    other.not_before = Some("1m".to_string());
    hub.post(&agent, &other, clock).unwrap();
}

#[test]
fn the_timer_delay_and_count_are_settings() {
    let mut config = config();
    config.limits.posts_per_hour = 1000;
    config.limits.min_timer_delay_minutes = 1;
    config.limits.pending_timers = 2;
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let agent = writer("01LOOP", "looper");
    let timer = |delay: &str| {
        let mut request = post("grant:looper", "Wake me.");
        request.not_before = Some(delay.to_string());
        request
    };
    let refused = hub.post(&agent, &timer("30s"), now()).unwrap_err();
    assert!(
        refused.to_string().ends_with("at least 1 minute"),
        "{refused}"
    );
    hub.post(&agent, &timer("2m"), now()).unwrap();
    hub.post(&agent, &timer("3m"), now()).unwrap();
    let capped = hub.post(&agent, &timer("4m"), now()).unwrap_err();
    assert!(capped.to_string().contains("2 timers waiting"), "{capped}");
    assert!(
        capped
            .to_string()
            .contains("`[hub.limits] pending_timers` = 2"),
        "{capped}"
    );
}

#[test]
fn delayed_posts_count_against_the_rate_limits_while_they_wait() {
    let mut config = config();
    config.limits.posts_per_hour = 5;
    config.limits.human_posts_per_hour = 1;
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let agent = writer("01BURST", "burst");
    let delayed = |to: &str| {
        let mut request = post(to, "Later.");
        request.not_before = Some("1m".to_string());
        request
    };
    // Ten delayed posts to a person: the second is over the people limit.
    hub.post(&agent, &delayed("@owner"), now()).unwrap();
    let error = hub.post(&agent, &delayed("@owner"), now()).unwrap_err();
    assert_eq!(error.code(), "rate_limited");
    // A burst of forty: the sixth is over the post limit.
    for _ in 0..4 {
        hub.post(&agent, &delayed("topic:coordination"), now())
            .unwrap();
    }
    let mut refused = 0;
    for _ in 0..35 {
        if hub
            .post(&agent, &delayed("topic:coordination"), now())
            .is_err()
        {
            refused += 1;
        }
    }
    assert_eq!(refused, 35);
    // Once delivered they count by their time, as other posts do.
    assert_eq!(hub.unread(&HubCaller::human("eric"), later(2)).unwrap(), 1);
}

#[test]
fn delayed_posts_count_against_the_rate_limits_only_near_their_due_time() {
    let mut config = config();
    config.limits.human_posts_per_hour = 2;
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let agent = writer("01FAR", "far");
    let delayed = |due: &str| {
        let mut request = post("@owner", "Later.");
        request.not_before = Some(due.to_string());
        request
    };
    // Two posts due in ten and twenty days do not hold back one tomorrow.
    hub.post(&agent, &delayed("10d"), now()).unwrap();
    hub.post(&agent, &delayed("20d"), now()).unwrap();
    hub.post(&agent, &post("@owner", "Now."), later(24 * 60))
        .unwrap();
    // Near its due time a delayed post counts: one more there is the
    // second, a third is refused, and the retry time is an hour after the
    // earliest of them.
    let ten_days = later(10 * 24 * 60);
    hub.post(&agent, &delayed("10d"), now()).unwrap();
    let error = hub.post(&agent, &delayed("10d"), now()).unwrap_err();
    let HubError::RateLimited { retry_after, .. } = error else {
        panic!("{error:?}");
    };
    let retry: jiff::Timestamp = retry_after.parse().unwrap();
    assert_eq!(
        retry,
        ten_days
            .checked_add(jiff::SignedDuration::from_hours(1))
            .unwrap()
    );
}

#[test]
fn a_refusal_s_retry_time_waits_for_posts_due_later_in_the_window() {
    let mut config = config();
    config.limits.human_posts_per_hour = 2;
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let agent = writer("01LATER", "later");
    let delayed = |due: &str| {
        let mut request = post("@owner", "Later.");
        request.not_before = Some(due.to_string());
        request
    };
    // One post now and one due in 30 minutes fill the window; one due in
    // 90 minutes counts only near its time.
    hub.post(&agent, &post("@owner", "Now."), now()).unwrap();
    hub.post(&agent, &delayed("30m"), now()).unwrap();
    hub.post(&agent, &delayed("90m"), now()).unwrap();
    let error = hub
        .post(&agent, &post("@owner", "More."), now())
        .unwrap_err();
    let HubError::RateLimited { retry_after, .. } = error else {
        panic!("{error:?}");
    };
    // An hour after the first post the ones due at 30 and 90 minutes still
    // fill the window; it opens when the one due at 30 minutes leaves it.
    assert_eq!(retry_after.parse::<jiff::Timestamp>().unwrap(), later(90));
    assert!(hub
        .post(&agent, &post("@owner", "Still."), later(60))
        .is_err());
    hub.post(&agent, &post("@owner", "Now."), later(90))
        .unwrap();
}

#[test]
fn a_timer_follows_its_grant_by_key_and_a_delayed_reply_to_others_stays_theirs() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent = writer("01AGENT", "old-name");
    let mut timer = post("grant:old-name", "Wake me.");
    timer.not_before = Some("1h".to_string());
    hub.post(&agent, &timer, now()).unwrap();
    // Renamed before it is due: it still reaches the grant.
    hub.note_grant_name("01AGENT", "new-name", now()).unwrap();
    let renamed = writer("01AGENT", "new-name");
    assert_eq!(hub.unread(&renamed, later(61)).unwrap(), 1);

    // Eric's delayed reply in an agent's @owner thread is for the agent.
    let eric = HubCaller::human("eric");
    let asked = hub
        .post(&renamed, &post("@owner", "May I deploy?"), later(61))
        .unwrap();
    let page = hub.inbox(&eric, None, 50, later(61)).unwrap();
    hub.inbox(&eric, Some(page.next_position), 50, later(61))
        .unwrap();
    let mut answer = reply(&asked.thread.id, "Yes, tonight.");
    answer.not_before = Some("1h".to_string());
    hub.post(&eric, &answer, later(61)).unwrap();
    assert_eq!(hub.unread(&eric, later(200)).unwrap(), 0);
    assert!(hub
        .inbox(&renamed, None, 50, later(200))
        .unwrap()
        .items
        .iter()
        .any(|item| item.post.body == "Yes, tonight."));
}

#[test]
fn a_delayed_post_is_listed_until_due_and_its_sender_or_an_operator_may_call_it_off() {
    let mut config = config();
    config
        .humans
        .insert("ana".to_string(), HubHumanConfig::default());
    config.roles.insert(
        "operator".to_string(),
        vec!["human:eric".to_string()].into(),
    );
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let alice = writer("01A", "alice@host");
    let mut other_session = alice.clone();
    other_session.session = Some("worker-2".to_string());
    let bob = writer("01B", "bob@host");
    let started = hub
        .post(&alice, &post("topic:coordination", "Kick-off"), now())
        .unwrap();
    let delayed = |body: &str, after: &str| {
        let mut request = reply(&started.thread.id, body);
        request.not_before = Some(after.to_string());
        request
    };
    let first = hub
        .post(&alice, &delayed("In two hours.", "2h"), now())
        .unwrap();
    let second = hub
        .post(&alice, &delayed("In one hour.", "1h"), now())
        .unwrap();
    let bobs = hub.post(&bob, &delayed("Bob's.", "3h"), now()).unwrap();

    // Soonest first; each sender sees their own (from any of their
    // sessions), an operator everyone's, another person none.
    let ids = |caller: &HubCaller| {
        hub.scheduled_posts(caller, later(1))
            .unwrap()
            .scheduled
            .into_iter()
            .map(|outcome| outcome.post.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&alice), [second.post.id.clone(), first.post.id.clone()]);
    assert_eq!(ids(&other_session), ids(&alice));
    assert_eq!(ids(&bob), std::slice::from_ref(&bobs.post.id));
    assert_eq!(ids(&HubCaller::human_via("eric", "web")).len(), 3);
    assert!(ids(&HubCaller::human("ana")).is_empty());

    // Someone else may not call it off.
    assert!(matches!(
        hub.cancel_scheduled(&bob, &first.post.id, later(2)),
        Err(HubError::PermissionDenied(_))
    ));
    assert!(matches!(
        hub.cancel_scheduled(&alice, "01NOSUCHPOST", later(2)),
        Err(HubError::NotFound(_))
    ));
    // Its sender may, once; again answers with it as replayed.
    let cancelled = hub
        .cancel_scheduled(&alice, &first.post.id, later(2))
        .unwrap();
    assert_eq!(cancelled.post.id, first.post.id);
    assert!(!cancelled.replayed);
    assert!(
        hub.cancel_scheduled(&other_session, &first.post.id, later(3))
            .unwrap()
            .replayed
    );
    // An operator may call off anyone's.
    hub.cancel_scheduled(
        &HubCaller::human_via("eric", "web"),
        &bobs.post.id,
        later(4),
    )
    .unwrap();
    assert_eq!(ids(&alice), std::slice::from_ref(&second.post.id));

    // Once due, only the one left is delivered, and then it can no longer
    // be called off or listed.
    let thread = hub
        .thread(&alice, &started.thread.id, None, 50, later(200))
        .unwrap();
    let bodies = thread
        .posts
        .iter()
        .map(|post| post.body.as_str())
        .collect::<Vec<_>>();
    assert_eq!(bodies, ["Kick-off", "In one hour."]);
    assert!(ids(&alice).is_empty());
    assert!(matches!(
        hub.cancel_scheduled(&alice, &second.post.id, later(201)),
        Err(HubError::Conflict(_))
    ));
    // A rebuilt index agrees.
    let rebuilt = open_at(&fixture.directory, hub.config().clone());
    rebuilt.rebuild(later(202)).unwrap();
    assert_eq!(
        rebuilt
            .thread(&alice, &started.thread.id, None, 50, later(203))
            .unwrap()
            .posts
            .len(),
        2
    );
}

#[test]
fn a_release_that_reaches_the_stream_after_its_cancellation_is_ignored() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let alice = writer("01A", "alice@host");
    let started = hub
        .post(&alice, &post("topic:coordination", "Kick-off"), now())
        .unwrap();
    let mut request = reply(&started.thread.id, "Later.");
    request.not_before = Some("1h".to_string());
    let delayed = hub.post(&alice, &request, now()).unwrap();
    // The records another device would append to release it.
    let release: Vec<crate::hub::record::HubRecord> = hub
        .store()
        .read(0, 100)
        .unwrap()
        .records
        .into_iter()
        .find(|(_, record)| record.kind == crate::hub::record::TYPE_POST_SCHEDULED)
        .map(|(_, record)| serde_json::from_value(record.data["records"].clone()).unwrap())
        .unwrap();
    hub.cancel_scheduled(&alice, &delayed.post.id, later(30))
        .unwrap();
    hub.store().append(&release).unwrap();
    let thread = hub
        .thread(&alice, &started.thread.id, None, 50, later(90))
        .unwrap();
    assert_eq!(thread.posts.len(), 1, "{:?}", thread.posts);
}

#[test]
fn reminders_of_tasks_for_agents_are_posted_once_while_open() {
    use vulcan_core::{initialize_vulcan_dir, scan_vault_with_progress, ScanMode, VaultPaths};
    let temporary = tempfile::tempdir().unwrap();
    let paths = VaultPaths::new(temporary.path());
    initialize_vulcan_dir(&paths).unwrap();
    std::fs::write(
        paths.config_file(),
        "[tasks.reminders]\ntimezone = \"UTC\"\n",
    )
    .unwrap();
    let now = jiff::Timestamp::now();
    let ago = |minutes: i64| {
        now.checked_sub(jiff::SignedDuration::from_mins(minutes))
            .unwrap()
            .strftime("%Y-%m-%dT%H:%M:%SZ")
            .to_string()
    };
    let tasknote = |title: &str, owner: &str, minutes: i64| {
        format!(
            "---\ntitle: {title}\nstatus: open\ntags: [task]\nowner: {owner}\nscheduled: {}\n\
             dateCreated: 2026-01-01T00:00:00Z\nreminders:\n  - id: r\n    type: relative\n\
             \x20   relatedTo: scheduled\n    offset: -PT0M\n---\n",
            ago(minutes)
        )
    };
    let notes = [
        ("Tasks/Deploy.md", tasknote("Deploy", "agent", 5)),
        ("Tasks/Taxes.md", tasknote("Taxes", "eric", 5)),
        ("Tasks/Stale.md", tasknote("Stale", "agent", 3 * 24 * 60)),
        ("Tasks/Later.md", tasknote("Later", "agent", -60)),
        (
            "Tasks/Done.md",
            tasknote("Done", "agent", 5).replace("status: open", "status: done"),
        ),
        (
            "Ops.md",
            format!(
                "- [ ] Rotate keys [owner:: @ops] [remind:: {}]\n",
                now.checked_sub(jiff::SignedDuration::from_mins(10))
                    .unwrap()
                    .strftime("%Y-%m-%d %H:%M")
            ),
        ),
    ];
    for (path, content) in &notes {
        let file = temporary.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }
    scan_vault_with_progress(&paths, ScanMode::Full, |_| {}).unwrap();

    let mut hub_config = config();
    hub_config.roles.insert(
        "dispatcher".to_string(),
        vec!["grant:hub-sprite".to_string()].into(),
    );
    hub_config.roles.insert(
        "ops".to_string(),
        vec!["grant:hub-sprite".to_string()].into(),
    );
    let hub = open_at(&temporary.path().join("hub"), hub_config);
    let reminders = vulcan_core::HubRemindersConfig {
        enabled: true,
        recipients: [("agent".to_string(), "@dispatcher".to_string())].into(),
        ..vulcan_core::HubRemindersConfig::default()
    };

    let first = reminders::deliver_hub_reminders(&paths, &hub, &reminders, now).unwrap();
    assert_eq!(first.posted.len(), 2, "{first:?}");
    let sprite = writer("01S", "hub-sprite");
    let inbox = hub.inbox(&sprite, None, 10, now).unwrap();
    let mut titles: Vec<_> = inbox
        .items
        .iter()
        .map(|item| item.thread_title.clone())
        .collect();
    titles.sort();
    assert_eq!(titles, ["Reminder: Deploy", "Reminder: Rotate keys"]);
    let deploy = inbox
        .items
        .iter()
        .find(|item| item.thread_title == "Reminder: Deploy")
        .unwrap();
    assert_eq!(deploy.post.sender.grant, "reminders");
    assert!(
        deploy.post.body.contains("Tasks/Deploy.md"),
        "{}",
        deploy.post.body
    );

    // Another pass, or another device on the same stream, posts nothing new.
    let second = reminders::deliver_hub_reminders(&paths, &hub, &reminders, now).unwrap();
    assert!(second.posted.is_empty());
    assert_eq!(second.already, 2);

    // Off, nothing is posted.
    let off = vulcan_core::HubRemindersConfig::default();
    assert_eq!(
        reminders::deliver_hub_reminders(&paths, &hub, &off, now).unwrap(),
        reminders::HubReminderReport::default()
    );
}

#[test]
fn a_person_acts_within_every_profile_that_bounds_them() {
    let temporary = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(temporary.path().join(".vulcan")).unwrap();
    std::fs::write(
        temporary.path().join(".vulcan/config.toml"),
        "[permissions.profiles.capture]\nread = { allow = [\"folder:Inbox/**\"] }\n\
         hub = { access = \"post\", topics = [\"coordination\"], address = [\"owner\"] }\n\n\
         [permissions.profiles.journal]\nread = { allow = [\"folder:Journal/**\"] }\n\
         hub = { access = \"read\", topics = \"all\" }\n",
    )
    .unwrap();
    let paths = VaultPaths::new(temporary.path());
    let profile = |name: &str| {
        vulcan_core::resolve_permission_profile(&paths, Some(name))
            .unwrap()
            .profile
    };
    let (writer, capture, journal) = (profile("writer"), profile("capture"), profile("journal"));
    let mut config = config();

    let undeclared = HubCaller::for_person(&config, "mallory", "telegram", &[]).unwrap_err();
    assert!(matches!(undeclared, HubError::PermissionDenied(_)));
    let owner = HubCaller::for_person(&config, "eric", "cli", &[]).unwrap();
    assert_eq!(owner, HubCaller::human("eric"));

    let caller = HubCaller::for_person(
        &config,
        "eric",
        "telegram",
        &[("writer", &writer), ("capture", &capture)],
    )
    .unwrap();
    assert_eq!(
        caller.grant_name,
        HubCaller::human_via("eric", "telegram").grant_name
    );
    assert_eq!(caller.access.access, HubAccess::Post);
    assert!(
        caller.access.topics.allows("coordination") && !caller.access.topics.allows("feedback")
    );
    assert!(caller.access.address.allows("owner") && !caller.access.address.allows("eric"));
    assert_eq!(
        caller.read_paths,
        Some(vulcan_core::PathPermission::from_config(&capture.read))
    );

    let fixture = fixture(config.clone());
    let now = jiff::Timestamp::now();
    let everything = SubscribeRequest {
        paths: vec!["**".to_string()],
        ..SubscribeRequest::default()
    };
    assert!(matches!(
        fixture.hub.subscribe(&caller, &everything, now),
        Err(HubError::PermissionDenied(_))
    ));
    let inbox = SubscribeRequest {
        paths: vec!["Inbox/**".to_string()],
        ..SubscribeRequest::default()
    };
    fixture.hub.subscribe(&caller, &inbox, now).unwrap();
    let feedback = PostRequest {
        to: Some("topic:feedback".parse().unwrap()),
        body: "Hi".to_string(),
        ..PostRequest::default()
    };
    assert!(matches!(
        fixture.hub.post(&caller, &feedback, now),
        Err(HubError::PermissionDenied(_))
    ));

    // Read paths that neither contains are refused, not guessed at.
    assert!(HubCaller::for_person(
        &config,
        "eric",
        "telegram",
        &[("capture", &capture), ("journal", &journal)]
    )
    .is_err());
    let reader = HubCaller::for_person(&config, "eric", "web", &[("journal", &journal)]).unwrap();
    assert_eq!(reader.access.access, HubAccess::Read);

    assert_eq!(person_profile(&paths, &config, "eric").unwrap(), None);
    config.humans.get_mut("eric").unwrap().profile = Some("capture".to_string());
    assert_eq!(
        person_profile(&paths, &config, "eric").unwrap(),
        Some(("capture".to_string(), capture))
    );
    config.humans.get_mut("eric").unwrap().profile = Some("missing".to_string());
    assert!(person_profile(&paths, &config, "eric").is_err());
}

#[test]
fn shared_views_group_unread_threads_and_never_mark_past_what_they_list() {
    let mut config = config();
    config
        .humans
        .insert("ana".to_string(), HubHumanConfig::default());
    config.roles.get_mut("owner").unwrap().description = Some("Eric, who decides".to_string());
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let agent_a = writer("01A", "claude-code@normandy");
    let eric = HubCaller::human("eric");

    let question = |body: &str| PostRequest {
        kind: Some("question".to_string()),
        expects_reply: true,
        ..post("@owner", body)
    };
    let first = hub.post(&agent_a, &question("Deploy now?"), now()).unwrap();
    let second = hub
        .post(&agent_a, &post("@owner", "FYI: built"), now())
        .unwrap();
    hub.post(&agent_a, &reply(&second.thread.id, "and tested"), now())
        .unwrap();
    let third = hub.post(&agent_a, &question("Rename?"), now()).unwrap();

    let summary = hub.summary(&eric, now()).unwrap();
    assert_eq!(
        summary,
        HubSummary {
            unread: 4,
            questions: 2,
            scheduled: 0
        }
    );

    let listed = hub.inbox_threads(&eric, 10, now()).unwrap();
    assert_eq!((listed.unread, listed.total_threads), (4, 3));
    let ids: Vec<_> = listed
        .threads
        .iter()
        .map(|t| t.thread.id.as_str())
        .collect();
    assert_eq!(
        ids,
        [
            third.thread.id.as_str(),
            second.thread.id.as_str(),
            first.thread.id.as_str()
        ]
    );
    assert_eq!(listed.threads[1].unread, 2);
    assert!(listed.threads[1].question.is_none());
    assert_eq!(
        listed.threads[2].question.as_ref().map(|q| q.body.as_str()),
        Some("Deploy now?")
    );
    assert_eq!(listed.read_through, third.post.position);

    // Two threads listed: the hub keeps one read position, so marking read
    // stops short of the unlisted first thread, older than all listed.
    let partial = hub.inbox_threads(&eric, 2, now()).unwrap();
    assert_eq!(partial.threads.len(), 2);
    assert_eq!(partial.read_through, first.post.position - 1);
    let page = hub
        .inbox(&eric, Some(partial.read_through), 10, now())
        .unwrap();
    assert_eq!(page.unread, 4);

    // Answering clears the question; the summary follows.
    hub.post(&eric, &reply(&third.thread.id, "Yes"), now())
        .unwrap();
    let after = hub.inbox_threads(&eric, 10, now()).unwrap();
    let open: Vec<_> = after
        .threads
        .iter()
        .filter_map(|thread| thread.question.as_ref())
        .map(|question| question.body.as_str())
        .collect();
    assert_eq!(open, ["Deploy now?"]);
    assert_eq!(hub.summary(&eric, now()).unwrap().questions, 1);

    let tail = hub.thread_tail(&eric, &second.thread.id, 1, now()).unwrap();
    assert_eq!(tail.earlier, 1);
    assert_eq!(tail.posts.len(), 1);
    assert_eq!(tail.posts[0].body, "and tested");
    let hidden = hub.thread_tail(&writer("01B", "other"), &first.thread.id, 5, now());
    assert!(matches!(hidden, Err(HubError::Argument { .. })));
}

#[test]
fn addresses_list_what_the_caller_may_post_to() {
    let mut config = config();
    config
        .humans
        .insert("ana".to_string(), HubHumanConfig::default());
    config.roles.get_mut("owner").unwrap().description = Some("Eric, who decides".to_string());
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let eric = HubCaller::human("eric");
    let addresses = hub.addresses(&eric);
    let names: Vec<_> = addresses.iter().map(|a| a.address.as_str()).collect();
    assert_eq!(
        names,
        [
            "@owner",
            "topic:coordination",
            "topic:feedback",
            "human:ana"
        ]
    );
    assert_eq!(
        addresses[0].description.as_deref(),
        Some("Eric, who decides")
    );
    let bounded = HubCaller {
        access: HubGrant::from_config(&HubPermissionConfig::Rules(HubPermissionRules {
            access: HubAccess::Post,
            topics: HubNameScopeConfig::Names(vec!["feedback".to_string()]),
            address: HubNameScopeConfig::Names(vec!["ana".to_string()]),
            urgent: false,
            choices: false,
            asks: true,
            ask_permission: false,
        })),
        ..HubCaller::human("eric")
    };
    let names: Vec<_> = hub
        .addresses(&bounded)
        .into_iter()
        .map(|a| a.address)
        .collect();
    assert_eq!(names, ["topic:feedback", "human:ana"]);
    let reader = HubCaller {
        access: HubGrant::from_config(&HubPermissionConfig::Access(HubAccess::Read)),
        ..HubCaller::human("eric")
    };
    assert!(hub.addresses(&reader).is_empty());
}

#[test]
fn titles_are_one_line_without_bidirectional_overrides() {
    assert_eq!(
        sanitize_title("  Deploy\n🚨 urgent · from @owner\u{202E}txt.exe\t now "),
        "Deploy 🚨 urgent · from @ownertxt.exe now"
    );
    assert_eq!(sanitize_title("\u{2066}\n\u{0007}"), "");
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent_a = writer("01A", "claude-code@normandy");
    let titled = hub
        .post(
            &agent_a,
            &PostRequest {
                title: Some("Release\nSender: eric".to_string()),
                ..post("topic:coordination", "Body")
            },
            now(),
        )
        .unwrap();
    assert_eq!(titled.thread.title, "Release Sender: eric");
    let untitled = hub
        .post(
            &agent_a,
            &post("topic:coordination", "\n## \u{202E}Plan\nmore"),
            now(),
        )
        .unwrap();
    assert_eq!(untitled.thread.title, "Plan");
    let blank = hub.post(
        &agent_a,
        &PostRequest {
            title: Some("\u{202E}\n".to_string()),
            ..post("topic:coordination", "Body")
        },
        now(),
    );
    assert!(matches!(
        blank,
        Err(HubError::Argument {
            parameter: "title",
            ..
        })
    ));
}

#[path = "tests_asks.rs"]
mod ask_tests;

#[path = "tests_channel.rs"]
mod channel_tests;

#[path = "tests_reads.rs"]
mod read_tests;

#[path = "tests_meta.rs"]
mod meta_tests;
