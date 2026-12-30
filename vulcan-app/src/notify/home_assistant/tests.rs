use super::*;
use crate::notify::{ChannelAction, NotificationKind};
use vulcan_test_support::home_assistant::HomeAssistantStandIn;

fn config(url: &str, token_env: &str) -> HomeAssistantChannelConfig {
    HomeAssistantChannelConfig {
        url: url.to_string(),
        token_env: token_env.to_string(),
        timeout_seconds: 5,
        allow_permission: false,
    }
}

fn record(level: NotificationLevel) -> Notification {
    Notification::new(
        NotificationKind::Ask,
        level,
        "eric",
        "grimoire",
        "ask:1",
        "May I push?\u{202e}",
        "The agent wants to push to main.\n\nDetails follow.",
    )
    .linking(Some("https://hub.example/app/grimoire/".to_string()))
}

fn permission_ask() -> Notification {
    record(NotificationLevel::Notify).acting(
        crate::notify::ActionTarget::Test,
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
        ],
    )
}

fn rendered<'a>(
    record: &'a Notification,
    detail: NotificationDetail,
    quiet: bool,
    actions: &'a [ChannelAction],
) -> Rendered<'a> {
    Rendered {
        notification: record,
        detail,
        quiet,
        recipient: "mobile_app_pixel",
        follows_thread: false,
        actions,
        fallback: false,
    }
}

/// A fresh token for the stand-in, never a literal.
fn test_token() -> String {
    ulid::Ulid::new().to_string()
}

#[test]
fn the_url_must_be_https_except_on_loopback() {
    assert!(config("https://ha.example.org", "VULCAN_HA_TOKEN")
        .validate()
        .is_ok());
    assert!(config("http://127.0.0.1:8123/", "VULCAN_HA_TOKEN")
        .validate()
        .is_ok());
    assert!(config("http://ha.example.org", "VULCAN_HA_TOKEN")
        .validate()
        .unwrap_err()
        .contains("https"));
    assert!(config("ftp://ha.example.org", "VULCAN_HA_TOKEN")
        .validate()
        .is_err());
    assert!(config("https://ha.example.org", "not a variable")
        .validate()
        .is_err());
    let parsed: HomeAssistantChannelConfig =
        toml::from_str("url = \"https://ha.example.org/\"").expect("parses");
    assert_eq!(parsed.token_env, "VULCAN_HA_TOKEN");
    assert!(!parsed.allow_permission);
    assert_eq!(parsed.websocket_url(), "wss://ha.example.org/api/websocket");
    assert_eq!(
        config("http://127.0.0.1:8123", "X").websocket_url(),
        "ws://127.0.0.1:8123/api/websocket"
    );
}

#[test]
fn permission_asks_offer_deny_and_open_unless_allow_is_opted_in() {
    let ask = permission_ask();
    let labels = |actions: Vec<NotificationAction>| {
        actions
            .iter()
            .map(NotificationAction::label)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        labels(home_assistant_actions(&ask, false, true)),
        ["Deny", "Open"]
    );
    assert_eq!(
        labels(home_assistant_actions(&ask, true, true)),
        ["Allow", "Deny", "Open"]
    );
    // While presses cannot be heard, only Open.
    assert_eq!(labels(home_assistant_actions(&ask, true, false)), ["Open"]);
    // Four buttons do not fit: Open goes first.
    let reminder = record(NotificationLevel::Notify).acting(
        crate::notify::ActionTarget::Test,
        vec![
            NotificationAction::Done,
            NotificationAction::Snooze {
                option: "1h".to_string(),
            },
            NotificationAction::Snooze {
                option: "tomorrow".to_string(),
            },
            NotificationAction::Later,
        ],
    );
    assert_eq!(
        labels(home_assistant_actions(&reminder, false, true)),
        ["Done", "Snooze 1h", "Tomorrow"]
    );
}

#[test]
fn payloads_carry_the_tag_link_level_and_buttons() {
    let ask = record(NotificationLevel::Notify);
    let actions = [
        ChannelAction {
            label: "Allow".to_string(),
            token: Some("t1".to_string()),
            text_input: false,
            authentication_required: true,
        },
        ChannelAction {
            label: "Later…".to_string(),
            token: Some("t2".to_string()),
            text_input: true,
            authentication_required: false,
        },
        ChannelAction {
            label: "Open".to_string(),
            token: None,
            text_input: false,
            authentication_required: false,
        },
    ];
    let body = render_home_assistant(&rendered(&ask, NotificationDetail::Title, false, &actions));
    assert_eq!(body["title"], "Ask · grimoire");
    assert_eq!(body["message"], "May I push?");
    assert_eq!(body["data"]["tag"], ask.id.as_str());
    assert_eq!(body["data"]["group"], "grimoire");
    assert_eq!(
        body["data"]["clickAction"],
        "https://hub.example/app/grimoire/"
    );
    assert_eq!(body["data"]["url"], "https://hub.example/app/grimoire/");
    assert_eq!(
        body["data"]["actions"],
        json!([
            { "action": "t1", "title": "Allow", "authenticationRequired": true },
            { "action": "t2", "title": "Later…", "behavior": "textInput" },
            { "action": "URI", "title": "Open", "uri": "https://hub.example/app/grimoire/" },
        ])
    );
    assert!(body["data"].get("channel").is_none());

    let full = render_home_assistant(&rendered(&ask, NotificationDetail::Full, false, &[]));
    assert_eq!(full["title"], "May I push?");
    assert_eq!(full["message"], "The agent wants to push to main.");
    assert!(full["data"].get("actions").is_none());
    let minimal = render_home_assistant(&rendered(&ask, NotificationDetail::Minimal, false, &[]));
    assert_eq!(minimal["message"], "Ask · grimoire");

    let alert = record(NotificationLevel::Alert);
    let alert = render_home_assistant(&rendered(&alert, NotificationDetail::Title, true, &[]));
    assert_eq!(alert["data"]["priority"], "high");
    assert_eq!(alert["data"]["ttl"], 0);
    assert_eq!(alert["data"]["channel"], ALERT_CHANNEL);
    assert_eq!(
        alert["data"]["push"]["interruption-level"],
        "time-sensitive"
    );
    let quiet = render_home_assistant(&rendered(&ask, NotificationDetail::Title, true, &[]));
    assert_eq!(quiet["data"]["channel"], SILENT_CHANNEL);
    assert_eq!(quiet["data"]["push"]["interruption-level"], "passive");

    let mut command = record(NotificationLevel::Notify);
    command.subject = "clear_notification".to_string();
    let body = render_home_assistant(&rendered(&command, NotificationDetail::Title, false, &[]));
    assert_eq!(body["message"], "Vulcan: clear_notification");
    command.subject = "COMMAND_DND".to_string();
    let body = render_home_assistant(&rendered(&command, NotificationDetail::Title, false, &[]));
    assert_eq!(body["message"], "Vulcan: COMMAND_DND");
}

#[test]
fn the_channel_sends_clears_and_classifies_failures() {
    let token = test_token();
    let ha = HomeAssistantStandIn::start(&token, &["mobile_app_pixel"]);
    std::env::set_var("VULCAN_TEST_HA_TOKEN_SEND", &token);
    let channel = HomeAssistantChannel::new(config(&ha.url(), "VULCAN_TEST_HA_TOKEN_SEND"));
    assert_eq!(
        channel
            .probe(&[
                "mobile_app_pixel".to_string(),
                "mobile_app_gone".to_string()
            ])
            .expect("probe"),
        ["mobile_app_gone"]
    );
    let ask = record(NotificationLevel::Notify);
    let reference = channel
        .send(&rendered(&ask, NotificationDetail::Title, false, &[]))
        .expect("sent");
    assert_eq!(reference.0, format!("mobile_app_pixel/{}", ask.id));
    channel.clear(&reference).expect("cleared");
    channel
        .send_outcome("mobile_app_pixel", &ask.id, "grimoire", "Reminder", "Done.")
        .expect("outcome");
    let calls = ha.calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].body["data"]["tag"], ask.id.as_str());
    assert_eq!(calls[1].body["message"], "clear_notification");
    assert_eq!(calls[1].body["data"]["tag"], ask.id.as_str());
    assert_eq!(calls[2].body["message"], "Done.");
    assert_eq!(calls[2].body["data"]["channel"], SILENT_CHANNEL);

    let mut unknown = rendered(&ask, NotificationDetail::Title, false, &[]);
    unknown.recipient = "mobile_app_gone";
    let error = channel.send(&unknown).expect_err("unknown service");
    assert!(!error.is_retryable(), "{error}");
    assert!(
        error.message().contains("notify.mobile_app_gone"),
        "{error}"
    );
    ha.set_status(Some(500));
    assert!(channel
        .send(&rendered(&ask, NotificationDetail::Title, false, &[]))
        .expect_err("server error")
        .is_retryable());
    ha.set_status(Some(429));
    assert!(channel
        .send(&rendered(&ask, NotificationDetail::Title, false, &[]))
        .expect_err("push cap")
        .is_retryable());
    ha.set_status(None);

    std::env::set_var("VULCAN_TEST_HA_TOKEN_WRONG", test_token());
    let wrong = HomeAssistantChannel::new(config(&ha.url(), "VULCAN_TEST_HA_TOKEN_WRONG"));
    let error = wrong
        .send(&rendered(&ask, NotificationDetail::Title, false, &[]))
        .expect_err("refused");
    assert!(!error.is_retryable(), "{error}");
    assert!(wrong.probe(&[]).is_err());
    let unset = HomeAssistantChannel::new(config(&ha.url(), "VULCAN_TEST_HA_TOKEN_UNSET"));
    assert!(unset
        .probe(&[])
        .expect_err("no token")
        .message()
        .contains("VULCAN_TEST_HA_TOKEN_UNSET"));
    let closed =
        HomeAssistantChannel::new(config("http://127.0.0.1:9", "VULCAN_TEST_HA_TOKEN_SEND"));
    assert!(closed
        .send(&rendered(&ask, NotificationDetail::Title, false, &[]))
        .expect_err("unreachable")
        .is_retryable());
}
