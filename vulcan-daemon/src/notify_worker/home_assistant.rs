//! The return path of Home Assistant buttons (design §5.2): a thread holds
//! the websocket to HA and turns each press into the action its token
//! stands for.
//!
//! A press counts only when its token resolves, was issued for the Home
//! Assistant channel, and the pressing app's owner (`context.user_id`) is
//! one of the person's `home_assistant_users`: HA automations, admins and
//! clients can fire the same event, and tokens appear on HA's event bus.
//! Replayed presses are harmless: first answer wins, and tokens expire when
//! their record settles.

use super::{log_failure, person_config};
use crate::registry::{DaemonConfig, WikiRegistry};
use crate::shutdown::ShutdownSignal;
use crate::worker_gate::HostedWorkerGate;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use vulcan_app::hub::AnswerInput;
use vulcan_app::notify::home_assistant::{listen, ActionPress, HomeAssistantChannel, ListenEvent};
use vulcan_app::notify::hub::MuteKind;
use vulcan_app::notify::outbox::{Outbox, ResolvedAction};
use vulcan_app::notify::{action_token, ActionTarget, NotificationAction, PermissionAnswer};

/// Where the listener's state is kept in the outbox, for `notify status`.
pub const LISTENER_STATE: &str = "home_assistant:listener";
/// Where the last press is kept in the outbox, for `notify status`.
pub const LAST_PRESS_STATE: &str = "home_assistant:last_press";

const FIRST_RETRY: Duration = Duration::from_secs(5);
const LONGEST_RETRY: Duration = Duration::from_mins(5);

/// The websocket's state as `vulcan notify status` shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListenerState {
    /// Presses are heard.
    pub connected: bool,
    /// When it last connected or failed.
    pub since_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// The last press as `vulcan notify status` shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastPress {
    pub at_ms: i64,
    /// The person's press acted (or was too late); `false` for a press
    /// by someone else.
    pub accepted: bool,
    pub outcome: String,
}

/// Holds the websocket while the device has `[notifications.home_assistant]`,
/// reconnecting with backoff (5 seconds doubling to 5 minutes), until
/// `stop`. `heard` is up while presses are heard; when it comes up,
/// notifications sent without their buttons meanwhile are sent again.
pub fn run_listener(
    registry: &WikiRegistry,
    state_root: &Path,
    gate: Option<&HostedWorkerGate>,
    stop: &ShutdownSignal,
    heard: &AtomicBool,
) {
    let outbox = match Outbox::open(state_root) {
        Ok(outbox) => outbox,
        Err(error) => {
            log_failure("home_assistant", &error.to_string());
            return;
        }
    };
    let mut retry = FIRST_RETRY;
    while !stop.is_cancelled() {
        let Some(config) = registry
            .poll()
            .ok()
            .filter(|config| config.notifications.home_assistant.is_some())
        else {
            if stop.wait_timeout(LONGEST_RETRY) {
                return;
            }
            continue;
        };
        let Some(channel_config) = config.notifications.home_assistant.clone() else {
            continue;
        };
        let channel = HomeAssistantChannel::new(channel_config.clone());
        let result = listen(&channel_config, &|| stop.is_cancelled(), &mut |event| {
            let now = vulcan_core::current_utc_timestamp_ms();
            match event {
                ListenEvent::Connected => {
                    heard.store(true, Ordering::SeqCst);
                    retry = FIRST_RETRY;
                    save(
                        &outbox,
                        LISTENER_STATE,
                        &ListenerState {
                            connected: true,
                            since_ms: now,
                            last_error: None,
                        },
                    );
                    eprintln!("level=info event=home_assistant_listening");
                    match outbox.requeue_withheld("home_assistant", now) {
                        Ok(0) => {}
                        Ok(count) => eprintln!(
                            "level=info event=home_assistant_resend count={count} reason=buttons_withheld"
                        ),
                        Err(error) => log_failure("outbox", &error.to_string()),
                    }
                }
                ListenEvent::Press(press) => {
                    let registry_config = registry.poll().unwrap_or_else(|_| config.clone());
                    handle_press(&outbox, &registry_config, gate, &channel, &press, now);
                }
            }
        });
        heard.store(false, Ordering::SeqCst);
        let error = match result {
            Ok(()) => return,
            Err(error) => error,
        };
        save(
            &outbox,
            LISTENER_STATE,
            &ListenerState {
                connected: false,
                since_ms: vulcan_core::current_utc_timestamp_ms(),
                last_error: Some(error.to_string()),
            },
        );
        log_failure("home_assistant", &format!("websocket: {error}"));
        let wait = if error.is_retryable() {
            retry
        } else {
            LONGEST_RETRY
        };
        retry = (retry * 2).min(LONGEST_RETRY);
        if stop.wait_timeout(wait) {
            return;
        }
    }
}

fn save<T: Serialize>(outbox: &Outbox, key: &str, value: &T) {
    if let Ok(value) = serde_json::to_string(value) {
        if let Err(error) = outbox.set_state(key, &value) {
            log_failure("outbox", &error.to_string());
        }
    }
}

/// Acts on one press. Presses of other notifications (actions that are not
/// tokens, or unknown tokens) are ignored quietly; a press by someone who
/// is not the person is ignored and logged.
pub fn handle_press(
    outbox: &Outbox,
    config: &DaemonConfig,
    gate: Option<&HostedWorkerGate>,
    channel: &HomeAssistantChannel,
    press: &ActionPress,
    now: i64,
) {
    let Some(token) = action_token(&press.action) else {
        return;
    };
    let resolved = match outbox.resolve_token(&token, now) {
        Ok(Some(resolved)) => resolved,
        Ok(None) => return,
        Err(error) => {
            log_failure("outbox", &error.to_string());
            return;
        }
    };
    let record = &resolved.notification;
    let person = person_config(config, &record.vault, &resolved.person);
    let allowed = resolved.channel == "home_assistant"
        && person.as_ref().is_some_and(|person| {
            press
                .user_id
                .as_ref()
                .is_some_and(|user| person.home_assistant_users.contains(user))
        });
    if !allowed {
        // The pressing user is kept in the outbox for `notify status`, not
        // logged.
        eprintln!(
            "level=warning event=home_assistant_press_ignored notification={}; the press is not \
             from one of the person's home_assistant_users",
            record.id
        );
        save(
            outbox,
            LAST_PRESS_STATE,
            &LastPress {
                at_ms: now,
                accepted: false,
                outcome: format!(
                    "ignored a press by HA user `{}`, not one of `{}`'s home_assistant_users",
                    press.user_id.as_deref().unwrap_or("none"),
                    resolved.person
                ),
            },
        );
        return;
    }
    let outcome = act(
        outbox,
        config,
        gate,
        channel.config().allow_permission,
        &resolved,
        press.reply_text.as_deref(),
        now,
    );
    eprintln!(
        "level=info event=home_assistant_press notification={} action={} outcome={:?}",
        record.id,
        resolved.action.label(),
        outcome
            .as_ref()
            .map_or_else(String::as_str, |done| done.message.as_str())
    );
    let (message, tell) = match &outcome {
        Ok(done) => (done.message.clone(), done.tell),
        Err(error) => (error.clone(), true),
    };
    save(
        outbox,
        LAST_PRESS_STATE,
        &LastPress {
            at_ms: now,
            accepted: true,
            outcome: message.clone(),
        },
    );
    // Android dismisses a notification when a button is pressed; tell the
    // person what became of it where the outcome is not plain from the
    // notification going away.
    if tell {
        for service in person.map_or_else(Vec::new, |person| person.home_assistant) {
            if let Err(error) = channel.send_outcome(
                &service,
                &record.id,
                &record.vault,
                &record.subject,
                &message,
            ) {
                log_failure("home_assistant", &error.to_string());
            }
        }
    }
}

/// What a press did.
struct Done {
    message: String,
    /// Show the outcome on the phone, replacing the notification.
    tell: bool,
}

/// Runs the action a resolved token stands for. A settled record is too
/// late: first answer wins. Hub asks are answered as the person through
/// `via = home_assistant`, which the hub checks as it checks any answer;
/// Allow on a permission ask counts only while this device opts in
/// (`allow_permission`), whenever its button was sent.
#[allow(clippy::too_many_lines)]
fn act(
    outbox: &Outbox,
    config: &DaemonConfig,
    gate: Option<&HostedWorkerGate>,
    allow_permission: bool,
    resolved: &ResolvedAction,
    reply_text: Option<&str>,
    now: i64,
) -> Result<Done, String> {
    let record = &resolved.notification;
    if resolved.settled {
        return Err("This is no longer open.".to_string());
    }
    match (&record.target, &resolved.action) {
        (_, NotificationAction::Acknowledge) => settle(outbox, &record.id, now).map(|()| Done {
            message: "Acknowledged.".to_string(),
            tell: false,
        }),
        // A sample's buttons answer only themselves.
        (Some(ActionTarget::Reminder { occurrence }), action) => {
            let registration = config
                .vaults
                .iter()
                .find(|registration| registration.id.as_str() == record.vault)
                .ok_or_else(|| format!("Vault {} is not registered here.", record.vault))?;
            let message = super::reminders::run_reminder_press(
                registration,
                gate,
                occurrence,
                action,
                reply_text,
                now,
            )?;
            // The task changed elsewhere: say so; otherwise the reminder
            // going away is the answer.
            let tell = message.contains("nothing was done");
            outbox
                .settle(
                    &super::reminders::reminder_key(&record.vault, occurrence),
                    now,
                )
                .and_then(|_| {
                    outbox.resolve_reminder(&resolved.person, &record.vault, occurrence, now)
                })
                .map_err(|error| error.to_string())?;
            Ok(Done { message, tell })
        }
        (Some(ActionTarget::Ask { ask, .. }), action) => {
            let input = match action {
                NotificationAction::Answer {
                    permission: Some(PermissionAnswer::Allow),
                    ..
                } if !allow_permission => {
                    return Err("Allow from Home Assistant is not enabled on this device \
                         (allow_permission); answer in the web app."
                        .to_string())
                }
                NotificationAction::Answer { choice, .. } => AnswerInput {
                    choice: Some(choice.clone()),
                    text: None,
                },
                NotificationAction::Reply => AnswerInput {
                    choice: None,
                    text: Some(typed(reply_text)?),
                },
                other => {
                    return Err(format!("{} does not answer an ask.", other.label()));
                }
            };
            let press = hub_press(config, record, &resolved.person)?;
            press.answer(outbox, ask, &input, now).map(|message| Done {
                message,
                tell: false,
            })
        }
        (
            Some(ActionTarget::Post {
                thread,
                post,
                thread_title,
                sender,
                sender_label,
            }),
            action,
        ) => {
            let message =
                match action {
                    NotificationAction::Reply => hub_press(config, record, &resolved.person)?
                        .reply(thread, post, &typed(reply_text)?, now)?,
                    NotificationAction::MuteThread => super::hub::mute(
                        outbox,
                        &resolved.person,
                        &record.vault,
                        MuteKind::Thread,
                        thread,
                        thread_title,
                        now,
                    )?,
                    NotificationAction::MuteSender => super::hub::mute(
                        outbox,
                        &resolved.person,
                        &record.vault,
                        MuteKind::Sender,
                        sender,
                        sender_label,
                        now,
                    )?,
                    other => return Err(format!("{} does not act on a post.", other.label())),
                };
            settle(outbox, &record.id, now)?;
            // A mute leaves nothing to see: say it took.
            let tell = !matches!(action, NotificationAction::Reply);
            Ok(Done { message, tell })
        }
        (Some(ActionTarget::Test), action) => Ok(Done {
            message: format!("Test press received: {}.", action.label()),
            tell: true,
        }),
        (_, action) => Err(format!(
            "{} cannot be done from Home Assistant yet.",
            action.label()
        )),
    }
}

/// The person's hub in the record's vault.
fn hub_press<'a>(
    config: &'a DaemonConfig,
    record: &vulcan_app::notify::Notification,
    person: &'a str,
) -> Result<super::hub::HubPress<'a>, String> {
    let registration = config
        .vaults
        .iter()
        .find(|registration| registration.id.as_str() == record.vault)
        .ok_or_else(|| format!("Vault {} is not registered here.", record.vault))?;
    Ok(super::hub::HubPress {
        registration,
        person,
    })
}

/// The text typed with a press, which a reply needs.
fn typed(reply_text: Option<&str>) -> Result<String, String> {
    reply_text
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "Nothing was typed, so nothing was posted.".to_string())
}

fn settle(outbox: &Outbox, id: &str, now: i64) -> Result<(), String> {
    outbox
        .settle_record(id, now)
        .map(|_| ())
        .map_err(|error| error.to_string())
}
