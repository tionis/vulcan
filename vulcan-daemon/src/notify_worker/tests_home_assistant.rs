//! The Home Assistant channel in the daemon, against the stand-in.

use super::home_assistant::{handle_press, LastPress, LAST_PRESS_STATE};
use super::tests::{alert, setup, with_email};
use super::*;
use std::fmt::Write as _;
use vulcan_app::notify::home_assistant::{ActionPress, HomeAssistantChannelConfig};
use vulcan_app::notify::outbox::{CLEARED, DELIVERED};
use vulcan_app::notify::{ActionTarget, PermissionAnswer, PlannedDelivery};
use vulcan_test_support::home_assistant::HomeAssistantStandIn;
use vulcan_test_support::smtp::SmtpStandIn;

const HA_ROUTES: &str = r#"[notifications.people.eric]
email = "eric@example.org"
home_assistant = ["mobile_app_pixel", "mobile_app_tablet"]
home_assistant_users = ["user-eric"]

[notifications.people.eric.routes]
sync = ["home_assistant"]
"#;

fn with_home_assistant(config: DaemonConfig, url: &str, token_env: &str) -> DaemonConfig {
    let mut config = config;
    config.notifications.home_assistant = Some(HomeAssistantChannelConfig {
        url: url.to_string(),
        token_env: token_env.to_string(),
        timeout_seconds: 5,
        allow_permission: false,
    });
    config
}

fn channel_of(config: &DaemonConfig) -> HomeAssistantChannel {
    HomeAssistantChannel::new(config.notifications.home_assistant.clone().expect("ha"))
}

fn token() -> String {
    ulid::Ulid::new().to_string()
}

/// A record with a Test target and buttons, routed to Home Assistant.
fn enqueue_sample(outbox: &mut Outbox, actions: Vec<NotificationAction>) -> Notification {
    let record = Notification::new(
        NotificationKind::Ask,
        NotificationLevel::Notify,
        "eric",
        "notes",
        format!("test:{}", ulid::Ulid::new()),
        "May I?",
        "Body",
    )
    .linking(Some("https://hub.example/app/notes/".to_string()))
    .acting(ActionTarget::Test, actions);
    outbox
        .enqueue(
            &record,
            &[PlannedDelivery {
                channel: "home_assistant".to_string(),
                detail: vulcan_app::notify::NotificationDetail::Title,
                quiet: false,
            }],
            record.created_ms,
        )
        .expect("enqueue");
    record
}

#[test]
fn sync_notices_reach_every_phone_and_settled_ones_are_cleared() {
    let setup = setup(HA_ROUTES);
    let secret = token();
    let ha = HomeAssistantStandIn::start(&secret, &["mobile_app_pixel", "mobile_app_tablet"]);
    std::env::set_var("VULCAN_TEST_NOTIFY_HA_SYNC", &secret);
    let config = with_home_assistant(
        setup.registry.load().expect("config"),
        &ha.url(),
        "VULCAN_TEST_NOTIFY_HA_SYNC",
    );
    produce_sync(
        &setup.state_root,
        &setup.registry,
        &alert("sync_failed", "p1:opened", None),
    )
    .expect("opening");
    let outbox = Outbox::open(&setup.state_root).expect("outbox");
    let now = vulcan_core::current_utc_timestamp_ms();
    assert_eq!(deliver_due(&outbox, &config, now, true), 1);
    let calls = ha.calls();
    assert_eq!(
        calls
            .iter()
            .map(|call| call.service.as_str())
            .collect::<Vec<_>>(),
        ["mobile_app_pixel", "mobile_app_tablet"]
    );
    // Title detail by default: kind and vault as title, subject as message.
    assert_eq!(calls[0].body["title"], "Sync · notes");
    let tag = calls[0].body["data"]["tag"]
        .as_str()
        .expect("tag")
        .to_string();

    produce_sync(
        &setup.state_root,
        &setup.registry,
        &alert(SYNC_RECOVERED, "p1:fixed", None),
    )
    .expect("fixed");
    deliver_due(
        &outbox,
        &config,
        vulcan_core::current_utc_timestamp_ms(),
        true,
    );
    let clears = ha
        .calls()
        .into_iter()
        .filter(|call| call.body["message"] == "clear_notification")
        .map(|call| {
            (
                call.service,
                call.body["data"]["tag"].as_str().map(str::to_string),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        clears,
        [
            ("mobile_app_pixel".to_string(), Some(tag.clone())),
            ("mobile_app_tablet".to_string(), Some(tag)),
        ]
    );
    let states = outbox
        .status(10)
        .expect("status")
        .recent
        .into_iter()
        .map(|row| row.state)
        .collect::<Vec<_>>();
    assert!(states.contains(&CLEARED.to_string()), "{states:?}");
}

#[test]
fn home_assistant_failures_fall_back_to_email() {
    let setup = setup(HA_ROUTES);
    let secret = token();
    let ha = HomeAssistantStandIn::start(&secret, &["mobile_app_pixel", "mobile_app_tablet"]);
    std::env::set_var("VULCAN_TEST_NOTIFY_HA_FALLBACK", &secret);
    let server = SmtpStandIn::start("vulcan", "s3cret");
    std::env::set_var("VULCAN_TEST_NOTIFY_HA_FALLBACK_MAIL", "s3cret");
    let config = with_email(
        with_home_assistant(
            setup.registry.load().expect("config"),
            &ha.url(),
            "VULCAN_TEST_NOTIFY_HA_FALLBACK",
        ),
        server.port,
        "VULCAN_TEST_NOTIFY_HA_FALLBACK_MAIL",
    );
    ha.set_status(Some(503));
    produce_sync(
        &setup.state_root,
        &setup.registry,
        &alert("sync_failed", "p2:opened", None),
    )
    .expect("opening");
    let outbox = Outbox::open(&setup.state_root).expect("outbox");
    let now = vulcan_core::current_utc_timestamp_ms();
    assert_eq!(deliver_due(&outbox, &config, now, true), 0);
    assert!(server.mails().is_empty(), "retried first");
    // Two minutes on, the record goes by email too.
    deliver_due(&outbox, &config, now + FALLBACK_AFTER_MS + 1, true);
    deliver_due(&outbox, &config, now + FALLBACK_AFTER_MS + 2, true);
    let mails = server.mails();
    assert_eq!(mails.len(), 1);
    assert!(
        mails[0]
            .data
            .contains("Sent by email because Home Assistant was unreachable."),
        "{}",
        mails[0].data
    );

    // A configuration error falls back at once.
    ha.set_status(None);
    std::env::set_var("VULCAN_TEST_NOTIFY_HA_FALLBACK", "wrong");
    produce_sync(
        &setup.state_root,
        &setup.registry,
        &alert("sync_failed", "p3:opened", None),
    )
    .expect("opening");
    let now = vulcan_core::current_utc_timestamp_ms();
    deliver_due(&outbox, &config, now, true);
    deliver_due(&outbox, &config, now, true);
    assert_eq!(server.mails().len(), 2);
}

#[test]
#[allow(clippy::too_many_lines)] // One story from withheld buttons to clearing.
fn buttons_wait_for_the_websocket_and_presses_count_only_from_the_person() {
    let setup = setup(HA_ROUTES);
    let secret = token();
    let ha = HomeAssistantStandIn::start(&secret, &["mobile_app_pixel", "mobile_app_tablet"]);
    std::env::set_var("VULCAN_TEST_NOTIFY_HA_PRESS", &secret);
    let config = with_home_assistant(
        setup.registry.load().expect("config"),
        &ha.url(),
        "VULCAN_TEST_NOTIFY_HA_PRESS",
    );
    let mut outbox = Outbox::open(&setup.state_root).expect("outbox");
    let record = enqueue_sample(
        &mut outbox,
        vec![
            NotificationAction::Answer {
                choice: "allow".to_string(),
                label: "Allow".to_string(),
                permission: Some(PermissionAnswer::Allow),
            },
            NotificationAction::Answer {
                choice: "deny".to_string(),
                label: "Deny".to_string(),
                permission: Some(PermissionAnswer::Deny),
            },
            NotificationAction::Acknowledge,
        ],
    );
    let now = vulcan_core::current_utc_timestamp_ms();
    // The websocket is down: Open only, sent again once it is up.
    deliver_due(&outbox, &config, now, false);
    let titles = |call: &vulcan_test_support::home_assistant::CapturedCall| {
        call.body["data"]["actions"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|button| button["title"].as_str().unwrap_or_default().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(titles(&ha.calls()[0]), ["Open"]);
    assert_eq!(
        outbox
            .requeue_withheld("home_assistant", now)
            .expect("requeue"),
        1
    );
    deliver_due(&outbox, &config, now, true);
    let resent = ha.calls()[2].clone();
    // Allow is not opted in; Deny and Acknowledge fill the three buttons.
    assert_eq!(titles(&resent), ["Deny", "Acknowledge", "Open"]);
    let deny = resent.body["data"]["actions"][0]["action"]
        .as_str()
        .expect("token")
        .to_string();
    let acknowledge = resent.body["data"]["actions"][1]["action"]
        .as_str()
        .expect("token")
        .to_string();
    let channel = channel_of(&config);
    let press = |action: &str, user: Option<&str>| ActionPress {
        action: action.to_ascii_uppercase(),
        reply_text: None,
        user_id: user.map(str::to_string),
    };
    let last_press = |outbox: &Outbox| -> LastPress {
        serde_json::from_str(
            &outbox
                .state(LAST_PRESS_STATE)
                .expect("state")
                .expect("press"),
        )
        .expect("json")
    };
    let calls_before = ha.calls().len();
    handle_press(
        &outbox,
        &config,
        &channel,
        &press(&deny, Some("intruder")),
        now,
    );
    assert!(!last_press(&outbox).accepted);
    handle_press(&outbox, &config, &channel, &press(&deny, None), now);
    assert!(!last_press(&outbox).accepted);
    assert_eq!(
        ha.calls().len(),
        calls_before,
        "nothing sent for a stranger"
    );
    // Someone else's notification: ignored without a trace.
    handle_press(
        &outbox,
        &config,
        &channel,
        &press("ALARM", Some("user-eric")),
        now,
    );
    assert!(!last_press(&outbox).accepted);

    handle_press(
        &outbox,
        &config,
        &channel,
        &press(&deny, Some("user-eric")),
        now,
    );
    let pressed = last_press(&outbox);
    assert!(pressed.accepted);
    assert_eq!(pressed.outcome, "Test press received: Deny.");
    let outcome = ha.calls().last().cloned().expect("outcome");
    assert_eq!(outcome.body["message"], "Test press received: Deny.");
    assert_eq!(outcome.body["data"]["tag"], record.id.as_str());

    handle_press(
        &outbox,
        &config,
        &channel,
        &press(&acknowledge, Some("user-eric")),
        now,
    );
    // Acknowledging settles: the tokens expire and the phones are cleared.
    assert!(outbox
        .resolve_token(&acknowledge, now)
        .expect("resolve")
        .is_none());
    deliver_due(&outbox, &config, now, true);
    assert_eq!(
        ha.calls()
            .iter()
            .filter(|call| call.body["message"] == "clear_notification")
            .count(),
        2
    );
    let states = outbox
        .status(10)
        .expect("status")
        .recent
        .into_iter()
        .map(|row| row.state)
        .collect::<Vec<_>>();
    assert_eq!(states, [CLEARED]);
    let _ = DELIVERED;
}

#[test]
fn the_listener_hears_presses_and_resends_withheld_buttons() {
    let setup = setup(HA_ROUTES);
    let secret = token();
    let ha = HomeAssistantStandIn::start(&secret, &["mobile_app_pixel", "mobile_app_tablet"]);
    std::env::set_var("VULCAN_TEST_NOTIFY_HA_LISTEN", &secret);
    let config = with_home_assistant(
        setup.registry.load().expect("config"),
        &ha.url(),
        "VULCAN_TEST_NOTIFY_HA_LISTEN",
    );
    let mut daemon_toml = std::fs::read_to_string(setup.registry.path()).expect("daemon.toml");
    let _ = write!(
        daemon_toml,
        "\n[notifications.home_assistant]\nurl = \"{}\"\ntoken_env = \"VULCAN_TEST_NOTIFY_HA_LISTEN\"\n",
        ha.url()
    );
    std::fs::write(setup.registry.path(), daemon_toml).expect("daemon.toml");
    assert!(setup
        .registry
        .load()
        .expect("daemon.toml loads")
        .notifications
        .home_assistant
        .is_some());
    let mut outbox = Outbox::open(&setup.state_root).expect("outbox");
    let record = enqueue_sample(&mut outbox, vec![NotificationAction::Acknowledge]);
    let now = vulcan_core::current_utc_timestamp_ms();
    deliver_due(&outbox, &config, now, false);
    let stop = ShutdownSignal::new(false);
    let heard = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            home_assistant::run_listener(&setup.registry, &setup.state_root, &stop, &heard);
        });
        let subscribed = ha.wait_for_subscriber();
        if !subscribed {
            stop.cancel();
        }
        assert!(subscribed);
        let patience = vulcan_test_support::patient(Duration::from_secs(5));
        let start = Instant::now();
        while !heard.load(Ordering::SeqCst) && start.elapsed() < patience {
            std::thread::sleep(Duration::from_millis(10));
        }
        if !heard.load(Ordering::SeqCst) {
            stop.cancel();
            panic!("the listener never connected");
        }
        deliver_due(&outbox, &config, now, true);
        let resent = ha.calls().last().cloned().expect("resent");
        let acknowledge = resent.body["data"]["actions"][0]["action"]
            .as_str()
            .expect("token")
            .to_string();
        ha.press(&acknowledge, None, Some("user-eric"));
        let start = Instant::now();
        while outbox
            .resolve_token(&acknowledge, now)
            .expect("resolve")
            .is_some()
            && start.elapsed() < patience
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(outbox
            .resolve_token(&acknowledge, now)
            .expect("resolve")
            .is_none());
        stop.cancel();
    });
    assert!(!heard.load(Ordering::SeqCst));
    let _ = record;
}
