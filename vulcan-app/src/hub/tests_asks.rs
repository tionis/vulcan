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
    // Needs me keeps the card while its Undo lasts, then drops it.
    let needs = hub.asks(&web(), AskFilter::NeedsMe, seconds(2)).unwrap();
    assert!(needs.asks.len() == 1 && !needs.asks[0].answerable);
    assert!(hub
        .asks(&web(), AskFilter::NeedsMe, seconds(7))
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
        Err(HubError::RateLimited { message, .. }) => assert!(message.contains("at most 5")),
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
fn the_open_ask_cap_is_a_setting() {
    let mut config = config();
    config.limits.open_asks = 7;
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let agent = asker("01AGENT");
    for index in 0..7 {
        hub.ask(
            &agent,
            &ask_request("human:eric", AskType::Ack, &format!("Note {index}")),
            now(),
        )
        .unwrap();
    }
    match hub.ask(
        &agent,
        &ask_request("human:eric", AskType::Ack, "Note 8"),
        now(),
    ) {
        Err(HubError::RateLimited { message, .. }) => assert!(message.contains("at most 7")),
        other => panic!("{other:?}"),
    }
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
fn open_reading_shows_permission_asks_whole_to_every_reader() {
    let mut config = config();
    config.open_reading = true;
    config
        .humans
        .insert("anna".to_string(), HubHumanConfig::default());
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let agent = asker("01AGENT");
    let other = writer("01OTHER", "other@host");
    let anna = HubCaller::human_via("anna", "web");
    // A direct thread to Eric, which the other agent reads only openly.
    let direct = hub
        .ask(
            &agent,
            &AskRequest {
                thread: None,
                ..permission("human:eric")
            },
            now(),
        )
        .unwrap();
    hub.answer_ask(&web(), &direct.ask.id, &choose("Allow"), seconds(1))
        .unwrap();
    let view = hub.ask_detail(&other, &direct.ask.id, seconds(30)).unwrap();
    assert!(!view.redacted);
    assert_eq!(view.scope.unwrap().action, "git push origin main");
    assert_eq!(view.answer.unwrap().choice.as_deref(), Some("Allow"));
    let page = hub
        .thread(&other, &direct.ask.thread, None, 50, seconds(30))
        .unwrap();
    assert!(page.read_only);
    let carrying = page.posts.iter().find(|p| p.id == direct.ask.id).unwrap();
    assert!(carrying.body.contains("Push"));
    assert!(page.posts.iter().any(|p| p
        .ask_answer
        .as_ref()
        .is_some_and(|a| a.choice.as_deref() == Some("Allow"))));

    // In a topic thread a person who is no operator reads it whole too,
    // but only its addressee answers.
    let topic = hub
        .post(&agent, &post("topic:coordination", "Deploy"), seconds(40))
        .unwrap();
    let in_topic = hub
        .ask(
            &agent,
            &AskRequest {
                thread: Some(topic.thread.id.clone()),
                ..permission("human:eric")
            },
            seconds(41),
        )
        .unwrap();
    let view = hub
        .ask_detail(&anna, &in_topic.ask.id, seconds(42))
        .unwrap();
    assert!(!view.redacted);
    assert!(view.body.is_some());
    assert!(!view.answerable);
    assert!(hub
        .answer_ask(&anna, &in_topic.ask.id, &choose("Allow"), seconds(43))
        .is_err());
    assert!(hub
        .answer_ask(&other, &in_topic.ask.id, &choose("Allow"), seconds(43))
        .is_err());
}

#[test]
fn a_read_only_thread_refuses_subscribing_and_answering_as_read_only() {
    let mut config = config();
    config.open_reading = true;
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let agent = asker("01AGENT");
    let other = asker("01OTHER");
    hub.note_grant_name("01AGENT", "agent-01AGENT@host", now())
        .unwrap();
    // An ordinary ask from one agent to another, in their direct thread.
    let asked = hub
        .ask(
            &agent,
            &ask_request("human:eric", AskType::Question, "Which branch"),
            now(),
        )
        .unwrap();
    let thread = asked.ask.thread.clone();
    assert!(
        hub.thread(&other, &thread, None, 10, now())
            .unwrap()
            .read_only
    );
    let read_only = |error: HubError| {
        assert!(
            matches!(error, HubError::PermissionDenied(ref message) if message.contains("read-only")),
            "{error:?}"
        );
    };
    read_only(
        hub.subscribe(
            &other,
            &subscribe(|r| r.threads = vec![thread.clone()]),
            now(),
        )
        .unwrap_err(),
    );
    read_only(
        hub.answer_ask(
            &other,
            &asked.ask.id,
            &AnswerInput {
                choice: None,
                text: Some("main".to_string()),
            },
            seconds(1),
        )
        .unwrap_err(),
    );
    read_only(
        hub.withdraw_ask(&other, &asked.ask.id, None, seconds(1))
            .unwrap_err(),
    );
    read_only(
        hub.record_outcome(&other, &asked.ask.id, "applied", None, seconds(1))
            .unwrap_err(),
    );
    // A thread nobody may read stays missing.
    let missing = hub
        .subscribe(
            &other,
            &subscribe(|r| r.threads = vec!["01NOPE".to_string()]),
            now(),
        )
        .unwrap_err();
    assert!(matches!(missing, HubError::Argument { .. }), "{missing:?}");
    // The addressee still answers.
    hub.answer_ask(
        &web(),
        &asked.ask.id,
        &AnswerInput {
            choice: None,
            text: Some("main".to_string()),
        },
        seconds(2),
    )
    .unwrap();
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
    hub.apply_due(later(4)).unwrap();
    assert_eq!(
        hub.ask_detail(&web(), &asked.ask.id, later(4))
            .unwrap()
            .state,
        "pending"
    );
    // Hub calls never end a session; the hosting daemon's timer does.
    assert_eq!(
        hub.ask_detail(&web(), &asked.ask.id, later(6))
            .unwrap()
            .state,
        "pending"
    );
    hub.apply_due(later(6)).unwrap();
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

/// The lease is a stream record: a second index over the same store (or a
/// rebuilt one) knows the shim is alive and withdraws nothing.
#[test]
fn a_channel_lease_survives_a_second_index_and_a_rebuild() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let mut channel = asker("01CHAN");
    channel.session = Some("gandalf".to_string());
    let mut request = permission("human:eric");
    request.origin = Some(AskOrigin::Channel);
    let asked = hub.ask(&channel, &request, now()).unwrap();
    // The shim polls every minute for ten minutes.
    for minute in 1..=10 {
        hub.feed(&channel, 0, 10, later(minute)).unwrap();
    }
    let leases = hub
        .store()
        .read(0, 200)
        .unwrap()
        .records
        .into_iter()
        .filter(|(_, record)| record.kind == record::TYPE_ASK_LEASE)
        .count();
    assert!((5..=10).contains(&leases), "{leases}");
    let other = Hub::with_store(
        config(),
        hub.store_arc(),
        HubIndex::at(fixture.directory.join("other.sqlite")),
    );
    other.apply_due(later(11)).unwrap();
    assert_eq!(
        other
            .ask_detail(&web(), &asked.ask.id, later(11))
            .unwrap()
            .state,
        "pending"
    );
    // The same after this device's index is rebuilt.
    let rebuilt = Hub::with_store(
        config(),
        hub.store_arc(),
        HubIndex::at(fixture.directory.join("rebuilt.sqlite")),
    );
    rebuilt.apply_due(later(12)).unwrap();
    assert_eq!(
        rebuilt
            .ask_detail(&web(), &asked.ask.id, later(12))
            .unwrap()
            .state,
        "pending"
    );
    // An idle shim without pending asks writes no leases.
    let idle = {
        let mut idle = asker("01IDLE");
        idle.session = Some("frodo".to_string());
        idle
    };
    let before = hub.store().bounds().unwrap().next;
    hub.feed(&idle, 0, 10, later(12)).unwrap();
    hub.feed(&idle, 0, 10, later(14)).unwrap();
    assert_eq!(hub.store().bounds().unwrap().next, before);
}

/// An expiry written while the ask was answered does not apply; once the
/// answer is taken back, the next expiry has another id and does.
#[test]
fn an_expiry_behind_a_retracted_answer_is_written_again() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let mut request = ask_request("human:eric", AskType::Question, "Soon");
    request.deadline = Some("1m".to_string());
    let asked = hub.ask(&asker("01AGENT"), &request, now()).unwrap();
    let answer = hub
        .answer_ask(&web(), &asked.ask.id, &say("in a bit"), seconds(58))
        .unwrap();
    assert_eq!(answer.ask.state, "answered");
    // Another device's expiry, written as the deadline passed, lands
    // behind the answer and does not apply.
    let data = asks::AskTransitionData {
        ask: asked.ask.id.clone(),
        from: "pending".to_string(),
        by: None,
        choice: None,
        text: None,
        via: None,
        post: None,
        to: None,
        outcome: None,
        reason: None,
    };
    let mut early = HubRecord::new(record::TYPE_ASK_EXPIRED, None, &data, seconds(60)).unwrap();
    early.id = format!("{}.expired.{}", asked.ask.id, asked.ask.state_position);
    hub.append(&[early], seconds(60)).unwrap();
    hub.retract_answer(&web(), &asked.ask.id, seconds(61))
        .unwrap();
    let view = hub.ask_detail(&web(), &asked.ask.id, seconds(64)).unwrap();
    assert_eq!(view.state, "expired");
    let expiries = |hub: &Hub| {
        hub.store()
            .read(0, 200)
            .unwrap()
            .records
            .into_iter()
            .filter(|(_, record)| record.kind == record::TYPE_ASK_EXPIRED)
            .count()
    };
    let written = expiries(hub);
    hub.ask_detail(&web(), &asked.ask.id, later(5)).unwrap();
    hub.ask_detail(&web(), &asked.ask.id, later(6)).unwrap();
    assert_eq!(expiries(hub), written, "the stream grows on every call");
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

/// A channel shim of grant `k-claude`, session `gandalf`, on the
/// fixture's hub, with its clock in the test's hand.
fn channel_shim(
    fixture: &Fixture,
) -> (
    crate::hub::channel::ChannelServer<crate::hub::channel::LocalChannelSource>,
    std::sync::Arc<std::sync::Mutex<jiff::Timestamp>>,
) {
    use crate::hub::channel::{ChannelServer, LocalChannelSource};

    let mut caller = asker("k-claude");
    caller.session = Some("gandalf".to_string());
    let clock = std::sync::Arc::new(std::sync::Mutex::new(now()));
    let mut source = LocalChannelSource::new(
        open_at(&fixture.directory, config()),
        caller,
        "grimoire".to_string(),
    );
    source.clock = Some(clock.clone());
    let mut server = ChannelServer::with_permission_relay(source, "eric");
    server.handle(&serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}));
    server.handle(&serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    assert!(server.poll().unwrap().is_empty());
    (server, clock)
}

fn permission_request(
    server: &mut crate::hub::channel::ChannelServer<crate::hub::channel::LocalChannelSource>,
    id: &str,
) {
    server.handle(&serde_json::json!({
        "jsonrpc": "2.0",
        "method": "notifications/claude/channel/permission_request",
        "params": {"request_id": id, "tool_name": "Bash",
            "description": "List files", "input_preview": "ls -la"},
    }));
}

fn methods(pushed: &[serde_json::Value]) -> Vec<String> {
    pushed
        .iter()
        .map(|message| message["method"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn the_channel_relays_approval_prompts_as_permission_asks_when_it_may() {
    let fixture = fixture(config());
    let (mut server, clock) = channel_shim(&fixture);
    permission_request(&mut server, "qrstu");
    assert!(server.take_problems().is_empty());

    let needs = fixture.hub.asks(&web(), AskFilter::NeedsMe, now()).unwrap();
    assert_eq!(needs.asks.len(), 1);
    let ask = &needs.asks[0];
    assert_eq!(ask.kind, AskType::Permission);
    assert_eq!(ask.origin, AskOrigin::Channel);
    assert_eq!(ask.scope.as_ref().unwrap().action, "Use Bash: List files");
    // A text "yes" does not answer a permission ask.
    fixture
        .hub
        .post(&web(), &reply(&ask.thread, "yes qrstu"), seconds(1))
        .unwrap();
    fixture
        .hub
        .answer_ask(&web(), &ask.id, &choose("Allow"), seconds(2))
        .unwrap();

    // Inside the retract window nothing reaches Claude Code.
    *clock.lock().unwrap() = seconds(4);
    let pushed = server.poll().unwrap();
    assert_eq!(
        methods(&pushed),
        ["notifications/claude/channel"],
        "{pushed:?}"
    );

    *clock.lock().unwrap() = seconds(10);
    let pushed = server.poll().unwrap();
    assert_eq!(
        methods(&pushed),
        ["notifications/claude/channel/permission"],
        "{pushed:?}"
    );
    assert_eq!(
        pushed[0]["params"],
        serde_json::json!({"request_id": "qrstu", "behavior": "allow"})
    );
    // The shim recorded that it acted on the Allow, so it does not lapse.
    let view = fixture
        .hub
        .ask_detail(&web(), &ask.id, seconds(11))
        .unwrap();
    assert_eq!(view.outcome.unwrap().outcome, "applied");
}

/// An Allow tapped while the laptop slept has lapsed when the shim polls
/// again: Claude Code is not told to go ahead.
#[test]
fn the_channel_never_relays_a_lapsed_allow() {
    let fixture = fixture(config());
    let (mut server, clock) = channel_shim(&fixture);
    permission_request(&mut server, "abcde");
    let ask = fixture
        .hub
        .asks(&web(), AskFilter::NeedsMe, now())
        .unwrap()
        .asks[0]
        .clone();
    fixture
        .hub
        .answer_ask(&web(), &ask.id, &choose("Allow"), seconds(1))
        .unwrap();
    *clock.lock().unwrap() = later(20);
    let pushed = server.poll().unwrap();
    assert!(
        !pushed
            .iter()
            .any(|message| message["params"]["behavior"] == "allow"),
        "{pushed:?}"
    );
    let problems = server.take_problems();
    assert!(
        problems.iter().any(|problem| problem.contains("lapsed")),
        "{problems:?}"
    );
    let view = fixture.hub.ask_detail(&web(), &ask.id, later(20)).unwrap();
    assert_eq!(view.outcome.unwrap().outcome, "lapsed");
}

/// The cap on open asks is not a missing capability: the sixth prompt is
/// reported, never sent as a `yes <id>` text the approver could answer.
#[test]
fn the_channel_reports_the_cap_instead_of_falling_back_to_text() {
    let fixture = fixture(config());
    let (mut server, _clock) = channel_shim(&fixture);
    for id in ["aaaaa", "bbbbb", "ccccc", "ddddd", "eeeee", "fffff"] {
        permission_request(&mut server, id);
    }
    let problems = server.take_problems();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("at most 5"), "{problems:?}");
    let thread = fixture.hub.asks(&web(), AskFilter::NeedsMe, now()).unwrap();
    assert_eq!(thread.asks.len(), 5);
    let inbox = fixture.hub.inbox(&web(), None, 50, now()).unwrap();
    assert!(
        !inbox
            .items
            .iter()
            .any(|item| item.post.body.contains("yes fffff")),
        "{inbox:?}"
    );
}

/// Undo protects against the asker too (§4.1 rule 3): inside the window
/// the answer and its post are the answerer's alone, the asker may not act
/// on it, and a retract leaves no outcome behind.
#[test]
fn inside_the_retract_window_only_who_answered_sees_the_answer() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent = asker("01AGENT");
    let asked = hub.ask(&agent, &permission("human:eric"), now()).unwrap();
    let id = asked.ask.id.clone();
    hub.answer_ask(&web(), &id, &choose("Allow"), seconds(1))
        .unwrap();

    let view = hub.ask_detail(&agent, &id, seconds(2)).unwrap();
    assert_eq!(view.state, "pending");
    assert!(view.answer.is_none() && !view.settled);
    let mine = hub.asks(&agent, AskFilter::Mine, seconds(2)).unwrap();
    assert_eq!(mine.asks[0].state, "pending");
    assert!(mine.asks[0].answer.is_none());
    let thread = hub
        .thread(&agent, &asked.ask.thread, None, 50, seconds(2))
        .unwrap();
    assert!(
        thread.posts.iter().all(|post| post.ask_answer.is_none()),
        "{thread:?}"
    );
    let inbox = hub.inbox(&agent, None, 50, seconds(2)).unwrap();
    assert!(inbox
        .items
        .iter()
        .all(|item| item.post.ask_answer.is_none()));
    let feed = hub.feed(&agent, 0, 50, seconds(2)).unwrap();
    assert!(!feed
        .events
        .iter()
        .any(|event| event.data["ask_answer"].is_object() || event.kind == "ask.settled"));
    // Who answered sees it, on any surface, with the Undo still open.
    let theirs = hub
        .ask_detail(&HubCaller::human_via("eric", "telegram"), &id, seconds(2))
        .unwrap();
    assert_eq!(theirs.state, "answered");
    let thread = hub
        .thread(&web(), &asked.ask.thread, None, 50, seconds(2))
        .unwrap();
    assert!(thread.posts.iter().any(|post| post.ask_answer.is_some()));
    let needs = hub.asks(&web(), AskFilter::NeedsMe, seconds(2)).unwrap();
    assert_eq!(needs.asks.len(), 1, "the card keeps its Undo");
    assert_eq!(needs.asks[0].state, "answered");

    // The asker may not act on it yet, nor withdraw.
    assert!(matches!(
        hub.record_outcome(&agent, &id, "applied", None, seconds(2)),
        Err(HubError::Conflict(_))
    ));
    assert!(matches!(
        hub.withdraw_ask(&agent, &id, None, seconds(2)),
        Err(HubError::Conflict(_))
    ));
    // Nor may a record written behind the hub's back.
    let mut data = asks::AskTransitionData {
        ask: id.clone(),
        from: "answered".to_string(),
        by: Some(agent.sender()),
        choice: None,
        text: None,
        via: None,
        post: None,
        to: None,
        outcome: Some("applied".to_string()),
        reason: None,
    };
    let early = HubRecord::new(record::TYPE_ASK_OUTCOME, None, &data, seconds(2)).unwrap();
    hub.append(std::slice::from_ref(&early), seconds(2))
        .unwrap();
    hub.retract_answer(&web(), &id, seconds(3)).unwrap();
    hub.answer_ask(&web(), &id, &choose("Deny"), seconds(4))
        .unwrap();
    let view = hub.ask_detail(&agent, &id, seconds(20)).unwrap();
    assert_eq!(view.answer.unwrap().choice.as_deref(), Some("Deny"));
    assert!(view.outcome.is_none(), "{:?}", view.outcome);
    data.outcome = Some("not_applied".to_string());
    let late = HubRecord::new(record::TYPE_ASK_OUTCOME, None, &data, seconds(20)).unwrap();
    hub.append(&[late], seconds(20)).unwrap();
    let view = hub.ask_detail(&agent, &id, seconds(21)).unwrap();
    assert_eq!(view.outcome.unwrap().outcome, "not_applied");
}

/// Records no hub writes do not move an ask (§4.1; the store stays the
/// trust boundary).
#[test]
fn the_fold_refuses_transitions_no_hub_writes() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent = asker("01AGENT");
    let asked = hub.ask(&agent, &permission("human:eric"), now()).unwrap();
    let id = asked.ask.id.clone();
    let transition = |kind: &str, from: &str, by: Option<Sender>, time: jiff::Timestamp| {
        let data = asks::AskTransitionData {
            ask: id.clone(),
            from: from.to_string(),
            by,
            choice: Some("Allow".to_string()),
            text: None,
            via: Some("web".to_string()),
            post: None,
            to: Some("human:bob".to_string()),
            outcome: Some("lapsed".to_string()),
            reason: Some("session ended".to_string()),
        };
        HubRecord::new(kind, None, &data, time).unwrap()
    };
    let refused = [
        // The asker approves its own permission ask.
        transition(
            record::TYPE_ASK_ANSWERED,
            "pending",
            Some(agent.sender()),
            seconds(1),
        ),
        // Another agent, or eric through the CLI.
        transition(
            record::TYPE_ASK_ANSWERED,
            "pending",
            Some(asker("01OTHER").sender()),
            seconds(1),
        ),
        transition(
            record::TYPE_ASK_ANSWERED,
            "pending",
            Some(HubCaller::human("eric").sender()),
            seconds(1),
        ),
        // Expired a week early; withdrawn as an ended session it is not.
        transition(record::TYPE_ASK_EXPIRED, "pending", None, seconds(1)),
        transition(record::TYPE_ASK_WITHDRAWN, "pending", None, seconds(1)),
        // Withdrawn by someone else; forwarded by the asker or the CLI.
        transition(
            record::TYPE_ASK_WITHDRAWN,
            "pending",
            Some(asker("01OTHER").sender()),
            seconds(1),
        ),
        transition(
            record::TYPE_ASK_FORWARDED,
            "pending",
            Some(agent.sender()),
            seconds(1),
        ),
        transition(
            record::TYPE_ASK_FORWARDED,
            "pending",
            Some(HubCaller::human("eric").sender()),
            seconds(1),
        ),
    ];
    hub.append(&refused, seconds(1)).unwrap();
    let view = hub.ask_detail(&web(), &id, seconds(2)).unwrap();
    assert_eq!(view.state, "pending");
    assert_eq!(view.to, "human:eric");

    hub.answer_ask(&web(), &id, &choose("Allow"), seconds(2))
        .unwrap();
    // A lapse before 15 minutes, and an outcome by someone but the asker.
    let refused = [
        transition(record::TYPE_ASK_OUTCOME, "answered", None, later(5)),
        {
            let mut record = transition(
                record::TYPE_ASK_OUTCOME,
                "answered",
                Some(asker("01OTHER").sender()),
                later(5),
            );
            record.data["outcome"] = serde_json::json!("applied");
            record
        },
    ];
    hub.append(&refused, later(5)).unwrap();
    let view = hub.ask_detail(&agent, &id, later(5)).unwrap();
    assert!(view.outcome.is_none(), "{:?}", view.outcome);
}

#[test]
fn forwarding_keeps_the_cap_and_never_goes_back() {
    let mut config = config();
    config
        .humans
        .insert("anna".to_string(), HubHumanConfig::default());
    config
        .humans
        .insert("bob".to_string(), HubHumanConfig::default());
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let agent = asker("01AGENT");
    let eric = web();
    let anna = HubCaller::human_via("anna", "web");
    for index in 0..5 {
        hub.ask(
            &agent,
            &ask_request("human:eric", AskType::Question, &format!("E{index}")),
            now(),
        )
        .unwrap();
    }
    let to_anna = hub
        .ask(
            &agent,
            &ask_request("human:anna", AskType::Question, "A"),
            now(),
        )
        .unwrap();
    // Eric has five from this asker: a sixth may not arrive by forward.
    assert!(matches!(
        hub.forward_ask(
            &anna,
            &to_anna.ask.id,
            &"human:eric".parse().unwrap(),
            now()
        ),
        Err(HubError::RateLimited { .. })
    ));
    // Anna -> bob -> anna is refused: an ask is never forwarded back.
    hub.forward_ask(&anna, &to_anna.ask.id, &"human:bob".parse().unwrap(), now())
        .unwrap();
    let bob = HubCaller::human_via("bob", "web");
    assert!(matches!(
        hub.forward_ask(&bob, &to_anna.ask.id, &"human:anna".parse().unwrap(), now()),
        Err(HubError::Argument { .. })
    ));
    // Nor by a record behind the hub's back.
    let data = asks::AskTransitionData {
        ask: to_anna.ask.id.clone(),
        from: "pending".to_string(),
        by: Some(bob.sender()),
        choice: None,
        text: None,
        via: None,
        post: None,
        to: Some("human:anna".to_string()),
        outcome: None,
        reason: None,
    };
    let back = HubRecord::new(record::TYPE_ASK_FORWARDED, None, &data, seconds(1)).unwrap();
    hub.append(&[back], seconds(1)).unwrap();
    let view = hub.ask_detail(&bob, &to_anna.ask.id, seconds(1)).unwrap();
    assert_eq!(view.to, "human:bob");
    assert_eq!(view.forwarded_from, ["human:anna"]);
    let _ = eric;
}

/// A permission ask is forwarded and taken back like it is answered: by
/// its person through an approving surface (web, Telegram, Home Assistant), never the CLI.
#[test]
fn the_cli_neither_forwards_nor_takes_back_a_permission_ask() {
    let mut config = config();
    config
        .humans
        .insert("bob".to_string(), HubHumanConfig::default());
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let agent = asker("01AGENT");
    let asked = hub.ask(&agent, &permission("human:eric"), now()).unwrap();
    let cli = HubCaller::human("eric");
    assert!(matches!(
        hub.forward_ask(&cli, &asked.ask.id, &"human:bob".parse().unwrap(), now()),
        Err(HubError::PermissionDenied(_))
    ));
    hub.answer_ask(&web(), &asked.ask.id, &choose("Deny"), seconds(1))
        .unwrap();
    assert!(matches!(
        hub.retract_answer(&cli, &asked.ask.id, seconds(2)),
        Err(HubError::PermissionDenied(_))
    ));
    hub.retract_answer(
        &HubCaller::human_via("eric", "telegram"),
        &asked.ask.id,
        seconds(2),
    )
    .unwrap();
    // Forwarded in the web app, the post names no title.
    let forwarded = hub
        .forward_ask(
            &web(),
            &asked.ask.id,
            &"human:bob".parse().unwrap(),
            seconds(3),
        )
        .unwrap();
    assert_eq!(
        forwarded.post.unwrap().body,
        "Forwarded a permission ask to human:bob"
    );
    // Eric, who forwarded it, still reads it whole.
    let view = hub.ask_detail(&web(), &asked.ask.id, seconds(3)).unwrap();
    assert!(!view.redacted);
}

/// Notification channels answer as their surface (`docs/design/notifications.md`
/// §5.1): a Home Assistant press may answer a permission ask, a mail never
/// (it carries only Open), and other asks take either.
#[test]
fn home_assistant_answers_permission_asks_and_email_never_does() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent = asker("01AGENT");
    let email = HubCaller::human_via("eric", "email");
    let phone = HubCaller::human_via("eric", "home_assistant");
    let asked = hub.ask(&agent, &permission("human:eric"), now()).unwrap();
    let refused = hub
        .answer_ask(&email, &asked.ask.id, &choose("Deny"), seconds(1))
        .unwrap_err();
    assert!(
        matches!(&refused, HubError::PermissionDenied(message) if message.contains("Home Assistant")),
        "{refused:?}"
    );
    let answered = hub
        .answer_ask(&phone, &asked.ask.id, &choose("Deny"), seconds(1))
        .unwrap();
    assert_eq!(
        answered.ask.answer.as_ref().unwrap().via.as_deref(),
        Some("home_assistant")
    );
    let question = hub
        .ask(
            &agent,
            &ask_request("human:eric", AskType::Question, "Which?"),
            now(),
        )
        .unwrap();
    let answered = hub
        .answer_ask(&email, &question.ask.id, &say("The first"), seconds(2))
        .unwrap();
    assert_eq!(
        answered.ask.answer.as_ref().unwrap().via.as_deref(),
        Some("email")
    );
}

/// A redacted view drops reasons, which may name what was asked.
#[test]
fn a_redacted_permission_ask_keeps_its_reasons() {
    let mut config = config();
    config
        .humans
        .insert("anna".to_string(), HubHumanConfig::default());
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let agent = asker("01AGENT");
    let mut request = permission("human:eric");
    request.to = None;
    request.thread = Some(
        hub.post(&agent, &post("topic:coordination", "Pushing"), now())
            .unwrap()
            .thread
            .id,
    );
    request.to = Some("human:eric".parse().unwrap());
    let asked = hub.ask(&agent, &request, now()).unwrap();
    hub.answer_ask(&web(), &asked.ask.id, &choose("Allow"), seconds(1))
        .unwrap();
    hub.withdraw_ask(
        &agent,
        &asked.ask.id,
        Some("answered in the terminal: Deny for git push origin main"),
        seconds(10),
    )
    .unwrap();
    let anna = HubCaller::human_via("anna", "web");
    let view = hub.ask_detail(&anna, &asked.ask.id, seconds(11)).unwrap();
    assert!(view.redacted);
    let outcome = view.outcome.unwrap();
    assert_eq!(outcome.outcome, "not_applied");
    assert!(outcome.reason.is_none() && view.reason.is_none());
    let own = hub.ask_detail(&web(), &asked.ask.id, seconds(11)).unwrap();
    assert!(own.outcome.unwrap().reason.is_some());
}

/// On a shared grant, only the session that asked hears its channel ask
/// settle.
#[test]
fn a_channel_ask_settles_for_its_own_session() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let mut gandalf = asker("01SHARED");
    gandalf.session = Some("gandalf".to_string());
    let mut frodo = asker("01SHARED");
    frodo.session = Some("frodo".to_string());
    let mut request = ask_request("human:eric", AskType::Question, "Which way");
    request.origin = Some(AskOrigin::Channel);
    let asked = hub.ask(&gandalf, &request, now()).unwrap();
    assert_eq!(asked.ask.origin, AskOrigin::Channel);
    hub.answer_ask(&web(), &asked.ask.id, &say("left"), seconds(1))
        .unwrap();
    let settled = |caller: &HubCaller| {
        hub.feed(caller, 0, 50, seconds(10))
            .unwrap()
            .events
            .iter()
            .filter(|event| event.kind == "ask.settled")
            .count()
    };
    assert_eq!(settled(&gandalf), 1);
    assert_eq!(settled(&frodo), 0);
    // Origins other than the channel follow from the caller.
    let mut claimed = ask_request("human:eric", AskType::Question, "Web?");
    claimed.origin = Some(AskOrigin::Web);
    let asked = hub.ask(&gandalf, &claimed, seconds(11)).unwrap();
    assert_eq!(asked.ask.origin, AskOrigin::Mcp);
}

/// A person's own `expects_reply` post in a thread started for them would
/// be an ask to themselves; the migration leaves it, and old posts.
#[test]
fn the_migration_skips_a_person_s_own_questions_and_old_ones() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let agent = writer("01OLD", "old@host");
    let started = hub
        .post(&agent, &post("human:eric", "Hello"), now())
        .unwrap();
    let mut own = reply(&started.thread.id, "Shall I?");
    own.expects_reply = true;
    let mut old = post("@owner", "Ancient question?");
    old.expects_reply = true;
    let mut written = Vec::new();
    for (caller, request, at) in [
        (HubCaller::human_via("eric", "web"), own, now()),
        (
            agent.clone(),
            old,
            now()
                .checked_sub(jiff::SignedDuration::from_hours(40 * 24))
                .unwrap(),
        ),
    ] {
        let PreparedPost::New { mut records, .. } =
            hub.prepare_post(&caller, &request, at).unwrap()
        else {
            unreachable!()
        };
        for record in &mut records {
            record.data.as_object_mut().unwrap().remove("ask");
        }
        written.extend(records);
    }
    hub.store().append(&written).unwrap();
    hub.apply_due(later(1)).unwrap();
    let attached = hub
        .store()
        .read(0, 200)
        .unwrap()
        .records
        .into_iter()
        .filter(|(_, record)| record.kind == record::TYPE_ASK_ATTACHED)
        .count();
    assert_eq!(attached, 0);
}

/// Every read that returns posts or asks, as JSON, for `caller` at `at`.
/// A new read must be added here: the test below fails until it is.
fn every_read(
    hub: &Hub,
    caller: &HubCaller,
    thread: &str,
    post: &str,
    ask: &str,
    at: jiff::Timestamp,
) -> Vec<(&'static str, serde_json::Value)> {
    let json = |value: Result<serde_json::Value, serde_json::Error>| value.unwrap();
    vec![
        (
            "thread",
            json(serde_json::to_value(
                hub.thread(caller, thread, None, 50, at).unwrap(),
            )),
        ),
        (
            "post_thread",
            json(serde_json::to_value(
                hub.post_thread(caller, post, at).unwrap(),
            )),
        ),
        (
            "thread_tail",
            json(serde_json::to_value(
                hub.thread_tail(caller, thread, 50, at).unwrap(),
            )),
        ),
        (
            "inbox",
            json(serde_json::to_value(
                hub.inbox(caller, None, 50, at).unwrap(),
            )),
        ),
        (
            "inbox_threads",
            json(serde_json::to_value(
                hub.inbox_threads(caller, 50, at).unwrap(),
            )),
        ),
        (
            "feed",
            json(serde_json::to_value(hub.feed(caller, 0, 50, at).unwrap())),
        ),
        (
            "asks",
            json(serde_json::to_value(
                hub.asks(caller, AskFilter::Mine, at).unwrap(),
            )),
        ),
        (
            "ask_detail",
            json(serde_json::to_value(
                hub.ask_detail(caller, ask, at).unwrap(),
            )),
        ),
        (
            "scheduled_posts",
            json(serde_json::to_value(
                hub.scheduled_posts(caller, at).unwrap(),
            )),
        ),
    ]
}

/// The Hub's public reads, found in its source by the type they return.
#[test]
fn every_read_of_posts_and_asks_is_covered_by_the_presentation_test() {
    const READ_TYPES: &[&str] = &[
        "ThreadPage",
        "ThreadTail",
        "InboxPage",
        "InboxThreads",
        "FeedPage",
        "AskList",
        "AskView",
        "ScheduledList",
    ];
    // Writes that return the caller's own post or ask, presented there.
    const OWN_RESULTS: &[&str] = &[
        "answer_ask",
        "retract_answer",
        "withdraw_ask",
        "record_outcome",
        "forward_ask",
    ];
    const COVERED: &[&str] = &[
        "thread",
        "post_thread",
        "thread_tail",
        "inbox",
        "inbox_threads",
        "feed",
        "asks",
        "ask_detail",
        "scheduled_posts",
    ];
    let sources = [
        include_str!("mod.rs"),
        include_str!("views.rs"),
        include_str!("feed.rs"),
        include_str!("asks.rs"),
        include_str!("scheduled.rs"),
        include_str!("subscriptions.rs"),
        include_str!("webhooks.rs"),
        include_str!("reminders.rs"),
    ];
    let mut found = Vec::new();
    for source in sources {
        for chunk in source.split("    pub fn ").skip(1) {
            let name: String = chunk
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            let signature = &chunk[..chunk.find('{').unwrap_or(chunk.len())];
            let returns = signature
                .split("-> Result<")
                .nth(1)
                .map(|rest| rest.split([',', '>']).next().unwrap_or("").trim());
            if returns.is_some_and(|ty| READ_TYPES.contains(&ty)) {
                found.push(name);
            }
        }
    }
    for name in &found {
        assert!(
            COVERED.contains(&name.as_str()) || OWN_RESULTS.contains(&name.as_str()),
            "`Hub::{name}` reads posts or asks: add it to `every_read` and COVERED"
        );
    }
    for name in COVERED {
        assert!(found.iter().any(|found| found == name), "{name} not found");
    }
}

/// No read gives the asker an answer inside its retract window, or a
/// topic reader a permission ask's body, scope or answer.
#[test]
fn no_read_shows_what_presentation_hides() {
    let mut config = config();
    config
        .humans
        .insert("anna".to_string(), HubHumanConfig::default());
    let fixture = fixture(config);
    let hub = &fixture.hub;
    let agent = asker("01AGENT");
    let thread = hub
        .post(&agent, &post("topic:coordination", "Pushing"), now())
        .unwrap()
        .thread
        .id;
    let mut request = permission("human:eric");
    request.thread = Some(thread.clone());
    let asked = hub.ask(&agent, &request, now()).unwrap();
    let answered = hub
        .answer_ask(&web(), &asked.ask.id, &choose("Allow"), seconds(1))
        .unwrap();
    let answer_post = answered.post.unwrap().id;

    for (read, value) in every_read(
        hub,
        &agent,
        &thread,
        &answer_post,
        &asked.ask.id,
        seconds(2),
    ) {
        let text = value.to_string();
        assert!(
            !text.contains("Answered") && !text.contains("\"choice\":\"Allow\""),
            "{read} shows the asker an answer inside its window: {text}"
        );
    }
    let anna = HubCaller::human_via("anna", "web");
    for (read, value) in every_read(
        hub,
        &anna,
        &thread,
        &answer_post,
        &asked.ask.id,
        seconds(20),
    ) {
        let text = value.to_string();
        for secret in [
            "git push origin main",
            "Push to main",
            "\"choice\":\"Allow\"",
        ] {
            assert!(
                !text.contains(secret),
                "{read} shows a topic reader `{secret}`: {text}"
            );
        }
    }
}

/// A session's withdrawal that a racing lease renewal kept from applying
/// is not written again on every tick; once the renewal runs out too, the
/// next has an id of its own and applies.
#[test]
fn a_withdrawal_behind_a_racing_lease_is_not_repeated() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let mut channel = asker("01CHAN");
    channel.session = Some("gandalf".to_string());
    let mut request = permission("human:eric");
    request.origin = Some(AskOrigin::Channel);
    let asked = hub.ask(&channel, &request, now()).unwrap();
    hub.feed(&channel, 0, 10, later(1)).unwrap();
    // The daemon decides at minute 4 that the session ended; the shim's
    // renewal reaches the stream first.
    let due = {
        let connection = hub.connection(later(4)).unwrap();
        Hub::due_ask_records(&connection, later(4), true, &[]).unwrap()
    };
    assert_eq!(due.len(), 1);
    hub.feed(&channel, 0, 10, later(4)).unwrap();
    hub.append(&due, later(4)).unwrap();
    let state = |at| hub.ask_detail(&web(), &asked.ask.id, at).unwrap().state;
    assert_eq!(state(later(4)), "pending");
    let withdrawals = || {
        hub.store()
            .read(0, 200)
            .unwrap()
            .records
            .into_iter()
            .filter(|(_, record)| record.kind == record::TYPE_ASK_WITHDRAWN)
            .count()
    };
    for minute in 4..7 {
        hub.apply_due(later(minute)).unwrap();
    }
    assert_eq!(withdrawals(), 1, "the skipped withdrawal is written again");
    hub.apply_due(later(7)).unwrap();
    assert_eq!(state(later(7)), "withdrawn");
    hub.apply_due(later(8)).unwrap();
    assert_eq!(withdrawals(), 2);
}

#[test]
fn a_channel_ask_waits_an_hour_at_most() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let mut channel = asker("01CHAN");
    channel.session = Some("gandalf".to_string());
    let mut request = ask_request("human:eric", AskType::Question, "Which way");
    request.origin = Some(AskOrigin::Channel);
    request.deadline = Some("30d".to_string());
    let asked = hub.ask(&channel, &request, now()).unwrap();
    assert_eq!(
        asked.ask.deadline,
        format_time(
            now()
                .checked_add(jiff::SignedDuration::from_hours(1))
                .unwrap()
        )
    );
    request.origin = None;
    let asked = hub.ask(&channel, &request, now()).unwrap();
    assert_eq!(
        asked.ask.deadline,
        format_time(
            now()
                .checked_add(jiff::SignedDuration::from_hours(30 * 24))
                .unwrap()
        )
    );
}

#[test]
fn resolving_a_thread_withdraws_only_the_resolvers_own_asks() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let mine = asker("01MINE");
    let theirs = asker("01THEIRS");
    // A topic thread both agents read.
    let thread = hub
        .post(&mine, &post("topic:coordination", "Release prep"), now())
        .unwrap()
        .thread
        .id;
    let first = hub
        .ask(
            &mine,
            &AskRequest {
                thread: Some(thread.clone()),
                ..ask_request("human:eric", AskType::Question, "Which port")
            },
            now(),
        )
        .unwrap();
    assert_eq!(first.ask.thread, thread);
    let other = hub
        .ask(
            &theirs,
            &AskRequest {
                thread: Some(thread.clone()),
                ..ask_request("human:eric", AskType::Review, "Look at the diff")
            },
            now(),
        )
        .unwrap();
    assert_eq!(other.ask.thread, thread);

    let resolved = hub
        .post(
            &mine,
            &PostRequest {
                resolve: Some(true),
                ..reply(&thread, "Found it myself.")
            },
            seconds(5),
        )
        .unwrap();
    assert_eq!(resolved.thread.state, "resolved");
    let own = hub.ask_detail(&mine, &first.ask.id, seconds(6)).unwrap();
    assert_eq!(own.state, "withdrawn");
    assert_eq!(own.reason.as_deref(), Some("thread resolved"));
    let kept = hub.ask_detail(&theirs, &other.ask.id, seconds(6)).unwrap();
    assert_eq!(kept.state, "pending");
    let waiting: Vec<_> = hub
        .asks(&web(), AskFilter::NeedsMe, seconds(6))
        .unwrap()
        .asks
        .into_iter()
        .map(|ask| ask.id)
        .collect();
    assert_eq!(waiting, [other.ask.id]);
    // The resolver is not told of a withdrawal it brought about.
    assert!(hub
        .inbox_threads(&mine, 10, seconds(7))
        .unwrap()
        .asks
        .is_empty());
    assert!(hub
        .feed(&mine, 0, 50, seconds(7))
        .unwrap()
        .events
        .iter()
        .all(|event| event.kind != "ask.settled"));
}

/// A topic thread `agent` started, with `agent`'s pending ask to Eric in it.
fn thread_with_ask(hub: &Hub, agent: &HubCaller, title: &str) -> (String, String) {
    let thread = hub
        .post(agent, &post("topic:coordination", title), now())
        .unwrap()
        .thread
        .id;
    let asked = hub
        .ask(
            agent,
            &AskRequest {
                thread: Some(thread.clone()),
                ..ask_request("human:eric", AskType::Question, title)
            },
            now(),
        )
        .unwrap();
    (thread, asked.ask.id)
}

fn resolving(thread: &str) -> PostRequest {
    PostRequest {
        resolve: Some(true),
        ..reply(thread, "Done here.")
    }
}

#[test]
fn an_answer_taken_back_in_a_thread_its_asker_resolved_withdraws_the_ask() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let mine = asker("01MINE");
    let (thread, ask) = thread_with_ask(hub, &mine, "Which port");
    hub.answer_ask(&web(), &ask, &say("8080"), seconds(1))
        .unwrap();
    // Resolved inside the answer's retract window: the ask is answered, so
    // nothing is withdrawn yet.
    hub.post(&mine, &resolving(&thread), seconds(2)).unwrap();
    assert_eq!(
        hub.ask_detail(&web(), &ask, seconds(2)).unwrap().state,
        "answered"
    );
    hub.retract_answer(&web(), &ask, seconds(3)).unwrap();
    let after = hub.ask_detail(&mine, &ask, seconds(4)).unwrap();
    assert_eq!(after.state, "withdrawn");
    assert_eq!(after.reason.as_deref(), Some("thread resolved"));
    assert!(hub
        .asks(&web(), AskFilter::NeedsMe, seconds(4))
        .unwrap()
        .asks
        .is_empty());
}

#[test]
fn a_delayed_resolve_and_a_resolving_answer_withdraw_too() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let mine = asker("01MINE");
    // A delayed resolving post withdraws once it is released.
    let (thread, ask) = thread_with_ask(hub, &mine, "Which port");
    hub.post(
        &mine,
        &PostRequest {
            not_before: Some("2026-12-06T18:10:00Z".to_string()),
            ..resolving(&thread)
        },
        seconds(1),
    )
    .unwrap();
    assert_eq!(
        hub.ask_detail(&mine, &ask, seconds(2)).unwrap().state,
        "pending"
    );
    let released = later(11);
    assert_eq!(
        hub.ask_detail(&mine, &ask, released).unwrap().state,
        "withdrawn"
    );

    // A reply that answers someone's question to the resolver, resolving.
    let (thread, own) = thread_with_ask(hub, &mine, "Which branch");
    let theirs = asker("01THEIRS");
    let question = hub
        .ask(
            &theirs,
            &AskRequest {
                thread: Some(thread.clone()),
                ..ask_request("grant:agent-01MINE@host", AskType::Question, "Ready?")
            },
            released,
        )
        .unwrap();
    let answered = hub.post(&mine, &resolving(&thread), released).unwrap();
    assert_eq!(answered.thread.state, "resolved");
    assert_eq!(
        hub.ask_detail(&mine, &question.ask.id, released)
            .unwrap()
            .state,
        "answered"
    );
    assert_eq!(
        hub.ask_detail(&mine, &own, released).unwrap().state,
        "withdrawn"
    );
}

#[test]
fn one_session_s_resolve_leaves_another_session_s_channel_ask() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let mut gandalf = asker("01SHARED");
    gandalf.session = Some("gandalf".to_string());
    let mut frodo = asker("01SHARED");
    frodo.session = Some("frodo".to_string());
    let thread = hub
        .post(&frodo, &post("topic:coordination", "Shared work"), now())
        .unwrap()
        .thread
        .id;
    let mut prompt = ask_request("human:eric", AskType::Question, "Run the migration?");
    prompt.origin = Some(AskOrigin::Channel);
    prompt.thread = Some(thread.clone());
    let channel = hub.ask(&gandalf, &prompt, now()).unwrap();
    let plain = hub
        .ask(
            &gandalf,
            &AskRequest {
                thread: Some(thread.clone()),
                ..ask_request("human:eric", AskType::Question, "Which day?")
            },
            now(),
        )
        .unwrap();
    hub.post(&frodo, &resolving(&thread), seconds(1)).unwrap();
    assert_eq!(
        hub.ask_detail(&gandalf, &channel.ask.id, seconds(2))
            .unwrap()
            .state,
        "pending"
    );
    // A grant's ordinary asks are the grant's: any of its sessions resolves.
    let withdrawn = hub.ask_detail(&gandalf, &plain.ask.id, seconds(2)).unwrap();
    assert_eq!(withdrawn.state, "withdrawn");
    // The stream names frodo, whose resolve it was, and gandalf, who asked,
    // is woken by it; frodo is not.
    let settled = |caller: &HubCaller| {
        hub.feed(caller, 0, 50, seconds(2))
            .unwrap()
            .events
            .iter()
            .filter(|event| event.kind == "ask.settled" && event.data["id"] == plain.ask.id)
            .count()
    };
    assert_eq!(settled(&gandalf), 1);
    assert_eq!(settled(&frodo), 0);
    let by = hub
        .store()
        .read(0, 500)
        .unwrap()
        .records
        .into_iter()
        .find(|(_, record)| {
            record.id
                == format!(
                    "{}.withdrawn.resolved.{}",
                    plain.ask.id, plain.ask.state_position
                )
        })
        .map(|(_, record)| record.data["by"]["session"].clone());
    assert_eq!(by, Some(serde_json::json!("frodo")));
    // The channel session's own resolve ends its prompt, and its relay
    // still hears of it.
    hub.post(
        &gandalf,
        &PostRequest {
            resolve: Some(false),
            ..reply(&thread, "Reopening.")
        },
        seconds(3),
    )
    .unwrap();
    hub.post(&gandalf, &resolving(&thread), seconds(4)).unwrap();
    assert_eq!(
        hub.ask_detail(&gandalf, &channel.ask.id, seconds(5))
            .unwrap()
            .state,
        "withdrawn"
    );
    assert!(hub
        .feed(&gandalf, 0, 50, seconds(5))
        .unwrap()
        .events
        .iter()
        .any(|event| event.kind == "ask.settled"));
}

#[test]
fn a_rotated_token_s_resolve_withdraws_its_predecessor_s_asks() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let old = asker("01OLD");
    let (thread, ask) = thread_with_ask(hub, &old, "Which port");
    let new = asker("01NEW");
    hub.bind_principal("01NEW", "01OLD", "cli@test", now())
        .unwrap();
    hub.post(&new, &resolving(&thread), seconds(1)).unwrap();
    let after = hub.ask_detail(&new, &ask, seconds(2)).unwrap();
    assert_eq!(after.state, "withdrawn");
    assert_eq!(after.reason.as_deref(), Some("thread resolved"));
    // The old token, someone else now, hears of it.
    assert!(hub
        .inbox_threads(&old, 10, seconds(2))
        .unwrap()
        .asks
        .iter()
        .any(|settled| settled.id == ask));
}

#[test]
fn an_explicit_withdrawal_wakes_the_rest_but_not_its_maker() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let mut gandalf = asker("01SHARED");
    gandalf.session = Some("gandalf".to_string());
    let mut frodo = asker("01SHARED");
    frodo.session = Some("frodo".to_string());
    let watcher = asker("01WATCH");
    hub.post(&watcher, &post("topic:coordination", "Here"), now())
        .unwrap();
    let asked = hub
        .ask(
            &gandalf,
            &AskRequest {
                notify: Some("grant:agent-01WATCH@host".parse().unwrap()),
                ..ask_request("human:eric", AskType::Question, "Which day?")
            },
            now(),
        )
        .unwrap();
    let before = hub.unread(&gandalf, seconds(1)).unwrap();
    hub.withdraw_ask(&gandalf, &asked.ask.id, None, seconds(1))
        .unwrap();
    let lists = |caller: &HubCaller| {
        hub.inbox_threads(caller, 10, seconds(2))
            .unwrap()
            .asks
            .iter()
            .any(|settled| settled.id == asked.ask.id)
    };
    // Its maker is not told, nor is its count raised.
    assert!(!lists(&gandalf));
    assert_eq!(hub.unread(&gandalf, seconds(2)).unwrap(), before);
    // A sibling session of the asking grant and `notify` are.
    assert!(lists(&frodo));
    assert!(lists(&watcher));
}

#[test]
fn a_tapped_answer_keeps_a_resolved_thread_resolved_and_a_typed_one_reopens_it() {
    let fixture = fixture(config());
    let hub = &fixture.hub;
    let mine = asker("01MINE");
    let theirs = asker("01THEIRS");
    let (thread, first) = thread_with_ask(hub, &mine, "Which port");
    let second = hub
        .ask(
            &theirs,
            &AskRequest {
                thread: Some(thread.clone()),
                choices: vec!["build-01".to_string(), "build-02".to_string()],
                ..ask_request("human:eric", AskType::Decision, "Which host")
            },
            now(),
        )
        .unwrap()
        .ask
        .id;
    // Eric answers the first; inside its retract window its asker resolves.
    hub.answer_ask(&web(), &first, &say("8080"), seconds(1))
        .unwrap();
    hub.post(&mine, &resolving(&thread), seconds(2)).unwrap();
    // A tapped choice does not reopen.
    let tapped = hub
        .answer_ask(&web(), &second, &choose("build-01"), seconds(3))
        .unwrap();
    assert_eq!(
        hub.thread(&web(), &thread, None, 10, seconds(3))
            .unwrap()
            .thread
            .state,
        "resolved"
    );
    assert!(tapped.post.is_some());
    // The resolve is still found behind that answer post: taking the first
    // answer back withdraws the ask, as the resolve asked.
    hub.retract_answer(&web(), &first, seconds(4)).unwrap();
    let after = hub.ask_detail(&mine, &first, seconds(5)).unwrap();
    assert_eq!(after.state, "withdrawn");
    assert_eq!(after.reason.as_deref(), Some("thread resolved"));

    // A person's typed reply that answers an ask reopens the thread.
    let (thread, _) = thread_with_ask(hub, &mine, "Which region");
    hub.post(&mine, &resolving(&thread), seconds(6)).unwrap();
    let other = hub
        .ask(
            &theirs,
            &AskRequest {
                thread: Some(thread.clone()),
                ..ask_request("human:eric", AskType::Question, "Which zone")
            },
            seconds(7),
        )
        .unwrap();
    assert_eq!(other.ask.thread, thread);
    hub.post(&mine, &resolving(&thread), seconds(8)).unwrap();
    let typed = hub
        .post(&web(), &reply(&thread, "eu-west"), seconds(9))
        .unwrap();
    assert!(typed.post.ask_answer.is_some());
    assert_eq!(typed.thread.state, "open");
    // So does a typed text answer through the answer call.
    // (`mine` asks in `theirs`' thread, which `theirs` then resolves: the
    // resolve withdraws only the resolver's own asks.)
    let (typed_thread, _) = thread_with_ask(hub, &theirs, "Which bucket");
    let late = AskRequest {
        thread: Some(typed_thread.clone()),
        ..ask_request("human:eric", AskType::Question, "Which prefix")
    };
    let late = hub.ask(&mine, &late, seconds(9)).unwrap().ask.id;
    hub.post(&theirs, &resolving(&typed_thread), seconds(9))
        .unwrap();
    assert_eq!(
        hub.thread(&web(), &typed_thread, None, 10, seconds(9))
            .unwrap()
            .thread
            .state,
        "resolved"
    );
    let typed = hub
        .answer_ask(&web(), &late, &say("logs/"), seconds(9))
        .unwrap();
    assert!(typed.post.is_some());
    assert_eq!(
        hub.thread(&web(), &typed_thread, None, 10, seconds(9))
            .unwrap()
            .thread
            .state,
        "open"
    );
    // And a rebuild agrees.
    hub.rebuild(seconds(10)).unwrap();
    assert_eq!(
        hub.thread(&web(), &thread, None, 10, seconds(10))
            .unwrap()
            .thread
            .state,
        "open"
    );
}
