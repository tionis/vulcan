//! `/post`, `/inbox` and `/hub`, their buttons and their `ForceReply`
//! prompts (`docs/specs/chat-interface.md` §4.2–4.4, §5.3). The replies
//! are built by `vulcan_app::chat::hub` over the shared hub views; this
//! module resolves the person, calls the hub and sends.

use vulcan_app::chat::hub as chat_hub;
use vulcan_app::chat::{ChatAction, ChatReply, ChatReplyTarget};
use vulcan_app::hub::{views, Hub, HubCaller};
use vulcan_core::{load_vault_config, HubAccess, VaultPaths};

use super::hub::hub_caller;
use super::{sanitize_error, Bot, PLATFORM};
use crate::registry::{DaemonBotUser, WikiRegistration};
use crate::telegram_api::TelegramCallbackQuery;

const NOT_A_PERSON: &str =
    "You are not a hub person on this bot; the device owner maps you with --hub-human.";

/// The person's hub in one vault.
struct HubContext {
    wiki: WikiRegistration,
    hub: Hub,
    caller: HubCaller,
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

impl Bot<'_> {
    fn hub_context(&self, user: &DaemonBotUser, vault: &str) -> Result<HubContext, String> {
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
            _ => {}
        }
        let _ = self
            .client
            .answer_callback_query(&callback.id, toast.as_deref());
    }
}
