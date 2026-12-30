//! The Home Assistant channel (design §7): companion-app push through
//! `notify.<service>` over HA's REST API, with actionable buttons whose
//! presses come back over HA's websocket API ([`listen`]).
//!
//! The token is an admin long-lived token (only admins may subscribe to
//! `mobile_app_notification_action`), read from the environment variable
//! `token_env` names, never from configuration.

use super::{
    Capabilities, ChannelRef, DeliveryError, Notification, NotificationAction, NotificationDetail,
    NotificationLevel, NotifyChannel, PermissionAnswer, Rendered,
};
use crate::notify::render::header_text;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::time::Duration;

mod listen;
pub use listen::{listen, ActionPress, ListenEvent, ACTION_EVENT};

const DEFAULT_TOKEN_ENV: &str = "VULCAN_HA_TOKEN";
const DEFAULT_TIMEOUT_SECONDS: u64 = 30;
/// Android shows three buttons at most.
pub const MAX_ACTIONS: usize = 3;
/// The Android notification channel of `alert` records, which the person
/// may let through Do Not Disturb.
pub const ALERT_CHANNEL: &str = "vulcan-alert";
/// The Android notification channel of silent records.
pub const SILENT_CHANNEL: &str = "vulcan-silent";

/// Messages the companion apps treat as commands rather than text.
const COMPANION_COMMANDS: &[&str] = &[
    "clear_badge",
    "clear_notification",
    "remove_channel",
    "request_location_update",
    "tts",
    "update_complications",
    "update_widgets",
];

/// `[notifications.home_assistant]` in a sending device's `daemon.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HomeAssistantChannelConfig {
    /// Home Assistant's base URL, such as `https://ha.example.org`; `http`
    /// only for a loopback host.
    pub url: String,
    /// The environment variable holding an admin long-lived access token;
    /// never the token.
    #[serde(default = "default_token_env")]
    pub token_env: String,
    #[serde(
        default = "default_timeout_seconds",
        skip_serializing_if = "is_default_timeout_seconds"
    )]
    pub timeout_seconds: u64,
    /// Offer Allow on permission asks, pressable only on an unlocked
    /// device. Off (the default), permission asks carry Deny and Open.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_permission: bool,
}

fn default_token_env() -> String {
    DEFAULT_TOKEN_ENV.to_string()
}
const fn default_timeout_seconds() -> u64 {
    DEFAULT_TIMEOUT_SECONDS
}
#[allow(clippy::trivially_copy_pass_by_ref)] // serde skip_serializing_if requires &Self.
const fn is_default_timeout_seconds(value: &u64) -> bool {
    *value == DEFAULT_TIMEOUT_SECONDS
}

impl HomeAssistantChannelConfig {
    /// The checks that need no environment, run when `daemon.toml` loads:
    /// an `https` URL (or `http` on loopback) and a variable name for the
    /// token.
    pub fn validate(&self) -> Result<(), String> {
        let url = url::Url::parse(&self.url)
            .map_err(|error| format!("`url = \"{}\"` is not a URL: {error}", self.url))?;
        let host = url.host_str().unwrap_or_default();
        match url.scheme() {
            "https" if !host.is_empty() => {}
            "http" if is_loopback(host) => {}
            "http" => {
                return Err(format!(
                    "`url = \"{}\"` must use https (http only for a loopback host)",
                    self.url
                ))
            }
            _ => return Err(format!("`url = \"{}\"` is not an https URL", self.url)),
        }
        if url.query().is_some() || url.fragment().is_some() {
            return Err(format!(
                "`url = \"{}\"` must not have a query or fragment",
                self.url
            ));
        }
        if self.token_env.is_empty()
            || !self
                .token_env
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        {
            return Err(format!(
                "`token_env = \"{}\"` must name an environment variable",
                self.token_env
            ));
        }
        Ok(())
    }

    /// The access token, from the environment.
    pub fn token(&self) -> Result<String, DeliveryError> {
        std::env::var(&self.token_env)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(|value| value.trim().to_string())
            .ok_or_else(|| {
                DeliveryError::Configuration(format!(
                    "`token_env` names `{}`, which is not set in the daemon's environment",
                    self.token_env
                ))
            })
    }

    /// The settings and the token as this process sees them.
    pub fn check(&self) -> Result<(), DeliveryError> {
        self.validate().map_err(DeliveryError::Configuration)?;
        self.token().map(|_| ())
    }

    /// The base URL without a trailing slash.
    #[must_use]
    pub fn base(&self) -> &str {
        self.url.trim_end_matches('/')
    }

    /// The URL of HA's websocket API.
    #[must_use]
    pub fn websocket_url(&self) -> String {
        let base = self.base();
        let base = base
            .strip_prefix("https://")
            .map(|rest| format!("wss://{rest}"))
            .or_else(|| {
                base.strip_prefix("http://")
                    .map(|rest| format!("ws://{rest}"))
            })
            .unwrap_or_else(|| base.to_string());
        format!("{base}/api/websocket")
    }
}

fn is_loopback(host: &str) -> bool {
    host == "localhost"
        || host
            .trim_matches(|ch| ch == '[' || ch == ']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

/// The buttons a record shows on Home Assistant (design §5.2, §5.4, §7.1):
/// Allow on a permission ask only with `allow_permission`; only Open while
/// presses cannot be heard (the websocket is down); Open appended when the
/// record has a link, and dropped first when more than three do not fit,
/// since tapping the notification opens the link too.
#[must_use]
pub fn home_assistant_actions(
    record: &Notification,
    allow_permission: bool,
    presses_heard: bool,
) -> Vec<NotificationAction> {
    let mut actions = if presses_heard {
        record
            .actions
            .iter()
            .filter(|action| match action {
                NotificationAction::Answer {
                    permission: Some(PermissionAnswer::Allow),
                    ..
                } => allow_permission,
                NotificationAction::Open => false,
                _ => true,
            })
            .cloned()
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let open = record.link.is_some();
    if open && actions.len() < MAX_ACTIONS {
        actions.push(NotificationAction::Open);
    }
    actions.truncate(MAX_ACTIONS);
    actions
}

/// The body of a `notify.<service>` call for `rendered`.
#[must_use]
pub fn render_home_assistant(rendered: &Rendered<'_>) -> Value {
    let record = rendered.notification;
    let vault = header_text(&record.vault);
    let kind = record.kind.label();
    let subject = header_text(&record.subject);
    let (title, message) = match rendered.detail {
        NotificationDetail::Full => {
            let summary = header_text(&record.summary);
            let message = if summary.is_empty() {
                subject.clone()
            } else {
                summary
            };
            (subject, message)
        }
        NotificationDetail::Title => (format!("{kind} · {vault}"), subject),
        NotificationDetail::Minimal => ("Vulcan".to_string(), format!("{kind} · {vault}")),
    };
    let mut data = Map::new();
    data.insert("tag".to_string(), json!(record.id));
    data.insert("group".to_string(), json!(vault));
    if let Some(link) = &record.link {
        data.insert("clickAction".to_string(), json!(link));
        data.insert("url".to_string(), json!(link));
    }
    let actions = rendered
        .actions
        .iter()
        .filter_map(|action| {
            let mut button = Map::new();
            if let Some(token) = &action.token {
                button.insert("action".to_string(), json!(token));
            } else {
                button.insert("action".to_string(), json!("URI"));
                button.insert("uri".to_string(), json!(record.link.as_ref()?));
            }
            button.insert("title".to_string(), json!(header_text(&action.label)));
            if action.text_input {
                button.insert("behavior".to_string(), json!("textInput"));
            }
            if action.authentication_required {
                button.insert("authenticationRequired".to_string(), json!(true));
            }
            Some(Value::Object(button))
        })
        .collect::<Vec<_>>();
    if !actions.is_empty() {
        data.insert("actions".to_string(), Value::Array(actions));
    }
    let silent = record.level == NotificationLevel::Silent
        || (rendered.quiet && record.level != NotificationLevel::Alert);
    if record.level == NotificationLevel::Alert {
        data.insert("priority".to_string(), json!("high"));
        data.insert("ttl".to_string(), json!(0));
        data.insert("channel".to_string(), json!(ALERT_CHANNEL));
        data.insert(
            "push".to_string(),
            json!({ "interruption-level": "time-sensitive" }),
        );
    } else if silent {
        data.insert("channel".to_string(), json!(SILENT_CHANNEL));
        data.insert("importance".to_string(), json!("low"));
        data.insert(
            "push".to_string(),
            json!({ "interruption-level": "passive" }),
        );
    }
    json!({
        "title": title,
        "message": not_a_command(&message),
        "data": Value::Object(data),
    })
}

/// `message`, prefixed when the companion app would take it for a command
/// (`clear_notification`, `command_…`).
fn not_a_command(message: &str) -> String {
    let lower = message.trim().to_ascii_lowercase();
    if COMPANION_COMMANDS.contains(&lower.as_str()) || lower.starts_with("command_") {
        format!("Vulcan: {message}")
    } else {
        message.to_string()
    }
}

/// Sends through one Home Assistant.
pub struct HomeAssistantChannel {
    config: HomeAssistantChannelConfig,
    client: reqwest::blocking::Client,
}

impl HomeAssistantChannel {
    #[must_use]
    pub fn new(config: HomeAssistantChannelConfig) -> Self {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(config.timeout_seconds.clamp(1, 300)))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_else(|_| reqwest::blocking::Client::new());
        Self { config, client }
    }

    #[must_use]
    pub fn config(&self) -> &HomeAssistantChannelConfig {
        &self.config
    }

    /// Checks the token against HA's API and returns the `services` HA
    /// does not know in its `notify` domain.
    pub fn probe(&self, services: &[String]) -> Result<Vec<String>, DeliveryError> {
        let token = self.config.check().and_then(|()| self.config.token())?;
        let get = |path: &str| -> Result<Value, DeliveryError> {
            let response = self
                .client
                .get(format!("{}{path}", self.config.base()))
                .bearer_auth(&token)
                .send()
                .map_err(|error| network_error(&error))?;
            let status = response.status();
            if !status.is_success() {
                return Err(status_error(
                    status.as_u16(),
                    &response.text().unwrap_or_default(),
                ));
            }
            response
                .json::<Value>()
                .map_err(|error| DeliveryError::Retryable(format!("Home Assistant: {error}")))
        };
        get("/api/")?;
        let known = get("/api/services")?;
        let notify = known
            .as_array()
            .into_iter()
            .flatten()
            .find(|domain| domain["domain"] == "notify")
            .and_then(|domain| domain["services"].as_object());
        Ok(services
            .iter()
            .filter(|service| !notify.is_some_and(|known| known.contains_key(service.as_str())))
            .cloned()
            .collect())
    }

    /// Calls `notify.<service>` with `body`.
    pub fn call(&self, service: &str, body: &Value) -> Result<(), DeliveryError> {
        if service.is_empty()
            || !service
                .chars()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
        {
            return Err(DeliveryError::Configuration(format!(
                "`{service}` is not a notify service name"
            )));
        }
        let token = self.config.check().and_then(|()| self.config.token())?;
        let response = self
            .client
            .post(format!(
                "{}/api/services/notify/{service}",
                self.config.base()
            ))
            .bearer_auth(token)
            .json(body)
            .send()
            .map_err(|error| network_error(&error))?;
        let status = response.status();
        if status.is_success() {
            Ok(())
        } else {
            let text = response.text().unwrap_or_default();
            Err(match status_error(status.as_u16(), &text) {
                DeliveryError::Configuration(message) if matches!(status.as_u16(), 400 | 404) => {
                    DeliveryError::Configuration(format!("notify.{service}: {message}"))
                }
                other => other,
            })
        }
    }

    /// Replaces the notification `tag` on `service` with a silent one
    /// saying `message`, without buttons: what became of a press.
    pub fn send_outcome(
        &self,
        service: &str,
        tag: &str,
        group: &str,
        title: &str,
        message: &str,
    ) -> Result<(), DeliveryError> {
        self.call(
            service,
            &json!({
                "title": header_text(title),
                "message": not_a_command(&header_text(message)),
                "data": {
                    "tag": tag,
                    "group": header_text(group),
                    "channel": SILENT_CHANNEL,
                    "importance": "low",
                    "push": { "interruption-level": "passive" },
                },
            }),
        )
    }
}

impl NotifyChannel for HomeAssistantChannel {
    fn name(&self) -> &'static str {
        "home_assistant"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            buttons: true,
            text_reply: true,
            clear: true,
        }
    }

    /// Sends to the one notify service in `recipient`; the reference is
    /// `<service>/<tag>`.
    fn send(&self, rendered: &Rendered<'_>) -> Result<ChannelRef, DeliveryError> {
        self.call(rendered.recipient, &render_home_assistant(rendered))?;
        Ok(ChannelRef(format!(
            "{}/{}",
            rendered.recipient, rendered.notification.id
        )))
    }

    fn clear(&self, reference: &ChannelRef) -> Result<(), DeliveryError> {
        let (service, tag) = reference.0.split_once('/').ok_or_else(|| {
            DeliveryError::Configuration(format!("`{}` is not a reference", reference.0))
        })?;
        self.call(
            service,
            &json!({ "message": "clear_notification", "data": { "tag": tag } }),
        )
    }
}

fn network_error(error: &reqwest::Error) -> DeliveryError {
    DeliveryError::Retryable(format!("Home Assistant unreachable: {error}"))
}

/// A refused call: 401 and 403 are the token, 400 and 404 an unknown
/// service or bad data (configuration); 429 (the companion push cap) and
/// 5xx are retried.
fn status_error(status: u16, body: &str) -> DeliveryError {
    let detail = body.trim().chars().take(200).collect::<String>();
    let message = if detail.is_empty() {
        format!("Home Assistant answered {status}")
    } else {
        format!("Home Assistant answered {status}: {detail}")
    };
    match status {
        429 | 500..=599 => DeliveryError::Retryable(message),
        401 | 403 => DeliveryError::Configuration(format!("{message} (is the token valid?)")),
        _ => DeliveryError::Configuration(message),
    }
}

#[cfg(test)]
mod tests;
