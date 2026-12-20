//! `/post`, `/inbox` and `/hub`, their buttons and their `ForceReply`
//! prompts (`docs/specs/chat-interface.md` §4.2–4.4, §5.3). The replies
//! are built by `vulcan_app::chat::hub` over the shared hub views; this
//! module resolves the person, calls the hub and sends.

use vulcan_app::chat::hub as chat_hub;
use vulcan_app::chat::{ChatAction, ChatButton, ChatReply, ChatReplyTarget};
use vulcan_app::hub::{views, Hub, HubCaller};
use vulcan_core::{load_vault_config, HubAccess, VaultPaths};

use super::hub::hub_caller;
use super::{sanitize_error, Bot, CALLBACK_PREFIX, PLATFORM};
use crate::registry::{DaemonBotUser, WikiRegistration};
use crate::telegram_api::{InlineButton, TelegramCallbackQuery};

/// How long a mute lasts.
const MUTE_MS: i64 = 7 * 24 * 60 * 60 * 1_000;

const NOT_A_PERSON: &str =
    "You are not a hub person on this bot; the device owner maps you with --hub-human.";

/// The person's hub in one vault.
pub(super) struct HubContext {
    wiki: WikiRegistration,
    pub(super) hub: Hub,
    pub(super) caller: HubCaller,
}

impl HubContext {
    fn vault(&self) -> &str {
        self.wiki.id.as_str()
    }

    fn require_post(&self) -> Result<(), String> {
        if self.caller.access.access < HubAccess::Post {
            return Err(format!(
                "Your profile may not post in the hub of {}.",
                self.vault()
            ));
        }
        Ok(())
    }
}

impl HubContext {
    /// The vault's directory.
    pub(super) fn wiki_path(&self) -> std::path::PathBuf {
        self.wiki.path.clone()
    }
}

impl Bot<'_> {
    pub(super) fn hub_context(
        &self,
        user: &DaemonBotUser,
        vault: &str,
    ) -> Result<HubContext, String> {
        let human = user
            .hub_human
            .as_deref()
            .ok_or_else(|| NOT_A_PERSON.to_string())?;
        let wiki = self.user_vault(user, vault)?;
        let paths = VaultPaths::new(&wiki.path);
        let config = load_vault_config(&paths).config.hub;
        if !config.enabled {
            return Err(format!("Vault {vault} has no hub."));
        }
        let caller = hub_caller(&paths, &config, &wiki, user, human)?;
        let hub = Hub::open(&paths, &config).map_err(|error| error.to_string())?;
        Ok(HubContext { wiki, hub, caller })
    }

    fn active_hub(&self, user: &DaemonBotUser, chat_id: i64) -> Result<HubContext, String> {
        let (_, vault) = self.active_vault(user, chat_id)?;
        self.hub_context(user, &vault)
    }

    fn send_hub_reply(
        &mut self,
        chat_id: i64,
        vault: Option<&str>,
        result: Result<ChatReply, String>,
    ) {
        match result {
            Ok(reply) => self.send_reply(chat_id, vault, &reply),
            Err(error) => self.send_reply(chat_id, None, &ChatReply::text(error)),
        }
    }

    /// `/post [address] [text]` in the chat's active vault.
    pub(super) fn hub_post_command(
        &mut self,
        user: &DaemonBotUser,
        chat_id: i64,
        message_id: i64,
        address: Option<&str>,
        text: &str,
    ) {
        let context = match self.active_hub(user, chat_id) {
            Ok(context) => context,
            Err(error) => return self.send_reply(chat_id, None, &ChatReply::text(error)),
        };
        if let Err(error) = context.require_post() {
            return self.send_reply(chat_id, None, &ChatReply::text(error));
        }
        let addresses = context.hub.addresses(&context.caller);
        let vault = context.vault().to_string();
        let Some(typed) = address else {
            let reply = chat_hub::addresses_reply(&vault, &addresses);
            return self.send_reply(chat_id, Some(&vault), &reply);
        };
        let address = match chat_hub::resolve_address(typed, &addresses) {
            Ok(address) => address,
            Err(error) => return self.send_reply(chat_id, None, &ChatReply::text(error)),
        };
        if text.trim().is_empty() {
            return self.prompt_compose(chat_id, &vault, &address);
        }
        self.post_to_address(&context, chat_id, Some(message_id), &address, text);
    }

    /// A `ForceReply` prompt for a message to `address`; only a reply to it
    /// posts.
    fn prompt_compose(&mut self, chat_id: i64, vault: &str, address: &str) {
        let (question, placeholder) = chat_hub::compose_prompt(vault, address);
        self.send_prompt_with_target(
            chat_id,
            vault,
            &question,
            &placeholder,
            &ChatReplyTarget::HubCompose {
                address: address.to_string(),
            },
        );
    }

    fn send_prompt_with_target(
        &mut self,
        chat_id: i64,
        vault: &str,
        question: &str,
        placeholder: &str,
        target: &ChatReplyTarget,
    ) {
        match self.client.send_prompt(chat_id, question, placeholder) {
            Ok(prompt) => {
                if let Err(error) = self.state.set_reply_target(
                    PLATFORM,
                    chat_id,
                    prompt.message_id,
                    vault,
                    target,
                    vulcan_core::current_utc_timestamp_ms(),
                ) {
                    self.status.last_error = Some(format!("reply state: {error}"));
                }
            }
            Err(error) => self.status.last_error = Some(error.to_string()),
        }
    }

    /// Starts a thread to `address` with the person's text, confirming with
    /// a message whose replies continue the thread.
    fn post_to_address(
        &mut self,
        context: &HubContext,
        chat_id: i64,
        message_id: Option<i64>,
        address: &str,
        text: &str,
    ) {
        let vault = context.vault().to_string();
        let Some(request) = chat_hub::post_request(address, text) else {
            return self.prompt_compose(chat_id, &vault, address);
        };
        let result = context
            .hub
            .post(&context.caller, &request, jiff::Timestamp::now())
            .map(|outcome| {
                chat_hub::posted_reply(
                    &vault,
                    address,
                    &outcome.thread.title,
                    &outcome.thread.id,
                    &outcome.post.id,
                )
            })
            .map_err(|error| sanitize_error(&error.to_string(), &context.wiki.path));
        if result.is_ok() {
            if let Some(message_id) = message_id {
                let _ = self.client.set_message_reaction(chat_id, message_id, "👍");
            }
        }
        self.send_hub_reply(chat_id, Some(&vault), result);
    }

    /// A reply to a compose prompt: posts to its address.
    pub(super) fn reply_to_compose(
        &mut self,
        user: &DaemonBotUser,
        chat_id: i64,
        message_id: i64,
        vault: &str,
        address: &str,
        text: &str,
    ) {
        let context = match self
            .hub_context(user, vault)
            .and_then(|context| context.require_post().map(|()| context))
        {
            Ok(context) => context,
            Err(error) => return self.send_reply(chat_id, None, &ChatReply::text(error)),
        };
        self.post_to_address(&context, chat_id, Some(message_id), address, text);
    }

    /// `/inbox`: the person's unread threads in the active vault.
    pub(super) fn hub_inbox_command(&mut self, user: &DaemonBotUser, chat_id: i64) {
        let result = self.active_hub(user, chat_id).and_then(|context| {
            context
                .hub
                .inbox_threads(
                    &context.caller,
                    views::DEFAULT_INBOX_THREADS,
                    jiff::Timestamp::now(),
                )
                .map(|threads| (context.vault().to_string(), threads))
                .map_err(|error| error.to_string())
        });
        match result {
            Ok((vault, threads)) => {
                let reply = chat_hub::inbox_reply(&vault, &threads);
                self.send_reply(chat_id, Some(&vault), &reply);
            }
            Err(error) => self.send_reply(chat_id, None, &ChatReply::text(error)),
        }
    }

    /// `/hub`: one line for each of the person's vaults with a hub.
    pub(super) fn hub_summary_command(&mut self, user: &DaemonBotUser, chat_id: i64) {
        if user.hub_human.is_none() {
            return self.send_reply(chat_id, None, &ChatReply::text(NOT_A_PERSON));
        }
        let mut lines = Vec::new();
        for vault in &user.vaults {
            let Ok(context) = self.hub_context(user, vault.as_str()) else {
                continue;
            };
            if let Ok(summary) = context.hub.summary(&context.caller, jiff::Timestamp::now()) {
                lines.push(chat_hub::summary_line(vault.as_str(), &summary));
            }
        }
        let text = if lines.is_empty() {
            "None of your vaults has a hub you can read.".to_string()
        } else {
            format!(
                "{}\n\n/inbox lists the active vault's unread threads.",
                lines.join("\n")
            )
        };
        self.send_reply(chat_id, None, &ChatReply::text(text));
    }

    /// A hub button: compose, answer, read or mark read.
    pub(super) fn press_hub(
        &mut self,
        user: &DaemonBotUser,
        callback: &TelegramCallbackQuery,
        chat_id: i64,
        vault: &str,
        action: &ChatAction,
    ) {
        let context = match self.hub_context(user, vault) {
            Ok(context) => context,
            Err(error) => {
                let _ = self.client.answer_callback_query(&callback.id, None);
                return self.send_reply(chat_id, None, &ChatReply::text(error));
            }
        };
        let now = jiff::Timestamp::now();
        let mut toast = None;
        match action {
            ChatAction::HubCompose { address } => {
                if let Err(error) = context.require_post() {
                    self.send_reply(chat_id, None, &ChatReply::text(error));
                } else {
                    self.prompt_compose(chat_id, vault, address);
                }
            }
            ChatAction::HubAnswer { thread, post } => {
                match context.require_post().and_then(|()| {
                    context
                        .hub
                        .thread_tail(&context.caller, thread, 1, now)
                        .map_err(|error| error.to_string())
                        .and_then(|tail| {
                            if tail.read_only {
                                Err("You read this thread through the operator view and cannot post in it.".to_string())
                            } else {
                                Ok(tail)
                            }
                        })
                }) {
                    Ok(tail) => {
                        let (question, placeholder) =
                            chat_hub::answer_prompt(vault, &tail.thread.title);
                        self.send_prompt_with_target(
                            chat_id,
                            vault,
                            &question,
                            &placeholder,
                            &ChatReplyTarget::HubPost {
                                thread: thread.clone(),
                                post: post.clone(),
                            },
                        );
                    }
                    Err(error) => self.send_reply(chat_id, None, &ChatReply::text(error)),
                }
            }
            ChatAction::HubRead { thread } => {
                let result = context
                    .hub
                    .thread_tail(&context.caller, thread, views::DEFAULT_TAIL, now)
                    .map(|tail| chat_hub::tail_reply(vault, &tail))
                    .map_err(|error| error.to_string());
                self.send_hub_reply(chat_id, Some(vault), result);
            }
            ChatAction::HubMarkRead { through } => {
                toast = Some(
                    match context.hub.inbox(&context.caller, Some(*through), 1, now) {
                        Ok(page) if page.unread == 0 => "All read.".to_string(),
                        Ok(page) => format!("Marked read; {} still unread.", page.unread),
                        Err(error) => error.to_string(),
                    },
                );
            }
            ChatAction::HubMuteMenu { .. }
            | ChatAction::HubMute { .. }
            | ChatAction::HubUnmute { .. }
            | ChatAction::HubRemindMenu { .. }
            | ChatAction::HubRemind { .. } => {
                toast = self.press_hub_delivery(callback, chat_id, vault, action);
            }
            ChatAction::HubChoose { .. } | ChatAction::HubChooseUndo => {
                toast = self.press_hub_choice(user, callback, chat_id, vault, action);
            }
            ChatAction::HubAskAnswer { .. }
            | ChatAction::HubAskRetract { .. }
            | ChatAction::HubAskSnooze { .. }
            | ChatAction::HubAskResend { .. } => {
                toast = self.press_hub_ask(user, callback, chat_id, vault, action);
            }
            ChatAction::HubVoicePost { .. } | ChatAction::HubVoiceDiscard => {
                self.press_hub_voice(user, callback, chat_id, vault, action);
            }
            _ => {}
        }
        let _ = self
            .client
            .answer_callback_query(&callback.id, toast.as_deref());
    }

    /// The delivery buttons: Mute, Remind me and their menus. Returns the
    /// toast to show.
    fn press_hub_delivery(
        &mut self,
        callback: &TelegramCallbackQuery,
        chat_id: i64,
        vault: &str,
        action: &ChatAction,
    ) -> Option<String> {
        let mut toast = None;
        match action {
            ChatAction::HubMuteMenu {
                thread,
                title,
                sender,
                sender_display,
            } => {
                let reply = mute_menu(thread, title, sender, sender_display);
                self.send_reply(chat_id, Some(vault), &reply);
            }
            ChatAction::HubMute {
                thread,
                sender,
                label,
            } => {
                let (kind, value) = mute_key(thread.as_ref(), sender.as_ref());
                let until = vulcan_core::current_utc_timestamp_ms() + MUTE_MS;
                toast = Some(
                    match self
                        .state
                        .set_hub_mute(PLATFORM, chat_id, vault, kind, value, label, until)
                    {
                        Ok(()) => format!(
                            "Muted for 7 days: {}. /unmute lifts it.",
                            short_label(label)
                        ),
                        Err(error) => error.to_string(),
                    },
                );
            }
            ChatAction::HubUnmute { thread, sender } => {
                let (kind, value) = mute_key(thread.as_ref(), sender.as_ref());
                toast = Some(
                    match self
                        .state
                        .remove_hub_mute(PLATFORM, chat_id, vault, kind, value)
                    {
                        Ok(true) => "Unmuted.".to_string(),
                        Ok(false) => "That mute had already ended.".to_string(),
                        Err(error) => error.to_string(),
                    },
                );
            }
            ChatAction::HubRemindMenu { thread, position } => {
                // The delivered message is the one the button sits on.
                if let Some(message) = &callback.message {
                    let mut reply = ChatReply::text("Send this again…");
                    reply.buttons = [
                        ("In 1 hour", "1h"),
                        ("In 3 hours", "3h"),
                        ("Tomorrow 9:00", "tomorrow"),
                    ]
                    .into_iter()
                    .map(|(label, delay)| ChatButton {
                        label: label.to_string(),
                        action: ChatAction::HubRemind {
                            thread: thread.clone(),
                            position: *position,
                            message_id: message.message_id,
                            delay: delay.to_string(),
                        },
                    })
                    .collect();
                    self.send_reply(chat_id, Some(vault), &reply);
                }
            }
            ChatAction::HubRemind {
                thread,
                position,
                message_id,
                delay,
            } => {
                toast = Some(self.set_hub_reminder(
                    chat_id,
                    vault,
                    thread,
                    *position,
                    *message_id,
                    delay,
                ));
                // The menu has done its job.
                if let Some(menu) = &callback.message {
                    let _ = self.client.edit_message_text(
                        chat_id,
                        menu.message_id,
                        &format!(
                            "⏰ Reminder set{}",
                            toast
                                .as_deref()
                                .map_or(String::new(), |toast| format!(": {toast}"))
                        ),
                    );
                }
            }
            _ => {}
        }
        toast
    }

    /// Records a reminder and words the answer.
    pub(super) fn set_hub_reminder(
        &mut self,
        chat_id: i64,
        vault: &str,
        thread: &str,
        position: u64,
        message_id: i64,
        delay: &str,
    ) -> String {
        let due = remind_at(delay, &jiff::Zoned::now()).and_then(|due| {
            self.state
                .put_hub_reminder(
                    PLATFORM,
                    chat_id,
                    message_id,
                    vault,
                    thread,
                    position,
                    due.timestamp().as_millisecond(),
                )
                .map(|()| due)
                .map_err(|error| error.to_string())
        });
        match due {
            Ok(due) => format!("I'll send it again at {}.", due.strftime("%a %H:%M")),
            Err(error) => error,
        }
    }

    /// Post or Discard under a voice message's transcript.
    fn press_hub_voice(
        &mut self,
        user: &DaemonBotUser,
        callback: &TelegramCallbackQuery,
        chat_id: i64,
        vault: &str,
        action: &ChatAction,
    ) {
        match action {
            ChatAction::HubVoicePost {
                thread,
                post,
                transcript,
                recording,
            } => {
                if let Some(message) = &callback.message {
                    self.post_reply_to_hub(
                        user,
                        chat_id,
                        message.message_id,
                        vault,
                        (thread, post),
                        &format!("🎙 (transcribed) {transcript}"),
                        vec![recording.clone()],
                    );
                    let _ = self.client.edit_message_text(
                        chat_id,
                        message.message_id,
                        &format!("🎙 Posted: {transcript}"),
                    );
                }
            }
            ChatAction::HubVoiceDiscard => {
                if let Some(message) = &callback.message {
                    let _ = self.client.edit_message_text(
                        chat_id,
                        message.message_id,
                        "🎙 Discarded; nothing was posted.",
                    );
                }
            }
            _ => {}
        }
    }

    /// `/unmute`: the chat's mutes, each with a button that lifts it.
    pub(super) fn hub_unmute_command(&mut self, chat_id: i64) {
        let now = vulcan_core::current_utc_timestamp_ms();
        let mutes = self
            .state
            .hub_mutes(PLATFORM, chat_id, now)
            .unwrap_or_default();
        if mutes.is_empty() {
            return self.send_reply(chat_id, None, &ChatReply::text("Nothing is muted."));
        }
        let keyboard = mutes
            .iter()
            .filter_map(|mute| {
                let (thread, sender) = if mute.kind == "thread" {
                    (Some(mute.value.clone()), None)
                } else {
                    (None, Some(mute.value.clone()))
                };
                let token = self
                    .state
                    .store_action(
                        PLATFORM,
                        chat_id,
                        &mute.vault,
                        &ChatAction::HubUnmute { thread, sender },
                        now,
                    )
                    .ok()?;
                let until = jiff::Timestamp::from_millisecond(mute.until_ms).map_or_else(
                    |_| String::new(),
                    |until| {
                        until
                            .to_zoned(jiff::tz::TimeZone::system())
                            .strftime("%a %d %b")
                            .to_string()
                    },
                );
                let what = if mute.kind == "thread" {
                    "thread"
                } else {
                    "from"
                };
                Some(vec![InlineButton {
                    text: format!(
                        "🔔 {what} {} · {} · until {until}",
                        short_label(&mute.label),
                        mute.vault
                    ),
                    callback_data: format!("{CALLBACK_PREFIX}{token}"),
                    url: None,
                }])
            })
            .collect::<Vec<_>>();
        if let Err(error) = self.client.send_message(
            chat_id,
            "Muted in this chat; tap one to unmute it:",
            &keyboard,
        ) {
            self.status.last_error = Some(error.to_string());
        }
    }
}

/// The choices behind a post's Mute button.
fn mute_menu(thread: &str, title: &str, sender: &str, sender_display: &str) -> ChatReply {
    let mut reply = ChatReply::text(
        "Mute for 7 days? Muted posts stay in /inbox and the web app; questions to you and urgent posts still come.",
    );
    reply.buttons = vec![
        ChatButton {
            label: format!("This thread: {}", short_label(title)),
            action: ChatAction::HubMute {
                thread: Some(thread.to_string()),
                sender: None,
                label: title.to_string(),
            },
        },
        ChatButton {
            label: format!("Everything from {}", short_label(sender_display)),
            action: ChatAction::HubMute {
                thread: None,
                sender: Some(sender.to_string()),
                label: sender_display.to_string(),
            },
        },
    ];
    reply
}

/// A mute's kind and value from an action's thread or sender.
fn mute_key<'a>(thread: Option<&'a String>, sender: Option<&'a String>) -> (&'static str, &'a str) {
    match (thread, sender) {
        (Some(thread), _) => ("thread", thread.as_str()),
        (None, Some(sender)) => ("sender", sender.as_str()),
        (None, None) => ("thread", ""),
    }
}

/// A label short enough for a button.
fn short_label(text: &str) -> String {
    let text = super::render::single_line(text);
    if text.chars().count() > 32 {
        format!("{}…", text.chars().take(31).collect::<String>())
    } else {
        text
    }
}

/// When a reminder for `delay` (`1h`, `3h`, `tomorrow`: 9:00 the next day)
/// comes due, in the device's time zone.
fn remind_at(delay: &str, now: &jiff::Zoned) -> Result<jiff::Zoned, String> {
    let due = match delay {
        "1h" => now.checked_add(jiff::SignedDuration::from_hours(1)),
        "3h" => now.checked_add(jiff::SignedDuration::from_hours(3)),
        "tomorrow" => now
            .tomorrow()
            .and_then(|day| day.with().time(jiff::civil::time(9, 0, 0, 0)).build()),
        other => return Err(format!("unknown reminder delay `{other}`")),
    };
    due.map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reminders_come_due_an_hour_three_hours_or_tomorrow_morning_later() {
        let now: jiff::Zoned = "2026-12-17T22:30:00+01:00[Europe/Berlin]".parse().unwrap();
        assert_eq!(remind_at("1h", &now).unwrap().hour(), 23);
        assert_eq!(remind_at("3h", &now).unwrap().day(), 18);
        let tomorrow = remind_at("tomorrow", &now).unwrap();
        assert_eq!(
            (tomorrow.day(), tomorrow.hour(), tomorrow.minute()),
            (18, 9, 0)
        );
        assert!(remind_at("soon", &now).is_err());
        assert_eq!(short_label(&"x".repeat(40)).chars().count(), 32);
        assert_eq!(mute_key(None, Some(&"ci".to_string())), ("sender", "ci"));
    }
}
