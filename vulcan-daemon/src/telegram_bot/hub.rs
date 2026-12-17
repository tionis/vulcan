//! Telegram as the hub's human delivery adapter (`docs/specs/agent-hub.md`
//! §11). A bot user mapped to a hub person (`hub_human`) gets that person's
//! push feed in each of their vaults whose `[hub.humans.<name>] delivery`
//! lists `telegram`; replying to a delivered post posts the reply in its
//! thread as `human:<name>` via `telegram@<device>`.

use std::fmt::Write as _;

use vulcan_app::chat::state::{HubChoice, HubMute};
use vulcan_app::chat::{ChatAction, ChatReplyTarget};
use vulcan_app::hub::{FeedEvent, Hub, HubCaller, PostRequest};
use vulcan_core::{load_vault_config, HubAccess, VaultPaths};

use super::render::{agent_text, clip_units, single_line, utf16_len, RichText, MAX_MESSAGE_UNITS};
use super::{sanitize_error, user_guard, Bot, CALLBACK_PREFIX, PLATFORM};
use crate::registry::{DaemonBotUser, WikiRegistration};
use crate::telegram_api::{InlineButton, TelegramCallbackQuery, TelegramFileRef, TelegramMessage};
use vulcan_app::chat::{ChatButton, ChatReply};
use vulcan_app::hub::blobs;

/// How long a tapped choice can be undone before it is posted.
const CHOICE_UNDO_MS: i64 = if cfg!(test) { 300 } else { 5_000 };
/// How often the bot reads the feeds.
const HUB_INTERVAL_MS: i64 = if cfg!(test) { 200 } else { 5_000 };
/// Posts sent per person and vault per round.
const HUB_BATCH: usize = 20;
/// The longest post body a message quotes.
const HUB_BODY_CHARS: usize = 3_000;

impl Bot<'_> {
    /// Sends each mapped user the hub posts and vault changes that reached
    /// their person since the last round.
    pub(super) fn deliver_hub(&mut self) {
        self.answer_due_hub_choices();
        let now = vulcan_core::current_utc_timestamp_ms();
        if now < self.next_hub_ms {
            return;
        }
        self.next_hub_ms = now + HUB_INTERVAL_MS;
        let Some(users) = self
            .registry
            .poll()
            .ok()
            .and_then(|config| config.bot.telegram)
            .map(|telegram| telegram.users)
        else {
            return;
        };
        for user in &users {
            let Some(human) = user.hub_human.as_deref() else {
                continue;
            };
            for vault in &user.vaults {
                let Ok(wiki) = self.user_vault(user, vault.as_str()) else {
                    continue;
                };
                self.deliver_hub_vault(user, human, &wiki);
            }
        }
        self.send_due_hub_reminders(&users);
    }

    /// Sends the posts people asked to be reminded of again, and shortens
    /// the messages they first came in to a stub.
    fn send_due_hub_reminders(&mut self, users: &[DaemonBotUser]) {
        let now_ms = vulcan_core::current_utc_timestamp_ms();
        let Ok(due) = self.state.due_hub_reminders(PLATFORM, now_ms) else {
            return;
        };
        for reminder in due {
            let _ = self
                .state
                .remove_hub_reminder(PLATFORM, reminder.chat_id, reminder.message_id);
            let Some(user) = users
                .iter()
                .find(|user| user.telegram_id == reminder.chat_id)
            else {
                continue;
            };
            let Some((event, title)) =
                self.post_event(user, &reminder.vault, &reminder.thread, reminder.position)
            else {
                continue;
            };
            let message = hub_message_as(&reminder.vault, &event, "⏰ Reminder · ");
            let keyboard = self.delivery_buttons(reminder.chat_id, &reminder.vault, &event);
            let quiet = user.in_quiet_hours(jiff::Zoned::now().time());
            let Ok(sent) = self
                .client
                .send_rich(reminder.chat_id, &message, &keyboard, quiet)
            else {
                continue;
            };
            let _ = self.state.set_reply_target(
                PLATFORM,
                reminder.chat_id,
                sent.message_id,
                &reminder.vault,
                &ChatReplyTarget::HubPost {
                    thread: reminder.thread.clone(),
                    post: event.data["id"].as_str().unwrap_or_default().to_string(),
                },
                vulcan_core::current_utc_timestamp_ms(),
            );
            // A message with choice buttons is left as it is.
            if event.data["choices"].as_array().is_none_or(Vec::is_empty) {
                let _ = self.client.edit_message_text(
                    reminder.chat_id,
                    reminder.message_id,
                    &format!("⏰ {} (sent again below)", single_line(&title)),
                );
            }
        }
    }

    /// The post at `position` of `thread` as a feed event, with the
    /// thread's title, read as the user's person.
    fn post_event(
        &self,
        user: &DaemonBotUser,
        vault: &str,
        thread: &str,
        position: u64,
    ) -> Option<(FeedEvent, String)> {
        let context = self.hub_context(user, vault).ok()?;
        let page = context
            .hub
            .thread(
                &context.caller,
                thread,
                Some(position.saturating_sub(1)),
                1,
                jiff::Timestamp::now(),
            )
            .ok()?;
        let post = page
            .posts
            .into_iter()
            .find(|post| post.position == position)?;
        let mut data = serde_json::to_value(vulcan_app::hub::InboxItem {
            post,
            thread_title: page.thread.title.clone(),
            topic: page.thread.topic.clone(),
            thread_state: page.thread.state.clone(),
        })
        .ok()?;
        data["for_you"] = serde_json::Value::Bool(true);
        Some((
            FeedEvent {
                position,
                kind: "post.created".to_string(),
                data,
            },
            page.thread.title,
        ))
    }

    /// Posts the choices whose undo time has passed.
    fn answer_due_hub_choices(&mut self) {
        let now_ms = vulcan_core::current_utc_timestamp_ms();
        let Ok(due) = self.state.take_hub_choices(PLATFORM, None, None, now_ms) else {
            return;
        };
        if due.is_empty() {
            return;
        }
        let users = self
            .registry
            .poll()
            .ok()
            .and_then(|config| config.bot.telegram)
            .map_or_else(Vec::new, |telegram| telegram.users);
        for choice in due {
            let Some(user) = users.iter().find(|user| user.telegram_id == choice.chat_id) else {
                continue;
            };
            let outcome = self.hub_context(user, &choice.vault).and_then(|context| {
                context
                    .hub
                    .answer(
                        &context.caller,
                        &choice.thread,
                        &choice.post,
                        &choice.choice,
                        jiff::Timestamp::now(),
                    )
                    .map_err(|error| error.to_string())
            });
            let text = match outcome {
                Ok(_) => format!("✅ Answered “{}”.", single_line(&choice.choice)),
                Err(error) => format!("Not answered: {error}"),
            };
            let _ = self
                .client
                .edit_message_text(choice.chat_id, choice.message_id, &text);
        }
    }

    /// A tap on a choice: shown as pending with Undo, posted once the undo
    /// time has passed; or Undo, which brings the question back.
    pub(super) fn press_hub_choice(
        &mut self,
        user: &DaemonBotUser,
        callback: &TelegramCallbackQuery,
        chat_id: i64,
        vault: &str,
        action: &ChatAction,
    ) -> Option<String> {
        let message_id = callback.message.as_ref()?.message_id;
        let now = vulcan_core::current_utc_timestamp_ms();
        match action {
            ChatAction::HubChoose {
                thread,
                post,
                position,
                choice,
            } => {
                let pending = HubChoice {
                    chat_id,
                    message_id,
                    vault: vault.to_string(),
                    thread: thread.clone(),
                    post: post.clone(),
                    position: *position,
                    choice: choice.clone(),
                };
                if let Err(error) =
                    self.state
                        .put_hub_choice(PLATFORM, &pending, now + CHOICE_UNDO_MS)
                {
                    return Some(error.to_string());
                }
                let undo = self
                    .state
                    .store_action(PLATFORM, chat_id, vault, &ChatAction::HubChooseUndo, now)
                    .ok()
                    .map_or_else(Vec::new, |token| {
                        vec![vec![InlineButton {
                            text: "Undo".to_string(),
                            callback_data: format!("{CALLBACK_PREFIX}{token}"),
                        }]]
                    });
                let mut text = RichText::new();
                text.plain(&format!("Answering “{}”…", single_line(choice)));
                let _ = self
                    .client
                    .edit_message_rich(chat_id, message_id, &text, &undo);
                None
            }
            ChatAction::HubChooseUndo => {
                let taken = self
                    .state
                    .take_hub_choices(PLATFORM, Some(chat_id), Some(message_id), now)
                    .unwrap_or_default();
                let Some(choice) = taken.into_iter().next() else {
                    return Some("Already answered.".to_string());
                };
                if let Some((event, _)) =
                    self.post_event(user, &choice.vault, &choice.thread, choice.position)
                {
                    let keyboard = self.delivery_buttons(chat_id, &choice.vault, &event);
                    let _ = self.client.edit_message_rich(
                        chat_id,
                        message_id,
                        &hub_message(&choice.vault, &event),
                        &keyboard,
                    );
                }
                Some("Not answered.".to_string())
            }
            _ => None,
        }
    }

    /// Mute and Remind me under a delivered post.
    pub(super) fn delivery_buttons(
        &mut self,
        chat_id: i64,
        vault: &str,
        event: &FeedEvent,
    ) -> Vec<Vec<InlineButton>> {
        if event.kind != "post.created" {
            return Vec::new();
        }
        let data = &event.data;
        let thread = data["thread"].as_str().unwrap_or_default().to_string();
        let now = vulcan_core::current_utc_timestamp_ms();
        let actions = [
            (
                "🔕 Mute",
                ChatAction::HubMuteMenu {
                    thread: thread.clone(),
                    title: single_line(data["thread_title"].as_str().unwrap_or_default()),
                    sender: mute_sender(data),
                    sender_display: single_line(
                        data["sender"]["display"].as_str().unwrap_or("someone"),
                    ),
                },
            ),
            (
                "⏰ Remind me",
                ChatAction::HubRemindMenu {
                    thread: thread.clone(),
                    position: event.position,
                },
            ),
        ];
        let mut rows = Vec::new();
        // Choices only under a post shown whole, so nobody picks an answer
        // to a question they could not read to the end.
        if shows_whole_post(data) {
            for choice in data["choices"].as_array().into_iter().flatten() {
                let Some(choice) = choice.as_str() else {
                    continue;
                };
                let action = ChatAction::HubChoose {
                    thread: thread.clone(),
                    post: data["id"].as_str().unwrap_or_default().to_string(),
                    position: event.position,
                    choice: choice.to_string(),
                };
                if let Ok(token) = self
                    .state
                    .store_action(PLATFORM, chat_id, vault, &action, now)
                {
                    rows.push(vec![InlineButton {
                        text: format!("→ {}", single_line(choice)),
                        callback_data: format!("{CALLBACK_PREFIX}{token}"),
                    }]);
                }
            }
        }
        let row = actions
            .into_iter()
            .filter_map(|(label, action)| {
                let token = self
                    .state
                    .store_action(PLATFORM, chat_id, vault, &action, now)
                    .ok()?;
                Some(InlineButton {
                    text: label.to_string(),
                    callback_data: format!("{CALLBACK_PREFIX}{token}"),
                })
            })
            .collect::<Vec<_>>();
        if !row.is_empty() {
            rows.push(row);
        }
        rows
    }

    fn deliver_hub_vault(&mut self, user: &DaemonBotUser, human: &str, wiki: &WikiRegistration) {
        let paths = VaultPaths::new(&wiki.path);
        let config = load_vault_config(&paths).config.hub;
        let delivers = config.enabled
            && config.humans.get(human).is_some_and(|person| {
                person
                    .delivery
                    .iter()
                    .any(|adapter| adapter == "telegram" || adapter.starts_with("telegram:"))
            });
        if !delivers {
            return;
        }
        let Ok(caller) = hub_caller(&paths, &config, wiki, user, human) else {
            return;
        };
        let Ok(hub) = Hub::open(&paths, &config) else {
            return;
        };
        let key = format!("hub:{}:{human}:{}", wiki.id, user.telegram_id);
        let Ok(offset) = self.state.offset(&key) else {
            return;
        };
        let chat_id = user.telegram_id;
        let Some(after) = offset.and_then(|offset| u64::try_from(offset).ok()) else {
            // The first round starts at the hub's end, not its history, and
            // says what is waiting instead of dropping it silently.
            if let Ok(bounds) = hub.store().bounds() {
                let tail = bounds.next.saturating_sub(1);
                if self
                    .state
                    .set_offset(&key, i64::try_from(tail).unwrap_or(i64::MAX))
                    .is_ok()
                {
                    let unread = hub.unread(&caller, jiff::Timestamp::now()).unwrap_or(0);
                    if unread > 0 {
                        let _ = self.client.send_message(
                            chat_id,
                            &format!(
                                "📬 Hub messages from {} come here from now on; {unread} unread: /inbox",
                                wiki.id
                            ),
                            &[],
                        );
                    }
                }
            }
            return;
        };
        let Ok(page) = hub.feed(&caller, after, HUB_BATCH, jiff::Timestamp::now()) else {
            return;
        };
        let now_ms = vulcan_core::current_utc_timestamp_ms();
        let mutes = self
            .state
            .hub_mutes(PLATFORM, chat_id, now_ms)
            .unwrap_or_default();
        let quiet = user.in_quiet_hours(jiff::Zoned::now().time());
        for event in &page.events {
            let Some(silent) = delivery(event, wiki.id.as_str(), &mutes, quiet) else {
                // Muted: still in the inbox and the web app.
                let _ = self
                    .state
                    .set_offset(&key, i64::try_from(event.position).unwrap_or(i64::MAX));
                continue;
            };
            let keyboard = self.delivery_buttons(chat_id, wiki.id.as_str(), event);
            let Ok(message) = self.client.send_rich(
                chat_id,
                &hub_message(wiki.id.as_str(), event),
                &keyboard,
                silent,
            ) else {
                // Not delivered: the next round starts after the last one sent.
                return;
            };
            if let Some((thread, post)) = post_ids(event) {
                let _ = self.state.set_reply_target(
                    PLATFORM,
                    chat_id,
                    message.message_id,
                    wiki.id.as_str(),
                    &ChatReplyTarget::HubPost { thread, post },
                    vulcan_core::current_utc_timestamp_ms(),
                );
            }
            let _ = self
                .state
                .set_offset(&key, i64::try_from(event.position).unwrap_or(i64::MAX));
        }
        // Past posts loop protection held back as well.
        let _ = self
            .state
            .set_offset(&key, i64::try_from(page.next).unwrap_or(i64::MAX));
    }

    /// A reply to a delivered post: posted in its thread as the user's
    /// hub person.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn reply_to_hub_post(
        &mut self,
        user: &DaemonBotUser,
        chat_id: i64,
        message_id: i64,
        vault: &str,
        thread: &str,
        post: &str,
        text: &str,
    ) {
        self.post_reply_to_hub(
            user,
            chat_id,
            message_id,
            vault,
            (thread, post),
            text,
            Vec::new(),
        );
    }

    /// Posts `body` with `attachments` (`sha256:<hex>`) in reply to `post`
    /// as the user's person, and acknowledges the person's message.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn post_reply_to_hub(
        &mut self,
        user: &DaemonBotUser,
        chat_id: i64,
        message_id: i64,
        vault: &str,
        (thread, post): (&str, &str),
        text: &str,
        attachments: Vec<String>,
    ) {
        let outcome = (|| {
            let human = user
                .hub_human
                .as_deref()
                .ok_or_else(|| "You are not a person in this hub.".to_string())?;
            let wiki = self.user_vault(user, vault)?;
            let paths = VaultPaths::new(&wiki.path);
            let config = load_vault_config(&paths).config.hub;
            if !config.enabled {
                return Err(format!("Vault {vault} has no hub."));
            }
            let caller = hub_caller(&paths, &config, &wiki, user, human)?;
            if caller.access.access < HubAccess::Post {
                return Err(format!(
                    "Your profile `{}` may not post in the hub of {vault}.",
                    user.profile
                ));
            }
            let hub = Hub::open(&paths, &config).map_err(|error| error.to_string())?;
            let outcome = hub
                .post(
                    &caller,
                    &PostRequest {
                        thread: Some(thread.to_string()),
                        reply_to: Some(post.to_string()),
                        body: text.to_string(),
                        attachments,
                        ..PostRequest::default()
                    },
                    jiff::Timestamp::now(),
                )
                .map_err(|error| sanitize_error(&error.to_string(), &wiki.path))?;
            Ok(format!("Posted to “{}”.", outcome.thread.title))
        })();
        // Posted: a reaction on the person's message says so, and a message
        // only when the reaction cannot be set.
        let text = match outcome {
            Ok(confirmation) => {
                if self
                    .client
                    .set_message_reaction(chat_id, message_id, "👍")
                    .is_ok()
                {
                    return;
                }
                confirmation
            }
            Err(error) => error,
        };
        let _ = self.client.send_message(chat_id, &text, &[]);
    }
}

impl Bot<'_> {
    /// A photo, file or voice message sent in reply to a delivered post:
    /// stored in the hub's blob store (at most 4 MB) and posted in the
    /// thread with the file attached (`docs/specs/chat-interface.md` §8). A
    /// voice message is transcribed first, and shown back with Post and
    /// Discard, only when the vault allows it (`[bot] hub_transcription`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn reply_file_to_hub_post(
        &mut self,
        user: &DaemonBotUser,
        chat_id: i64,
        message: &TelegramMessage,
        vault: &str,
        (thread, post): (&str, &str),
        file: &TelegramFileRef,
        name: &str,
    ) {
        let limit = blobs::MAX_BLOB_BYTES as u64;
        let refuse = |bot: &mut Self, text: String| {
            let _ = bot.client.send_message(chat_id, &text, &[]);
        };
        if file.file_size.is_some_and(|size| size > limit) {
            return refuse(
                self,
                format!(
                    "Files in the hub are at most {} MB; nothing was saved.",
                    limit / (1024 * 1024)
                ),
            );
        }
        let context = match self.hub_context(user, vault) {
            Ok(context) => context,
            Err(error) => return refuse(self, error),
        };
        if context.caller.access.access < HubAccess::Post {
            return refuse(
                self,
                format!(
                    "Your profile `{}` may not post in the hub of {vault}.",
                    user.profile
                ),
            );
        }
        let bytes = match self.client.download_file(&file.file_id, limit) {
            Ok(bytes) => bytes,
            Err(error) => return refuse(self, format!("Not posted: {error}")),
        };
        let voice = message.voice.is_some() || message.audio.is_some();
        let media_type = if message.photo.is_some() {
            "image/jpeg".to_string()
        } else if message.voice.is_some() {
            "audio/ogg".to_string()
        } else {
            file.mime_type
                .clone()
                .filter(|media_type| media_type.contains('/'))
                .unwrap_or_else(|| blobs::media_type_for_name(name).to_string())
        };
        let stored = match context.hub.upload(
            &context.caller,
            &bytes,
            &media_type,
            Some(name),
            jiff::Timestamp::now(),
        ) {
            Ok(stored) => stored,
            Err(error) => return refuse(self, format!("Not posted: {error}")),
        };
        let recording = format!("sha256:{}", stored.sha256);
        let caption = message
            .caption
            .as_deref()
            .map(str::trim)
            .filter(|caption| !caption.is_empty());
        let transcribe = voice
            && load_vault_config(&VaultPaths::new(context.wiki_path()))
                .config
                .bot
                .hub_transcription;
        if transcribe
            && self.offer_transcript(chat_id, vault, (thread, post), name, &bytes, &recording)
        {
            return;
        }
        let body = caption.map_or_else(
            || {
                if voice {
                    "🎙 Voice message".to_string()
                } else {
                    format!("📎 {}", single_line(name))
                }
            },
            str::to_string,
        );
        self.post_reply_to_hub(
            user,
            chat_id,
            message.message_id,
            vault,
            (thread, post),
            &body,
            vec![recording],
        );
    }
}

impl Bot<'_> {
    /// Transcribes a voice message for a hub thread and shows the
    /// transcript with Post and Discard; false when there is none.
    fn offer_transcript(
        &mut self,
        chat_id: i64,
        vault: &str,
        (thread, post): (&str, &str),
        name: &str,
        bytes: &[u8],
        recording: &str,
    ) -> bool {
        let (transcript, note) = self.transcribe(name, bytes);
        let Some(transcript) = transcript else {
            if let Some(note) = note {
                let _ = self.client.send_message(chat_id, &note, &[]);
            }
            return false;
        };
        let mut reply = ChatReply::text(format!("🎙 Transcript, not posted yet:\n\n{transcript}"));
        reply.buttons = vec![
            ChatButton {
                label: "Post".to_string(),
                action: ChatAction::HubVoicePost {
                    thread: thread.to_string(),
                    post: post.to_string(),
                    transcript,
                    recording: recording.to_string(),
                },
            },
            ChatButton {
                label: "Discard".to_string(),
                action: ChatAction::HubVoiceDiscard,
            },
        ];
        self.send_reply(chat_id, Some(vault), &reply);
        true
    }
}

/// The user's hub person in `wiki`, bounded by the user's profile (within
/// the device's limit for the vault) and the person's own profile.
/// Refused for a vault whose hub is on another device: the bot reads and
/// posts only hubs stored here.
pub(super) fn hub_caller(
    paths: &VaultPaths,
    config: &vulcan_core::HubConfig,
    wiki: &WikiRegistration,
    user: &DaemonBotUser,
    human: &str,
) -> Result<HubCaller, String> {
    if config.remote.is_some() {
        return Err(format!(
            "Vault {} uses a hub on another device ([hub.remote]); the bot serves only hubs stored on this device.",
            wiki.id.as_str()
        ));
    }
    user_guard(paths, wiki, user)?;
    let profile = vulcan_core::resolve_device_permission_profile(paths, Some(&user.profile))
        .map_err(|error| error.to_string())?;
    let own =
        vulcan_app::hub::person_profile(paths, config, human).map_err(|error| error.to_string())?;
    let mut limits = vec![&profile.profile];
    limits.extend(own.as_ref());
    let caller = HubCaller::for_person(config, human, "telegram", &limits)
        .map_err(|error| error.to_string())?;
    if caller.access.access < HubAccess::Read {
        return Err(format!("profile `{}` may not read the hub", user.profile));
    }
    Ok(caller)
}

/// Whether a post's message shows its whole title and body (nothing cut).
fn shows_whole_post(data: &serde_json::Value) -> bool {
    let body = data["body"].as_str().unwrap_or_default();
    let title = data["thread_title"].as_str().unwrap_or_default();
    body.chars().count() <= HUB_BODY_CHARS
        && utf16_len(title) + utf16_len(body) + 400 < MAX_MESSAGE_UNITS
}

/// Who a Mute of this post's sender mutes: the person, or the agent's grant.
fn mute_sender(data: &serde_json::Value) -> String {
    data["sender"]["human"].as_str().map_or_else(
        || {
            data["sender"]["grant"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        },
        |human| format!("human:{human}"),
    )
}

/// Whether and how a feed event is delivered (`docs/specs/chat-interface.md`
/// §7): `None` when muted, otherwise whether it goes without a notification.
/// Only posts for the person (in a direct thread or one they posted in) and
/// high or urgent posts notify; in quiet hours only urgent ones do. A mute
/// never holds back an urgent post or a question asked of the person
/// directly.
fn delivery(event: &FeedEvent, vault: &str, mutes: &[HubMute], quiet: bool) -> Option<bool> {
    if event.kind != "post.created" {
        return Some(true);
    }
    let data = &event.data;
    let priority = data["priority"].as_str().unwrap_or("normal");
    let urgent = priority == "urgent";
    let direct_question = data["expects_reply"].as_bool() == Some(true) && data["topic"].is_null();
    let thread = data["thread"].as_str().unwrap_or_default();
    let sender = mute_sender(data);
    let held = mutes.iter().any(|mute| {
        mute.vault == vault
            && ((mute.kind == "thread" && mute.value == thread)
                || (mute.kind == "sender" && mute.value == sender))
    });
    if held && !urgent && !direct_question {
        return None;
    }
    let notify = data["for_you"].as_bool() == Some(true) || matches!(priority, "high" | "urgent");
    Some(!notify || (quiet && !urgent))
}

fn post_ids(event: &FeedEvent) -> Option<(String, String)> {
    (event.kind == "post.created").then(|| {
        (
            event.data["thread"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            event.data["id"].as_str().unwrap_or_default().to_string(),
        )
    })
}

/// The message for one feed event: the bot's header in bold, then the
/// agent's title and body in one expandable quote, as what their sender
/// wrote (`docs/specs/chat-interface.md` §5.1).
fn hub_message(vault: &str, event: &FeedEvent) -> RichText {
    hub_message_as(vault, event, "")
}

/// [`hub_message`] with `lead` before the header.
fn hub_message_as(vault: &str, event: &FeedEvent, lead: &str) -> RichText {
    let data = &event.data;
    let mut message = RichText::new();
    if event.kind != "post.created" {
        message.bold(&format!("📝 Changes in {vault}"));
        for change in data["changes"].as_array().into_iter().flatten().take(20) {
            message.plain(&format!(
                "\n• {} {}",
                change["change"].as_str().unwrap_or("changed"),
                single_line(change["path"].as_str().unwrap_or_default())
            ));
        }
        return message;
    }
    let sender = single_line(data["sender"]["display"].as_str().unwrap_or("someone"));
    let place = data["topic"]
        .as_str()
        .map_or_else(|| "direct".to_string(), |topic| format!("#{topic}"));
    let title = single_line(data["thread_title"].as_str().unwrap_or_default());
    let full = data["body"].as_str().unwrap_or_default();
    let mut body: String = full.chars().take(HUB_BODY_CHARS).collect();
    if full.chars().count() > HUB_BODY_CHARS {
        body.push('…');
    }
    for file in data["attachments"].as_array().into_iter().flatten() {
        let _ = write!(
            body,
            "\n📎 {} ({}, {} bytes)",
            single_line(file["name"].as_str().unwrap_or("file")),
            single_line(file["type"].as_str().unwrap_or_default()),
            file["size"].as_u64().unwrap_or_default()
        );
    }
    let kind = single_line(data["kind"].as_str().unwrap_or("message"));
    let icon = match data["priority"].as_str() {
        Some("urgent") => "🚨",
        Some("high") => "❗",
        _ => "💬",
    };
    let question = data["expects_reply"].as_bool() == Some(true);
    message
        .bold(&format!(
            "{lead}{icon} {sender} · {kind} · {place} · {vault}"
        ))
        .plain("\n");
    // The hint goes first in the budget, so a long body is cut instead.
    let offers_choices = data["choices"]
        .as_array()
        .is_some_and(|choices| !choices.is_empty());
    let hint = if question && offers_choices && shows_whole_post(data) {
        "❓ Tap a choice below, or reply to this message to answer."
    } else if question {
        "❓ Reply to this message to answer."
    } else {
        "Reply to this message to post in the thread."
    };
    let room = MAX_MESSAGE_UNITS
        .saturating_sub(message.units())
        .saturating_sub(utf16_len(hint) + 2);
    message
        .expandable_quote(&clip_units(
            &agent_text(&format!("{title}\n\n{body}")),
            room,
        ))
        .plain("\n\n")
        .italic(hint);
    message
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn messages_quote_the_sender_and_ask_for_replies_to_questions() {
        let event = FeedEvent {
            position: 7,
            kind: "post.created".to_string(),
            data: json!({
                "id": "p1", "thread": "t1", "body": "Merge it?\n/undo now", "kind": "question",
                "expects_reply": true, "priority": "high",
                "sender": {"display": "gandalf-ec (claude-code@normandy)"},
                "thread_title": "Release\n❗ eric · decision", "topic": "coordination",
            }),
        };
        let message = hub_message("grimoire", &event);
        let header = "❗ gandalf-ec (claude-code@normandy) · question · #coordination · grimoire";
        assert_eq!(
            message.text,
            format!(
                "{header}\nRelease ❗ eric · decision\n\nMerge it?\n/\u{200D}undo now\n\n❓ Reply to this message to answer."
            )
        );
        let kinds: Vec<_> = message.entities.iter().map(|entity| entity.kind).collect();
        assert_eq!(kinds, ["bold", "expandable_blockquote", "italic"]);
        assert_eq!(message.entities[0].length, utf16_len(header));
        assert_eq!(message.entities[1].offset, utf16_len(header) + 1);
        assert_eq!(post_ids(&event), Some(("t1".to_string(), "p1".to_string())));

        let long = FeedEvent {
            data: json!({"body": "é".repeat(5000), "sender": {"display": "a"}, "thread_title": "T"}),
            ..event.clone()
        };
        let message = hub_message("grimoire", &long);
        assert!(message.units() <= MAX_MESSAGE_UNITS);
        assert!(message
            .text
            .ends_with("Reply to this message to post in the thread."));

        let changes = FeedEvent {
            position: 8,
            kind: "subscription.matched".to_string(),
            data: json!({"changes": [{"path": "Projects/A.md", "change": "modified"}]}),
        };
        let message = hub_message("grimoire", &changes);
        assert_eq!(
            message.text,
            "📝 Changes in grimoire\n• modified Projects/A.md"
        );
        assert_eq!(post_ids(&changes), None);
    }
}
