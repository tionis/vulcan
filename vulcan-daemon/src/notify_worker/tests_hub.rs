//! The hub producers and hub presses, against the Home Assistant stand-in.

use super::home_assistant::{handle_press, LastPress, LAST_PRESS_STATE};
use super::hub::produce_hub;
use super::tests::setup;
use super::*;
use vulcan_app::hub::{AskRequest, AskScope, AskType, Hub, HubCaller, PostRequest};
use vulcan_app::notify::home_assistant::{ActionPress, HomeAssistantChannelConfig};
use vulcan_test_support::home_assistant::{CapturedCall, HomeAssistantStandIn};

const HUB_ROUTES: &str = r#"[notifications]
sender = "citadel"

[notifications.people.eric]
home_assistant = ["mobile_app_pixel"]
home_assistant_users = ["user-eric"]

[notifications.people.eric.routes]
ask = ["home_assistant"]
message = ["home_assistant"]

[hub]
enabled = true

[hub.humans.eric]

[hub.humans.bob]
"#;

fn citadel(owner: &str) -> bool {
    owner == "citadel"
}

fn with_home_assistant(config: DaemonConfig, url: &str, allow_permission: bool) -> DaemonConfig {
    let mut config = config;
    config.notifications.home_assistant = Some(HomeAssistantChannelConfig {
        url: url.to_string(),
        token_env: "VULCAN_TEST_NOTIFY_HA_HUB".to_string(),
        timeout_seconds: 5,
        allow_permission,
    });
    config
}

fn agent() -> HubCaller {
    HubCaller {
        grant_key: "01AGENT".to_string(),
        grant_name: "agent@box".to_string(),
        session: None,
        human: None,
        access: vulcan_core::HubGrant::from_config(&vulcan_core::HubPermissionConfig::everything()),
        read_paths: None,
        read_profiles: Vec::new(),
        read_hooked: false,
    }
}

fn titles(call: &CapturedCall) -> Vec<String> {
    call.body["data"]["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|button| button["title"].as_str().unwrap_or_default().to_string())
        .collect()
}

fn token_of(call: &CapturedCall, title: &str) -> String {
    call.body["data"]["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|button| button["title"] == title)
        .and_then(|button| button["action"].as_str())
        .unwrap_or_else(|| panic!("no {title} in {}", call.body))
        .to_string()
}

fn press(action: &str, reply_text: Option<&str>) -> ActionPress {
    ActionPress {
        action: action.to_string(),
        reply_text: reply_text.map(str::to_string),
        user_id: Some("user-eric".to_string()),
    }
}

fn last_press(outbox: &Outbox) -> LastPress {
    serde_json::from_str(
        &outbox
            .state(LAST_PRESS_STATE)
            .expect("state")
            .expect("press"),
    )
    .expect("json")
}

fn clears(ha: &HomeAssistantStandIn) -> usize {
    ha.calls()
        .iter()
        .filter(|call| call.body["message"] == "clear_notification")
        .count()
}

#[test]
#[allow(clippy::too_many_lines)] // One story from an ask to its clearing.
fn asks_reach_the_phone_and_settle_wherever_they_are_answered() {
    let setup = setup(HUB_ROUTES);
    let ha = HomeAssistantStandIn::start("hub-secret", &["mobile_app_pixel"]);
    std::env::set_var("VULCAN_TEST_NOTIFY_HA_HUB", "hub-secret");
    let base = setup.registry.load().expect("config");
    let config = with_home_assistant(base.clone(), &ha.url(), false);
    let paths = VaultPaths::new(&setup.vault);
    let hub = || Hub::open(&paths, &load_vault_config(&paths).config.hub).expect("hub");
    let mut outbox = Outbox::open(&setup.state_root).expect("outbox");
    let now = vulcan_core::current_utc_timestamp_ms();
    let stamp = jiff::Timestamp::now();
    // The first round starts at the hub's end.
    hub()
        .post(
            &agent(),
            &PostRequest {
                to: Some("human:eric".parse().expect("address")),
                title: Some("Old news".to_string()),
                body: "Before the pipeline.".to_string(),
                ..PostRequest::default()
            },
            stamp,
        )
        .expect("old post");
    produce_hub(&mut outbox, &config, now, &citadel);
    assert!(outbox.status(10).expect("status").recent.is_empty());

    let permission = hub()
        .ask(
            &agent(),
            &AskRequest {
                to: Some("human:eric".parse().expect("address")),
                kind: Some(AskType::Permission),
                title: "Push to main?".to_string(),
                body: "Tests pass.".to_string(),
                scope: Some(AskScope {
                    action: "git push origin main".to_string(),
                    target: Some("vulcan".to_string()),
                    cost: None,
                }),
                ..AskRequest::default()
            },
            stamp,
        )
        .expect("permission")
        .ask;
    let decision = hub()
        .ask(
            &agent(),
            &AskRequest {
                to: Some("human:eric".parse().expect("address")),
                kind: Some(AskType::Decision),
                title: "Which release?".to_string(),
                choices: vec!["Ship".to_string(), "Wait".to_string()],
                ..AskRequest::default()
            },
            stamp,
        )
        .expect("decision")
        .ask;
    // Not the sender: nothing is read.
    produce_hub(&mut outbox, &config, now, &|_| false);
    assert!(outbox.status(10).expect("status").recent.is_empty());
    produce_hub(&mut outbox, &config, now, &citadel);
    // Read twice, recorded once.
    produce_hub(&mut outbox, &config, now, &citadel);
    deliver_due(&outbox, &config, now, true);
    let calls = ha.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    let permission_call = calls
        .iter()
        .find(|call| call.body["message"] == "Push to main?")
        .expect("permission sent");
    // Allow is not opted in on this device.
    assert_eq!(titles(permission_call), ["Deny"]);
    let decision_call = calls
        .iter()
        .find(|call| call.body["message"] == "Which release?")
        .expect("decision sent")
        .clone();
    // A decision also takes a typed answer.
    assert_eq!(titles(&decision_call), ["Ship", "Wait", "Reply…"]);

    // Deny from the phone answers on the hub as the person, via Home
    // Assistant, and clears the notification.
    let channel =
        HomeAssistantChannel::new(config.notifications.home_assistant.clone().expect("ha"));
    handle_press(
        &outbox,
        &config,
        None,
        &channel,
        &press(&token_of(permission_call, "Deny"), None),
        now,
    );
    assert_eq!(last_press(&outbox).outcome, "Answered “Deny”.");
    let answered = hub()
        .ask_detail(&HubCaller::human_via("eric", "web"), &permission.id, stamp)
        .expect("detail");
    assert_eq!(answered.state, "answered");
    let answer = answered.answer.expect("answer");
    assert_eq!(answer.via.as_deref(), Some("home_assistant"));
    assert_eq!(answer.by.human.as_deref(), Some("eric"));
    deliver_due(&outbox, &config, now, true);
    assert_eq!(clears(&ha), 1);

    // Answered in the web app, the decision settles here too and is
    // cleared from the phone; its buttons no longer act.
    hub()
        .answer_ask(
            &HubCaller::human_via("eric", "web"),
            &decision.id,
            &vulcan_app::hub::AnswerInput {
                choice: Some("Wait".to_string()),
                text: None,
            },
            stamp,
        )
        .expect("answered on the web");
    produce_hub(&mut outbox, &config, now, &citadel);
    deliver_due(&outbox, &config, now, true);
    assert_eq!(clears(&ha), 2);
    let calls_before = ha.calls().len();
    handle_press(
        &outbox,
        &config,
        None,
        &channel,
        &press(&token_of(&decision_call, "Ship"), None),
        now,
    );
    assert_eq!(
        ha.calls().len(),
        calls_before,
        "an expired token does nothing"
    );
}

#[test]
fn allow_counts_only_while_the_device_opts_in() {
    let setup = setup(HUB_ROUTES);
    let ha = HomeAssistantStandIn::start("hub-secret", &["mobile_app_pixel"]);
    std::env::set_var("VULCAN_TEST_NOTIFY_HA_HUB", "hub-secret");
    let base = setup.registry.load().expect("config");
    let opted_in = with_home_assistant(base.clone(), &ha.url(), true);
    let opted_out = with_home_assistant(base, &ha.url(), false);
    let paths = VaultPaths::new(&setup.vault);
    let hub = || Hub::open(&paths, &load_vault_config(&paths).config.hub).expect("hub");
    let mut outbox = Outbox::open(&setup.state_root).expect("outbox");
    let now = vulcan_core::current_utc_timestamp_ms();
    produce_hub(&mut outbox, &opted_in, now, &citadel);
    let asked = hub()
        .ask(
            &agent(),
            &AskRequest {
                to: Some("human:eric".parse().expect("address")),
                kind: Some(AskType::Permission),
                title: "Delete the branch?".to_string(),
                scope: Some(AskScope {
                    action: "git push origin :old".to_string(),
                    target: None,
                    cost: None,
                }),
                ..AskRequest::default()
            },
            jiff::Timestamp::now(),
        )
        .expect("ask")
        .ask;
    produce_hub(&mut outbox, &opted_in, now, &citadel);
    deliver_due(&outbox, &opted_in, now, true);
    let call = ha.calls()[0].clone();
    assert_eq!(titles(&call), ["Allow", "Deny"]);
    assert_eq!(
        call.body["data"]["actions"][0]["authenticationRequired"],
        true
    );
    let allow = token_of(&call, "Allow");
    // The opt-in was withdrawn since: the button no longer allows.
    let channel =
        HomeAssistantChannel::new(opted_out.notifications.home_assistant.clone().expect("ha"));
    handle_press(
        &outbox,
        &opted_out,
        None,
        &channel,
        &press(&allow, None),
        now,
    );
    assert!(last_press(&outbox).outcome.contains("allow_permission"));
    let caller = HubCaller::human_via("eric", "web");
    assert_eq!(
        hub()
            .ask_detail(&caller, &asked.id, jiff::Timestamp::now())
            .expect("detail")
            .state,
        "pending"
    );
    let channel =
        HomeAssistantChannel::new(opted_in.notifications.home_assistant.clone().expect("ha"));
    handle_press(
        &outbox,
        &opted_in,
        None,
        &channel,
        &press(&allow, None),
        now,
    );
    assert_eq!(last_press(&outbox).outcome, "Answered “Allow”.");
}

#[test]
fn messages_reply_and_mute_from_the_phone() {
    let setup = setup(HUB_ROUTES);
    let ha = HomeAssistantStandIn::start("hub-secret", &["mobile_app_pixel"]);
    std::env::set_var("VULCAN_TEST_NOTIFY_HA_HUB", "hub-secret");
    let config = with_home_assistant(setup.registry.load().expect("config"), &ha.url(), false);
    let paths = VaultPaths::new(&setup.vault);
    let hub = || Hub::open(&paths, &load_vault_config(&paths).config.hub).expect("hub");
    let mut outbox = Outbox::open(&setup.state_root).expect("outbox");
    let now = vulcan_core::current_utc_timestamp_ms();
    produce_hub(&mut outbox, &config, now, &citadel);
    let bob = HubCaller::human("bob");
    let posted = hub()
        .post(
            &bob,
            &PostRequest {
                to: Some("human:eric".parse().expect("address")),
                title: Some("Lunch".to_string()),
                body: "Pizza today?".to_string(),
                ..PostRequest::default()
            },
            jiff::Timestamp::now(),
        )
        .expect("post");
    produce_hub(&mut outbox, &config, now, &citadel);
    deliver_due(&outbox, &config, now, true);
    let call = ha.calls()[0].clone();
    assert_eq!(call.body["title"], "Message · notes");
    assert_eq!(call.body["message"], "bob: Lunch");
    assert_eq!(titles(&call), ["Reply…", "Mute thread", "Mute sender"]);
    assert_eq!(call.body["data"]["actions"][0]["behavior"], "textInput");

    let channel =
        HomeAssistantChannel::new(config.notifications.home_assistant.clone().expect("ha"));
    handle_press(
        &outbox,
        &config,
        None,
        &channel,
        &press(&token_of(&call, "Reply…"), Some("Yes, at noon")),
        now,
    );
    assert_eq!(last_press(&outbox).outcome, "Posted to “Lunch”.");
    let thread = hub()
        .thread(&bob, &posted.thread.id, None, 10, jiff::Timestamp::now())
        .expect("thread");
    let reply = thread.posts.last().expect("reply");
    assert_eq!(reply.body, "Yes, at noon");
    assert_eq!(reply.sender.human.as_deref(), Some("eric"));
    assert!(reply.sender.grant.starts_with("home_assistant@"));

    // The reply settled the record; a fresh one is muted from the phone.
    hub()
        .post(
            &bob,
            &PostRequest {
                thread: Some(posted.thread.id.clone()),
                body: "Great, see you.".to_string(),
                ..PostRequest::default()
            },
            jiff::Timestamp::now(),
        )
        .expect("post");
    produce_hub(&mut outbox, &config, now, &citadel);
    deliver_due(&outbox, &config, now, true);
    let second = ha
        .calls()
        .into_iter()
        .rev()
        .find(|call| call.body["message"] == "bob: Lunch")
        .expect("second message");
    handle_press(
        &outbox,
        &config,
        None,
        &channel,
        &press(&token_of(&second, "Mute thread"), None),
        now,
    );
    assert_eq!(last_press(&outbox).outcome, "Muted “Lunch” for 7 days.");
    assert_eq!(outbox.mutes(Some("eric"), now).expect("mutes").len(), 1);
    let sent = ha.calls().len();
    hub()
        .post(
            &bob,
            &PostRequest {
                thread: Some(posted.thread.id.clone()),
                body: "Bring napkins.".to_string(),
                ..PostRequest::default()
            },
            jiff::Timestamp::now(),
        )
        .expect("post");
    produce_hub(&mut outbox, &config, now, &citadel);
    deliver_due(&outbox, &config, now, true);
    // The mute's outcome replaced the notification (and was cleared on
    // settling); nothing new for the muted thread.
    assert!(
        ha.calls()[sent..]
            .iter()
            .all(|call| call.body["message"] != "bob: Lunch"),
        "{:?}",
        &ha.calls()[sent..]
    );
}

#[test]
fn doctor_reports_a_sender_without_the_hub() {
    let setup = setup(&HUB_ROUTES.replace("[hub]\nenabled = true", "[hub]\nenabled = false"));
    let config = setup.registry.load().expect("config");
    let vault = load_vault_config(&VaultPaths::new(&setup.vault)).config;
    let codes = |local: &LocalOwner| {
        device_doctor_issues(&config, &setup.state_root, &vault, local)
            .into_iter()
            .filter_map(|issue| issue.code)
            .collect::<Vec<_>>()
    };
    assert!(codes(&citadel).contains(&"notify-sender-without-hub".to_string()));
    assert!(codes(&|_| false).is_empty(), "not the sender");
}
