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
    let password = token();
    let server = SmtpStandIn::start("vulcan", &password);
    std::env::set_var("VULCAN_TEST_NOTIFY_HA_FALLBACK_MAIL", &password);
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
    std::env::set_var("VULCAN_TEST_NOTIFY_HA_FALLBACK", token());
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
        None,
        &channel,
        &press(&deny, Some("intruder")),
        now,
    );
    assert!(!last_press(&outbox).accepted);
    handle_press(&outbox, &config, None, &channel, &press(&deny, None), now);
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
        None,
        &channel,
        &press("ALARM", Some("user-eric")),
        now,
    );
    assert!(!last_press(&outbox).accepted);

    handle_press(
        &outbox,
        &config,
        None,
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
        None,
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
            home_assistant::run_listener(&setup.registry, &setup.state_root, None, &stop, &heard);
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

/// `minutes` from now as a `⏰` wall-clock time in UTC.
fn remind_at(minutes: i64) -> String {
    (jiff::Timestamp::now() + jiff::SignedDuration::from_mins(minutes))
        .strftime("%Y-%m-%d %H:%M")
        .to_string()
}

#[test]
fn reminders_go_to_the_phone_and_done_completes_the_task() {
    let setup = setup(
        r#"[tasks.reminders]
timezone = "UTC"

[bot.reminders]
catch_up_window = "1d"

[notifications]
sender = "citadel"

[notifications.people.eric]
home_assistant = ["mobile_app_pixel"]
home_assistant_users = ["user-eric"]

[notifications.people.eric.routes]
reminder = ["home_assistant"]
"#,
    );
    std::fs::write(
        setup.vault.join("Calls.md"),
        format!(
            "- [ ] Call the bank ⏰ {}\n- [ ] Call the dentist ⏰ {}\n- [ ] Much later ⏰ 2999-01-01 10:00\n",
            remind_at(-1),
            remind_at(-2),
        ),
    )
    .expect("note");
    let secret = token();
    let ha = HomeAssistantStandIn::start(&secret, &["mobile_app_pixel"]);
    std::env::set_var("VULCAN_TEST_NOTIFY_HA_REMINDER", &secret);
    let config = with_home_assistant(
        setup.registry.load().expect("config"),
        &ha.url(),
        "VULCAN_TEST_NOTIFY_HA_REMINDER",
    );
    let mut outbox = Outbox::open(&setup.state_root).expect("outbox");
    let now = vulcan_core::current_utc_timestamp_ms();
    // Not the sender: no task reminders from this device.
    reminders::produce_reminders(&mut outbox, &config, now, &|_| false);
    assert!(outbox.status(10).expect("status").recent.is_empty());
    reminders::produce_reminders(&mut outbox, &config, now, &|owner| owner == "citadel");
    reminders::produce_reminders(&mut outbox, &config, now, &|owner| owner == "citadel");
    deliver_due(&outbox, &config, now, true);
    let calls = ha.calls();
    assert_eq!(calls.len(), 2, "each due reminder once: {calls:?}");
    let bank = calls
        .iter()
        .find(|call| call.body["message"] == "Call the bank")
        .expect("bank reminder");
    assert_eq!(bank.body["title"], "Reminder · notes");
    let titles = bank.body["data"]["actions"]
        .as_array()
        .expect("buttons")
        .iter()
        .map(|button| button["title"].as_str().unwrap_or_default())
        .collect::<Vec<_>>();
    assert_eq!(titles, ["Done", "Snooze 1h", "Tomorrow"]);
    let done = bank.body["data"]["actions"][0]["action"]
        .as_str()
        .expect("token")
        .to_string();
    let channel = channel_of(&config);
    let press = |action: &str, reply: Option<&str>| ActionPress {
        action: action.to_string(),
        reply_text: reply.map(str::to_string),
        user_id: Some("user-eric".to_string()),
    };
    handle_press(&outbox, &config, None, &channel, &press(&done, None), now);
    let note = std::fs::read_to_string(setup.vault.join("Calls.md")).expect("note");
    assert!(note.contains("- [x] Call the bank"), "{note}");
    // The settled reminder is cleared on the phone, and the next plan
    // leaves it alone.
    reminders::produce_reminders(&mut outbox, &config, now, &|owner| owner == "citadel");
    deliver_due(&outbox, &config, now, true);
    let clears = ha
        .calls()
        .into_iter()
        .filter(|call| call.body["message"] == "clear_notification")
        .count();
    assert_eq!(clears, 1);
    assert_eq!(
        ha.calls()
            .iter()
            .filter(|call| call.body["message"] == "Call the bank")
            .count(),
        1
    );

    // Snooze 1h on the dentist moves the task, which stays open.
    let dentist = ha
        .calls()
        .into_iter()
        .find(|call| call.body["message"] == "Call the dentist")
        .expect("dentist");
    let snooze = dentist.body["data"]["actions"][1]["action"]
        .as_str()
        .expect("token")
        .to_string();
    handle_press(&outbox, &config, None, &channel, &press(&snooze, None), now);
    let note = std::fs::read_to_string(setup.vault.join("Calls.md")).expect("note");
    assert!(note.contains("- [ ] Call the dentist"), "{note}");
    assert!(
        !note.contains(&format!("Call the dentist ⏰ {}", remind_at(-2))),
        "{note}"
    );
}

#[test]
fn doctor_reports_missing_home_assistant_and_unheard_presses() {
    let setup = setup(
        r#"[notifications.people.eric]
home_assistant = ["mobile_app_pixel"]
home_assistant_users = ["user-eric"]

[notifications.people.eric.routes]
reminder = ["home_assistant"]

[integrations.profiles.family]
connector = "webcal"
url = "https://calendar.example/family.ics"

[integrations.routes.family]
connector = "webcal"
profile = "family"
direction = "pull"
authority = "remote"
owner_device = "citadel"

[integrations.routes.family.reminders]
mode = "alarms"
"#,
    );
    let vault = load_vault_config(&VaultPaths::new(&setup.vault)).config;
    let config = setup.registry.load().expect("config");
    let codes = |config: &DaemonConfig, local: &LocalOwner| {
        device_doctor_issues(config, &setup.state_root, &vault, local)
            .into_iter()
            .map(|issue| (issue.code.unwrap_or_default(), issue.message))
            .collect::<Vec<_>>()
    };
    // Not the sender, but the owner of a route that produces reminders.
    let issues = codes(&config, &|owner| owner == "citadel");
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].0, "notify-no-channel");
    assert!(
        issues[0].1.contains("[notifications.home_assistant]"),
        "{}",
        issues[0].1
    );
    assert!(codes(&config, &|_| false).is_empty());

    let config = with_home_assistant(config, "http://127.0.0.1:9", "VULCAN_TEST_NOTIFY_HA_DOCTOR");
    let outbox = Outbox::open(&setup.state_root).expect("outbox");
    outbox
        .set_state(
            home_assistant::LISTENER_STATE,
            &serde_json::to_string(&home_assistant::ListenerState {
                connected: false,
                since_ms: 1,
                last_error: Some("connection refused".to_string()),
            })
            .expect("json"),
        )
        .expect("state");
    let issues = codes(&config, &|owner| owner == "citadel");
    assert_eq!(
        issues
            .iter()
            .map(|(code, _)| code.as_str())
            .collect::<Vec<_>>(),
        ["notify-presses-unheard"]
    );
}
