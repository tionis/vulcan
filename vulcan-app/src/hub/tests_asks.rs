//! Asks (`docs/specs/hub-attention.md` §4) and principals (§3.1).

use super::*;

fn asker(key: &str) -> HubCaller {
    agent(
        key,
        &format!("agent-{key}@host"),
        &HubPermissionConfig::everything(),
    )
}

fn web() -> HubCaller {
    HubCaller::human_via("eric", "web")
}

fn seconds(count: i64) -> jiff::Timestamp {
    now()
        .checked_add(jiff::SignedDuration::from_secs(count))
        .unwrap()
}

fn ask_request(to: &str, kind: AskType, title: &str) -> AskRequest {
    AskRequest {
        to: Some(to.parse().unwrap()),
        kind: Some(kind),
        title: title.to_string(),
        body: format!("{title}, please."),
        ..AskRequest::default()
    }
}

fn permission(to: &str) -> AskRequest {
    AskRequest {
        scope: Some(AskScope {
            action: "git push origin main".to_string(),
            target: Some("vulcan".to_string()),
            cost: None,
        }),
        ..ask_request(to, AskType::Permission, "Push to main")
    }
}

fn choose(choice: &str) -> AnswerInput {
    AnswerInput {
        choice: Some(choice.to_string()),
        text: None,
    }
}

fn say(text: &str) -> AnswerInput {
    AnswerInput {
        choice: None,
        text: Some(text.to_string()),
    }
}

#[test]
fn an_ask_waits_for_its_addressee_and_the_first_answer_wins() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent = asker("01AGENT");
    let asked = hub.ask(&agent, &permission("human:eric"), now()).unwrap();
    assert_eq!(asked.ask.state, "pending");
    assert_eq!(asked.ask.to, "human:eric");
    assert_eq!(asked.ask.buttons, vec!["Allow", "Deny"]);
    assert!(asked.ask.mine);

    let needs = hub.asks(&web(), AskFilter::NeedsMe, now()).unwrap();
    assert_eq!(needs.asks.len(), 1);
    assert!(needs.asks[0].answerable);

    let answered = hub
        .answer_ask(&web(), &asked.ask.id, &choose("allow"), seconds(1))
        .unwrap();
    assert_eq!(answered.ask.state, "answered");
    assert_eq!(
        answered.ask.answer.as_ref().unwrap().choice.as_deref(),
        Some("Allow")
    );
    let post = answered.post.unwrap();
    assert_eq!(post.ask_answer.as_ref().unwrap().ask, asked.ask.id);

    // A second answer, in another surface, loses with what was recorded.
    let telegram = HubCaller::human_via("eric", "telegram");
    let late = hub
        .answer_ask(&telegram, &asked.ask.id, &choose("Deny"), seconds(2))
        .unwrap_err();
    assert_eq!(
        late,
        HubError::Conflict("Already answered: Allow, by you in the web app".to_string())
    );
    assert!(hub
        .asks(&web(), AskFilter::NeedsMe, seconds(2))
        .unwrap()
        .asks
        .is_empty());
}

#[test]
fn of_two_answers_racing_in_the_stream_the_first_applies() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let asked = hub
        .ask(
            &asker("01AGENT"),
            &ask_request("@owner", AskType::Decision, "Which branch")
                .tap(|r| r.choices = vec!["main".into(), "next".into()]),
            now(),
        )
        .unwrap();
    // Two devices wrote answers concurrently: both records reach the stream.
    let answer = |choice: &str, via: &str| {
        let data = asks::AskTransitionData {
            ask: asked.ask.id.clone(),
            from: "pending".to_string(),
            by: Some(HubCaller::human_via("eric", via).sender()),
            choice: Some(choice.to_string()),
            text: None,
            via: Some(via.to_string()),
            post: None,
            to: None,
            outcome: None,
            reason: None,
        };
        HubRecord::new(record::TYPE_ASK_ANSWERED, None, &data, seconds(1)).unwrap()
    };
    let first = answer("next", "telegram");
    let second = answer("main", "web");
    hub.append(&[first.clone(), second.clone()], seconds(1))
        .unwrap();
    let view = hub.ask_detail(&web(), &asked.ask.id, seconds(1)).unwrap();
    assert_eq!(view.answer.unwrap().choice.as_deref(), Some("next"));
    let connection = hub.connection(seconds(1)).unwrap();
    assert!(asks::transition_applied(&connection, &first.id).unwrap());
    assert!(!asks::transition_applied(&connection, &second.id).unwrap());
}

#[test]
fn an_answer_may_be_taken_back_for_five_seconds_and_wakes_no_one_until_then() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent = asker("01AGENT");
    let asked = hub.ask(&agent, &permission("human:eric"), now()).unwrap();
    hub.inbox(&agent, Some(asked.ask.position), 10, now())
        .unwrap();
    hub.answer_ask(&web(), &asked.ask.id, &choose("Deny"), seconds(1))
        .unwrap();

    // Inside the window the asker's inbox shows nothing.
    let inbox = hub.inbox(&agent, None, 10, seconds(2)).unwrap();
    assert!(inbox.asks.is_empty() && inbox.items.is_empty(), "{inbox:?}");
    let feed = hub
        .feed(&agent, asked.ask.position, 10, seconds(2))
        .unwrap();
    assert!(feed.events.is_empty(), "{feed:?}");

    // Only who answered takes it back (the person, on any surface).
    assert!(hub
        .retract_answer(&agent, &asked.ask.id, seconds(3))
        .is_err());
    let back = hub
        .retract_answer(&web(), &asked.ask.id, seconds(3))
        .unwrap();
    assert_eq!(back.state, "pending");
    assert!(back.answer.is_none());
    let thread = hub
        .thread(&web(), &asked.ask.thread, None, 50, seconds(3))
        .unwrap();
    let answer = thread
        .posts
        .iter()
        .find(|p| p.ask_answer.is_some())
        .unwrap();
    assert!(answer.answer_retracted);

    // A second answer settles after its window and wakes the asker.
    hub.answer_ask(&web(), &asked.ask.id, &choose("Allow"), seconds(4))
        .unwrap();
    assert!(matches!(
        hub.retract_answer(&web(), &asked.ask.id, seconds(10)),
        Err(HubError::Conflict(_))
    ));
    let inbox = hub.inbox(&agent, None, 10, seconds(10)).unwrap();
    assert_eq!(inbox.asks.len(), 1, "{inbox:?}");
    assert!(inbox.asks[0].settled);
    assert_eq!(
        inbox.asks[0].answer.as_ref().unwrap().choice.as_deref(),
        Some("Allow")
    );
    let feed = hub
        .feed(&agent, asked.ask.position, 10, seconds(10))
        .unwrap();
    assert!(feed.events.iter().any(|event| event.kind == "ask.settled"));
}

#[test]
fn a_deadline_inside_a_retract_window_waits_for_its_end() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let mut request = permission("human:eric");
    request.deadline = Some("10s".to_string());
    let asked = hub.ask(&asker("01AGENT"), &request, now()).unwrap();
    hub.answer_ask(&web(), &asked.ask.id, &choose("Allow"), seconds(8))
        .unwrap();
    hub.retract_answer(&web(), &asked.ask.id, seconds(11))
        .unwrap();
    // Past the deadline but inside the window: still pending.
    let view = hub.ask_detail(&web(), &asked.ask.id, seconds(12)).unwrap();
    assert_eq!(view.state, "pending");
    let view = hub.ask_detail(&web(), &asked.ask.id, seconds(13)).unwrap();
    assert_eq!(view.state, "expired");
    assert!(view.settled);
}

#[test]
fn withdrawing_races_answers_and_an_answered_ask_records_not_applied() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent = asker("01AGENT");
    let asked = hub.ask(&agent, &permission("human:eric"), now()).unwrap();
    let withdrawn = hub
        .withdraw_ask(&agent, &asked.ask.id, Some("done another way"), seconds(1))
        .unwrap();
    assert_eq!(withdrawn.state, "withdrawn");
    let late = hub
        .answer_ask(&web(), &asked.ask.id, &choose("Allow"), seconds(2))
        .unwrap_err();
    assert_eq!(
        late,
        HubError::Conflict("This ask was withdrawn: done another way.".to_string())
    );

    let asked = hub
        .ask(&agent, &permission("human:eric"), seconds(3))
        .unwrap();
    // Somebody else may not withdraw it.
    assert!(hub
        .withdraw_ask(&asker("01OTHER"), &asked.ask.id, None, seconds(3))
        .is_err());
    hub.answer_ask(&web(), &asked.ask.id, &choose("Allow"), seconds(4))
        .unwrap();
    let view = hub
        .withdraw_ask(&agent, &asked.ask.id, None, seconds(20))
        .unwrap();
    assert_eq!(view.state, "answered");
    assert_eq!(view.outcome.unwrap().outcome, "not_applied");
    assert!(matches!(
        hub.record_outcome(&agent, &asked.ask.id, "applied", None, seconds(21)),
        Err(HubError::Conflict(_))
    ));
}

#[test]
fn an_allow_lapses_after_fifteen_minutes_without_an_outcome() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent = asker("01AGENT");
    let asked = hub.ask(&agent, &permission("human:eric"), now()).unwrap();
    hub.answer_ask(&web(), &asked.ask.id, &choose("Allow"), now())
        .unwrap();
    let view = hub.ask_detail(&agent, &asked.ask.id, later(14)).unwrap();
    assert!(view.outcome.is_none());
    let view = hub.ask_detail(&agent, &asked.ask.id, later(15)).unwrap();
    assert_eq!(view.outcome.unwrap().outcome, "lapsed");

    let applied = hub
        .ask(&agent, &permission("human:eric"), later(20))
        .unwrap();
    hub.answer_ask(&web(), &applied.ask.id, &choose("Allow"), later(20))
        .unwrap();
    hub.record_outcome(&agent, &applied.ask.id, "applied", None, later(21))
        .unwrap();
    let view = hub.ask_detail(&agent, &applied.ask.id, later(60)).unwrap();
    assert_eq!(view.outcome.unwrap().outcome, "applied");
}

#[test]
fn who_may_answer() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent = asker("01AGENT");
    let asked = hub.ask(&agent, &permission("human:eric"), now()).unwrap();
    // Another agent does not even see the direct thread.
    assert!(hub
        .answer_ask(&asker("01OTHER"), &asked.ask.id, &choose("Allow"), now())
        .is_err());
    // Not the asker, not through the CLI.
    for (caller, needle) in [
        (agent.clone(), "never answered by its asker"),
        (HubCaller::human("eric"), "never through the CLI"),
    ] {
        match hub.answer_ask(&caller, &asked.ask.id, &choose("Allow"), now()) {
            Err(HubError::PermissionDenied(message)) => {
                assert!(message.contains(needle), "{message}");
            }
            other => panic!("{other:?}"),
        }
    }
    // A question to a grant is answered by that grant, or another grant
    // bound to the same principal.
    let peer = asker("01PEER");
    hub.post(&peer, &post("topic:coordination", "hello"), now())
        .unwrap();
    let question = hub
        .ask(
            &agent,
            &ask_request("grant:agent-01PEER@host", AskType::Question, "Which port"),
            now(),
        )
        .unwrap();
    hub.bind_principal("01NEWPEER", "01PEER", "cli@test", now())
        .unwrap();
    let successor = asker("01NEWPEER");
    let needs = hub.asks(&successor, AskFilter::NeedsMe, now()).unwrap();
    assert_eq!(needs.asks.len(), 1);
    hub.answer_ask(&successor, &question.ask.id, &say("8080"), now())
        .unwrap();
    // Self-answer through a bound grant is refused too.
    hub.bind_principal("01AGENT2", "01AGENT", "cli@test", now())
        .unwrap();
    let own = hub
        .ask(
            &agent,
            &ask_request("@owner", AskType::Question, "Why"),
            now(),
        )
        .unwrap();
    assert!(matches!(
        hub.answer_ask(&asker("01AGENT2"), &own.ask.id, &say("because"), now()),
        Err(HubError::PermissionDenied(_))
    ));
}

#[test]
fn capabilities_and_the_cap_bound_asking() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let plain = writer("01PLAIN", "plain@host");
    assert!(matches!(
        hub.ask(&plain, &permission("human:eric"), now()),
        Err(HubError::PermissionDenied(_))
    ));
    hub.ask(
        &plain,
        &ask_request("human:eric", AskType::Question, "Lunch"),
        now(),
    )
    .unwrap();
    let HubPermissionConfig::Rules(mut rules) = HubPermissionConfig::post_all() else {
        unreachable!()
    };
    rules.asks = false;
    let silent = agent(
        "01SILENT",
        "silent@host",
        &HubPermissionConfig::Rules(rules),
    );
    assert!(matches!(
        hub.ask(
            &silent,
            &ask_request("human:eric", AskType::Question, "Lunch"),
            now()
        ),
        Err(HubError::PermissionDenied(_))
    ));

    let agent = asker("01AGENT");
    for index in 0..5 {
        hub.ask(
            &agent,
            &ask_request("human:eric", AskType::Ack, &format!("Note {index}")),
            now(),
        )
        .unwrap();
    }
    match hub.ask(
        &agent,
        &ask_request("human:eric", AskType::Ack, "Note 6"),
        now(),
    ) {
        Err(HubError::PermissionDenied(message)) => assert!(message.contains("5 open asks")),
        other => panic!("{other:?}"),
    }
    // Another addressee is counted apart.
    hub.ask(
        &agent,
        &ask_request("@owner", AskType::Question, "Other"),
        now(),
    )
    .unwrap();
}

#[test]
fn ask_shapes_are_checked() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent = asker("01AGENT");
    let refused = |request: AskRequest| {
        let error = hub.ask(&agent, &request, now()).unwrap_err();
        assert!(matches!(error, HubError::Argument { .. }), "{error:?}");
    };
    refused(ask_request("@owner", AskType::Permission, "Push").tap(|r| {
        r.scope = Some(AskScope {
            action: "push".into(),
            ..AskScope::default()
        });
    }));
    refused(ask_request("human:eric", AskType::Permission, "Push"));
    refused(
        ask_request("human:eric", AskType::Decision, "Pick").tap(|r| r.choices = vec!["a".into()]),
    );
    refused(
        ask_request("human:eric", AskType::Decision, "Pick")
            .tap(|r| r.choices = vec!["Yes".into(), "No".into()]),
    );
    refused(
        ask_request("human:eric", AskType::Question, "Q").tap(|r| r.deadline = Some("40d".into())),
    );
    refused(ask_request("topic:coordination", AskType::Question, "Q"));

    let decision = hub
        .ask(
            &agent,
            &ask_request("human:eric", AskType::Decision, "Pick")
                .tap(|r| r.choices = vec!["red".into(), "blue".into()]),
            now(),
        )
        .unwrap();
    let other = hub
        .answer_ask(&web(), &decision.ask.id, &say("green"), now())
        .unwrap();
    assert_eq!(
        other.ask.answer.unwrap().text.as_deref(),
        Some("other: green")
    );
}

#[test]
fn a_permission_ask_is_redacted_for_other_readers() {
    let mut config = config();
    config.humans.insert(
        "anna".to_string(),
        HubHumanConfig {
            me: None,
            delivery: Vec::new(),
            profile: None,
        },
    );
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let agent = asker("01AGENT");
    let asked = hub
        .ask(
            &agent,
            &AskRequest {
                thread: None,
                ..permission("human:eric")
            },
            now(),
        )
        .unwrap();
    // Anna is no participant of the direct thread: it is not found.
    assert!(hub
        .ask_detail(&HubCaller::human_via("anna", "web"), &asked.ask.id, now())
        .is_err());

    // In a topic thread everyone reads, the ask is redacted for Anna.
    let topic = hub
        .post(&agent, &post("topic:coordination", "Deploy"), now())
        .unwrap();
    let in_topic = hub
        .ask(
            &agent,
            &AskRequest {
                thread: Some(topic.thread.id.clone()),
                ..permission("human:eric")
            },
            seconds(1),
        )
        .unwrap();
    let anna = HubCaller::human_via("anna", "web");
    let view = hub.ask_detail(&anna, &in_topic.ask.id, seconds(1)).unwrap();
    assert!(view.redacted);
    assert!(view.scope.is_none() && view.body.is_none());
    assert_eq!(view.title, "A permission ask to human:eric, pending");
    let page = hub
        .thread(&anna, &topic.thread.id, None, 50, seconds(1))
        .unwrap();
    let carrying = page.posts.iter().find(|p| p.id == in_topic.ask.id).unwrap();
    assert!(!carrying.body.contains("Push"));
    let eric = hub
        .ask_detail(&web(), &in_topic.ask.id, seconds(1))
        .unwrap();
    assert!(!eric.redacted);
    assert_eq!(eric.scope.unwrap().action, "git push origin main");
}

#[test]
fn forwarding_moves_the_ask_and_keeps_its_deadline() {
    let mut config = config();
    config.humans.insert(
        "anna".to_string(),
        HubHumanConfig {
            me: None,
            delivery: Vec::new(),
            profile: None,
        },
    );
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let agent = asker("01AGENT");
    let asked = hub
        .ask(
            &agent,
            &ask_request("human:eric", AskType::Question, "Where"),
            now(),
        )
        .unwrap();
    // Only the addressee forwards.
    assert!(matches!(
        hub.forward_ask(&agent, &asked.ask.id, &"human:anna".parse().unwrap(), now()),
        Err(HubError::PermissionDenied(_))
    ));
    let forwarded = hub
        .forward_ask(&web(), &asked.ask.id, &"human:anna".parse().unwrap(), now())
        .unwrap();
    assert_eq!(forwarded.ask.to, "human:anna");
    assert_eq!(forwarded.ask.forwarded_from, vec!["human:eric"]);
    assert_eq!(forwarded.ask.deadline, asked.ask.deadline);
    let anna = HubCaller::human_via("anna", "web");
    assert_eq!(
        hub.asks(&anna, AskFilter::NeedsMe, now())
            .unwrap()
            .asks
            .len(),
        1
    );
    assert!(hub
        .asks(&web(), AskFilter::NeedsMe, now())
        .unwrap()
        .asks
        .is_empty());
    hub.answer_ask(&anna, &asked.ask.id, &say("Berlin"), now())
        .unwrap();
}

#[test]
fn replies_answer_questions_and_expects_reply_posts_become_asks() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent = asker("01AGENT");
    let asked = hub
        .ask(
            &agent,
            &ask_request("human:eric", AskType::Question, "Where"),
            now(),
        )
        .unwrap();
    let answered = hub
        .post(&web(), &reply(&asked.ask.thread, "In Berlin"), seconds(1))
        .unwrap();
    assert!(answered.post.ask_answer.is_some());
    let view = hub.ask_detail(&web(), &asked.ask.id, seconds(1)).unwrap();
    assert_eq!(view.answer.unwrap().text.as_deref(), Some("In Berlin"));

    // A decision: a reply only posts.
    let decision = hub
        .ask(
            &agent,
            &ask_request("human:eric", AskType::Decision, "Pick")
                .tap(|r| r.choices = vec!["red".into(), "blue".into()]),
            seconds(2),
        )
        .unwrap();
    let posted = hub
        .post(&web(), &reply(&decision.ask.thread, "hmm"), seconds(3))
        .unwrap();
    assert!(posted.post.ask_answer.is_none());

    // Compat: an expects_reply post to a person is a question.
    let mut legacy = post("@owner", "Ship it?");
    legacy.expects_reply = true;
    let legacy = hub
        .post(&writer("01OLD", "old@host"), &legacy, seconds(4))
        .unwrap();
    let ask = legacy.post.ask.as_ref().unwrap();
    assert_eq!(ask.kind, AskType::Question);
    assert_eq!(ask.to, "@owner");
    let answered = hub
        .post(&web(), &reply(&legacy.thread.id, "Yes"), seconds(5))
        .unwrap();
    assert!(answered.post.ask_answer.is_some());
    // Legacy choice answers map onto the ask.
    let mut choices = post("@owner", "Which?");
    choices.expects_reply = true;
    choices.choices = vec!["left".into(), "right".into()];
    let chosen = hub.post(&asker("01OLD2"), &choices, seconds(6)).unwrap();
    hub.answer(
        &web(),
        &chosen.thread.id,
        &chosen.post.id,
        "right",
        seconds(7),
    )
    .unwrap();
    let view = hub.ask_detail(&web(), &chosen.post.id, seconds(7)).unwrap();
    assert_eq!(view.answer.unwrap().choice.as_deref(), Some("right"));
}

#[test]
fn asks_make_older_readers_refuse_the_stream() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    hub.post(
        &writer("01A", "a@host"),
        &post("topic:coordination", "hi"),
        now(),
    )
    .unwrap();
    let formats = |hub: &Hub| {
        hub.store()
            .read(0, 100)
            .unwrap()
            .records
            .into_iter()
            .filter(|(_, record)| record.kind == record::TYPE_HUB_FORMAT)
            .map(|(_, record)| record.data["min_reader"].as_u64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(formats(hub), vec![1]);
    hub.ask(&asker("01AGENT"), &permission("human:eric"), now())
        .unwrap();
    assert_eq!(formats(hub), vec![1, 2]);
    hub.ask(&asker("01AGENT"), &permission("human:eric"), now())
        .unwrap();
    assert_eq!(formats(hub), vec![1, 2]);
}

#[test]
fn host_transitions_are_written_once_by_two_devices() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let mut request = ask_request("human:eric", AskType::Question, "Soon");
    request.deadline = Some("1m".to_string());
    let asked = hub.ask(&asker("01AGENT"), &request, now()).unwrap();
    // A second device's hub over the same store, with its own index.
    let other = Hub::with_store(
        config(),
        hub.store_arc(),
        HubIndex::at(fixture.directory.join("other.sqlite")),
    );
    other.apply_due(later(2)).unwrap();
    hub.apply_due(later(2)).unwrap();
    let expired = hub
        .store()
        .read(0, 100)
        .unwrap()
        .records
        .into_iter()
        .filter(|(_, record)| record.kind == record::TYPE_ASK_EXPIRED)
        .count();
    // Both may write the record; it has one id, so readers apply it once.
    assert!((1..=2).contains(&expired), "{expired}");
    assert_eq!(
        hub.ask_detail(&web(), &asked.ask.id, later(2))
            .unwrap()
            .state,
        "expired"
    );
    assert_eq!(
        other
            .ask_detail(&web(), &asked.ask.id, later(2))
            .unwrap()
            .state,
        "expired"
    );
}

#[test]
fn the_migration_turns_open_questions_into_asks_once() {
    // A stream written before asks: an open question to @owner.
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let old = writer("01OLD", "old@host");
    let mut question = post("@owner", "Ship it?");
    question.expects_reply = true;
    let mut records = match hub.prepare_post(&old, &question, now()).unwrap() {
        PreparedPost::New { records, .. } => records,
        PreparedPost::Replay(_) => unreachable!(),
    };
    for record in &mut records {
        if record.kind == record::TYPE_POST_CREATED {
            record.data.as_object_mut().unwrap().remove("ask");
        }
    }
    hub.store().append(&records).unwrap();
    let post_id = records
        .iter()
        .find(|record| record.kind == record::TYPE_POST_CREATED)
        .unwrap()
        .id
        .clone();
    let other = Hub::with_store(
        config(),
        hub.store_arc(),
        HubIndex::at(fixture.directory.join("other.sqlite")),
    );
    let first = hub.ask_detail(&web(), &post_id, later(1)).unwrap();
    let second = other.ask_detail(&web(), &post_id, later(1)).unwrap();
    assert_eq!(first.state, "pending");
    assert_eq!(
        first.deadline,
        second.deadline.clone().max(first.deadline.clone())
    );
    let attached = hub
        .store()
        .read(0, 100)
        .unwrap()
        .records
        .into_iter()
        .filter(|(_, record)| record.kind == record::TYPE_ASK_ATTACHED)
        .map(|(_, record)| record.id)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(attached.len(), 1);
    // Running again adds nothing.
    hub.apply_due(later(2)).unwrap();
    other.apply_due(later(2)).unwrap();
    assert_eq!(
        hub.asks(&web(), AskFilter::NeedsMe, later(2))
            .unwrap()
            .asks
            .len(),
        1
    );
}

#[test]
fn a_channel_ask_ends_with_its_session_and_a_revoked_asker_s_asks_are_withdrawn() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let mut channel = asker("01CHAN");
    channel.session = Some("gandalf".to_string());
    let mut request = permission("human:eric");
    request.origin = Some(AskOrigin::Channel);
    let asked = hub.ask(&channel, &request, now()).unwrap();
    hub.feed(&channel, 0, 10, later(2)).unwrap();
    assert_eq!(
        hub.ask_detail(&web(), &asked.ask.id, later(4))
            .unwrap()
            .state,
        "pending"
    );
    let view = hub.ask_detail(&web(), &asked.ask.id, later(6)).unwrap();
    assert_eq!(view.state, "withdrawn");
    assert_eq!(view.reason.as_deref(), Some("session ended"));

    let agent = asker("01AGENT");
    let asked = hub
        .ask(
            &agent,
            &ask_request("human:eric", AskType::Question, "Q"),
            now(),
        )
        .unwrap();
    hub.note_grant_revoked("01AGENT", later(1)).unwrap();
    let view = hub.ask_detail(&web(), &asked.ask.id, later(1)).unwrap();
    assert_eq!(view.state, "withdrawn");
    assert_eq!(view.reason.as_deref(), Some("asker revoked"));
}

#[test]
fn a_rebound_grant_reads_its_predecessor_s_direct_threads() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let old = writer("01OLD", "old@host");
    hub.post(&old, &post("topic:coordination", "here"), now())
        .unwrap();
    let started = hub
        .post(&web(), &post("grant:old@host", "for you"), now())
        .unwrap();
    let new = writer("01NEW", "new@host");
    assert!(hub
        .thread(&new, &started.thread.id, None, 10, now())
        .is_err());
    hub.bind_principal("01NEW", "01OLD", "cli@test", now())
        .unwrap();
    assert_eq!(hub.principal("01NEW", now()).unwrap(), "grant:01OLD");
    hub.thread(&new, &started.thread.id, None, 10, now())
        .unwrap();
    let inbox = hub.inbox(&new, None, 10, now()).unwrap();
    assert_eq!(inbox.items.len(), 1);
    // Binding to a grant that is bound resolves to the root.
    hub.bind_principal("01NEWER", "01NEW", "cli@test", now())
        .unwrap();
    assert_eq!(hub.principal("01NEWER", now()).unwrap(), "grant:01OLD");
    hub.unbind_principal("01NEW", "cli@test", now()).unwrap();
    assert!(hub
        .thread(&new, &started.thread.id, None, 10, now())
        .is_err());
}

trait Tap: Sized {
    fn tap(self, change: impl FnOnce(&mut Self)) -> Self;
}

impl Tap for AskRequest {
    fn tap(mut self, change: impl FnOnce(&mut Self)) -> Self {
        change(&mut self);
        self
    }
}

#[test]
fn the_channel_relays_approval_prompts_as_permission_asks_when_it_may() {
    use crate::hub::channel::{ChannelServer, LocalChannelSource};

    let fixture = fixture(config());
    let mut caller = asker("k-claude");
    caller.session = Some("gandalf".to_string());
    let source = LocalChannelSource {
        hub: open_at(&fixture.directory, config()),
        caller,
        vault: "grimoire".to_string(),
    };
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

    let needs = fixture
        .hub
        .asks(&web(), AskFilter::NeedsMe, jiff::Timestamp::now())
        .unwrap();
    assert_eq!(needs.asks.len(), 1);
    let ask = &needs.asks[0];
    assert_eq!(ask.kind, AskType::Permission);
    assert_eq!(ask.origin, AskOrigin::Channel);
    assert_eq!(ask.scope.as_ref().unwrap().action, "Use Bash: List files");
    // A text "yes" does not answer a permission ask.
    fixture
        .hub
        .post(
            &web(),
            &reply(&ask.thread, "yes qrstu"),
            jiff::Timestamp::now(),
        )
        .unwrap();
    let answered_at = jiff::Timestamp::now()
        .checked_sub(jiff::SignedDuration::from_secs(10))
        .unwrap();
    fixture
        .hub
        .answer_ask(&web(), &ask.id, &choose("Allow"), answered_at)
        .unwrap();

    let pushed = server.poll().unwrap();
    let methods: Vec<_> = pushed
        .iter()
        .map(|message| message["method"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        methods,
        [
            "notifications/claude/channel",
            "notifications/claude/channel/permission"
        ],
        "{pushed:?}"
    );
    assert_eq!(
        pushed[1]["params"],
        serde_json::json!({"request_id": "qrstu", "behavior": "allow"})
    );
    // The shim recorded that it acted on the Allow, so it does not lapse.
    let view = fixture
        .hub
        .ask_detail(&web(), &ask.id, jiff::Timestamp::now())
        .unwrap();
    assert_eq!(view.outcome.unwrap().outcome, "applied");
}
