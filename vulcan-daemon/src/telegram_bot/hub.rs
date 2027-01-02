//! Telegram as the hub's human delivery adapter (`docs/specs/agent-hub.md`
//! §11). A bot user mapped to a hub person (`hub_human`) gets that person's
//! push feed in each of their vaults whose `[hub.humans.<name>] delivery`
//! lists `telegram`; replying to a delivered post posts the reply in its
//! thread as `human:<name>` via `telegram@<device>`.

use vulcan_app::chat::state::{HubChoice, HubMute};
use vulcan_app::chat::{ChatAction, ChatReplyTarget};
use vulcan_app::hub::{FeedEvent, Hub, HubCaller, PostRequest};
use vulcan_core::{load_vault_config, HubAccess, VaultPaths};

use super::markdown::{markdown_entities, neutralized};
use super::render::{single_line, utf16_len, RichText, MAX_MESSAGE_UNITS};
use super::{sanitize_error, user_guard, Bot, CALLBACK_PREFIX, PLATFORM};
use crate::registry::{DaemonBotUser, WikiRegistration};
use crate::telegram_api::{
    InlineButton, TelegramCallbackQuery, TelegramError, TelegramFileRef, TelegramMessage,
};
use vulcan_app::chat::{ChatButton, ChatReply};
use vulcan_app::hub::blobs;
use vulcan_app::hub::markdown::{encode_path, LinkPolicy};

/// How long a tapped choice can be undone before it is posted.
const CHOICE_UNDO_MS: i64 = if cfg!(test) { 300 } else { 5_000 };
/// How often the bot reads the feeds.
const HUB_INTERVAL_MS: i64 = if cfg!(test) { 200 } else { 5_000 };
/// Posts sent per person and vault per round.
const HUB_BATCH: usize = 20;
/// The longest thread title a card shows.
const CARD_TITLE_CHARS: usize = 60;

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
            self.refresh_needs_me(user);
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
            let ask = super::hub_asks::event_ask(&event);
            // A snoozed ask that settled meanwhile is not sent again.
            if ask.as_ref().is_some_and(|ask| ask.state != "pending") {
                continue;
            }
            let links = self.app_links(&reminder.vault);
            let (card, keyboard) = self.event_card(
                reminder.chat_id,
                &reminder.vault,
                &event,
                "⏰ Reminder · ",
                &links,
            );
            let quiet = user.in_quiet_hours(jiff::Zoned::now().time());
            let Ok(sent) = self.send_card(reminder.chat_id, &card.message, &keyboard, quiet) else {
                continue;
            };
            self.note_ask_card(reminder.chat_id, &reminder.vault, &event, sent.message_id);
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
            // A message with choice buttons is left as it is, and a snoozed
            // ask was shortened when it was snoozed.
            if ask.is_none() && event.data["choices"].as_array().is_none_or(Vec::is_empty) {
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
    pub(super) fn post_event(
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
        let mut data =
            serde_json::to_value(vulcan_app::hub::InboxItem::of_thread(post, &page.thread)).ok()?;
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
                            url: None,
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
                    let links = self.app_links(&choice.vault);
                    let card = hub_card(&choice.vault, &event, "", &links);
                    let keyboard =
                        self.delivery_buttons(chat_id, &choice.vault, &event, &card, &links);
                    let _ = self.edit_card(chat_id, message_id, &card.message, &keyboard);
                }
                Some("Not answered.".to_string())
            }
            _ => None,
        }
    }

    /// The buttons under a delivered post: its choices when the card shows
    /// it whole, Mute and Remind me, and `Open ↗` into the web app when the
    /// vault has one.
    pub(super) fn delivery_buttons(
        &mut self,
        chat_id: i64,
        vault: &str,
        event: &FeedEvent,
        card: &Card,
        links: &AppLinks,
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
        if card.whole {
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
                        url: None,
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
                    url: None,
                })
            })
            .collect::<Vec<_>>();
        if !row.is_empty() {
            rows.push(row);
        }
        if let Some(url) = links.post(vault, data["id"].as_str().unwrap_or_default()) {
            rows.push(vec![InlineButton::link("Open ↗", url)]);
        }
        rows
    }

    fn deliver_hub_vault(&mut self, user: &DaemonBotUser, human: &str, wiki: &WikiRegistration) {
        let paths = VaultPaths::new(&wiki.path);
        let vault_config = load_vault_config(&paths).config;
        let routed = routed_hub_kinds(&vault_config.notifications, human);
        let config = vault_config.hub;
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
        let links = self.app_links(wiki.id.as_str());
        for event in &page.events {
            let silent = delivery_here(event, wiki.id.as_str(), &mutes, quiet, &routed);
            let Some(silent) = silent else {
                // Muted or routed elsewhere: still in the inbox and the web
                // app.
                let _ = self
                    .state
                    .set_offset(&key, i64::try_from(event.position).unwrap_or(i64::MAX));
                continue;
            };
            let (card, keyboard) = self.event_card(chat_id, wiki.id.as_str(), event, "", &links);
            let message = match self.send_card(chat_id, &card.message, &keyboard, silent) {
                Ok(message) => message,
                Err(error @ TelegramError::Api { code: 400, .. }) => {
                    // Refused even plain and without link buttons: it never
                    // will be sent, so it is dropped rather than holding up
                    // every later post. The post stays in the app.
                    let id = event.data["id"].as_str().unwrap_or_default();
                    eprintln!("telegram: dropped hub post {id} in {}: {error}", wiki.id);
                    self.status.last_error =
                        Some(format!("hub post {id} could not be sent: {error}"));
                    let _ = self
                        .state
                        .set_offset(&key, i64::try_from(event.position).unwrap_or(i64::MAX));
                    continue;
                }
                // Not delivered: the next round starts after the last one sent.
                Err(_) => return,
            };
            self.note_ask_card(chat_id, wiki.id.as_str(), event, message.message_id);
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
        self.follow_ask_cards(chat_id, wiki.id.as_str(), human, &hub, &caller, quiet);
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
    let mut limits = vec![(profile.name.as_str(), &profile.profile)];
    limits.extend(own.as_ref().map(|(name, profile)| (name.as_str(), profile)));
    let caller = HubCaller::for_person(config, human, "telegram", &limits)
        .map_err(|error| error.to_string())?;
    if caller.access.access < HubAccess::Read {
        return Err(format!("profile `{}` may not read the hub", user.profile));
    }
    Ok(caller)
}

/// The hub kinds `human` routes to the notification pipeline, which reach
/// them there instead (`docs/design/notifications.md` §8).
fn routed_hub_kinds(
    notifications: &vulcan_core::config::NotificationsConfig,
    human: &str,
) -> Vec<vulcan_core::config::NotificationKind> {
    notifications
        .people
        .get(human)
        .map_or_else(Vec::new, |person| {
            vulcan_app::notify::hub::HUB_KINDS
                .into_iter()
                .filter(|kind| person.channels_for(*kind).next().is_some())
                .collect()
        })
}

/// Who a Mute of this post's sender mutes: the person, or the agent's grant.
fn mute_sender(data: &serde_json::Value) -> String {
    vulcan_app::notify::hub::sender_key(data)
}

/// [`delivery`] for an event of a kind not routed to the notification
/// pipeline (`routed`); `None` for one that is, like a muted one.
fn delivery_here(
    event: &FeedEvent,
    vault: &str,
    mutes: &[HubMute],
    quiet: bool,
    routed: &[vulcan_core::config::NotificationKind],
) -> Option<bool> {
    let elsewhere =
        vulcan_app::notify::hub::feed_kind(event).is_some_and(|kind| routed.contains(&kind));
    if elsewhere {
        None
    } else {
        delivery(event, vault, mutes, quiet)
    }
}

/// Whether and how a feed event is delivered (`docs/specs/chat-interface.md`
/// §7): `None` when muted, otherwise whether it goes without a notification.
/// Only posts for the person (`for_you`: in a thread addressed to them or a
/// role they hold, or one they posted in) and high or urgent posts notify;
/// in quiet hours only urgent ones do. A mute never holds back an urgent
/// post or a question in a thread addressed to the person (or a role they
/// hold); having posted in a muted thread does not pass the mute.
fn delivery(event: &FeedEvent, vault: &str, mutes: &[HubMute], quiet: bool) -> Option<bool> {
    if event.kind != "post.created" {
        return Some(true);
    }
    let data = &event.data;
    let priority = data["priority"].as_str().unwrap_or("normal");
    let urgent = priority == "urgent";
    // An ask to me (`docs/specs/hub-attention.md` §5.2): `notify`, `alert`
    // when urgent, an `ack` silent; mutes do not hold it, quiet hours let
    // only `alert` through.
    let ask = &data["ask"];
    if ask["answerable"].as_bool() == Some(true) && ask["state"] == "pending" {
        return Some(!urgent && (ask["type"] == "ack" || quiet));
    }
    let for_you = data["for_you"].as_bool() == Some(true);
    // Older hubs send no `addressed`: a question without a topic was
    // addressed then.
    let addressed = data["addressed"]
        .as_bool()
        .unwrap_or_else(|| data["topic"].is_null());
    let direct_question = data["expects_reply"].as_bool() == Some(true) && addressed;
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
    let notify = for_you || matches!(priority, "high" | "urgent");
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

/// Where a vault's web app is, for `Open ↗` buttons and app links: only a
/// vault served by a named remote with an `https` public URL has one
/// (`docs/specs/hub-attention.md` §7.4).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AppLinks {
    /// `https://host/endpoint/app/`.
    base: Option<String>,
    origin: Option<String>,
    app_path: Option<String>,
}

impl AppLinks {
    /// The app of the listener at `public_url`, if it is `https`.
    pub(super) fn at(public_url: &str) -> Self {
        let Ok(url) = url::Url::parse(public_url) else {
            return Self::default();
        };
        if url.scheme() != "https" || url.host_str().is_none() {
            return Self::default();
        }
        let app_path = format!("{}/app/", url.path().trim_end_matches('/'));
        let origin = url.origin().ascii_serialization();
        Self {
            base: Some(format!("{origin}{app_path}")),
            origin: Some(origin),
            app_path: Some(app_path),
        }
    }

    /// The app of the named remote serving `vault`, if any.
    /// A remote with an `https` address is preferred, since only those give
    /// links.
    pub(crate) fn for_vault(config: &crate::registry::DaemonConfig, vault: &str) -> Self {
        config
            .mcp_remotes
            .iter()
            .filter(|remote| {
                remote
                    .vaults
                    .iter()
                    .any(|served| served.wiki_id.as_str() == vault)
            })
            .map(|remote| Self::at(&remote.public_url))
            .find(|links| links.base.is_some())
            .unwrap_or_default()
    }

    pub(super) fn policy(&self) -> LinkPolicy<'_> {
        LinkPolicy {
            own_origin: self.origin.as_deref(),
            app_path: self.app_path.as_deref(),
        }
    }

    /// The app's page of `vault`.
    pub(crate) fn vault_home(&self, vault: &str) -> Option<String> {
        self.route(vault, "")
    }

    fn route(&self, vault: &str, rest: &str) -> Option<String> {
        self.base
            .as_ref()
            .map(|base| format!("{base}{}/{rest}", encode_path(vault)))
    }

    /// The app address of post `id`.
    pub(crate) fn post(&self, vault: &str, id: &str) -> Option<String> {
        self.route(vault, &format!("hub/post/{}", encode_path(id)))
    }

    /// The app address of ask `id`.
    pub(crate) fn ask(&self, vault: &str, id: &str) -> Option<String> {
        self.route(vault, &format!("hub/ask/{}", encode_path(id)))
    }

    pub(super) fn note(&self, vault: &str, note: &str) -> Option<String> {
        self.route(vault, &format!("n/{}", encode_path(note)))
    }
}

/// A delivered post's message, and whether it shows the whole post (its
/// title and body uncut).
pub(super) struct Card {
    pub(super) message: RichText,
    pub(super) whole: bool,
}

/// A title for line 2: one line, leading emoji dropped, at most 60
/// characters, commands, mentions and tags broken.
pub(super) fn card_title(title: &str) -> String {
    let line = single_line(title);
    let trimmed = line.trim_start_matches(|character: char| {
        character.is_whitespace()
            || (!character.is_alphanumeric()
                && !character.is_ascii_punctuation()
                && u32::from(character) > 0x2000)
    });
    let title = if trimmed.is_empty() {
        line.as_str()
    } else {
        trimmed
    };
    let short = if title.chars().count() > CARD_TITLE_CHARS {
        let mut short: String = title.chars().take(CARD_TITLE_CHARS - 1).collect();
        short.push('…');
        short
    } else {
        title.to_string()
    };
    neutralized(&short)
}

/// A card for subscription matches: the changed paths, or the counts of a
/// source change.
fn change_card(vault: &str, data: &serde_json::Value) -> Card {
    let mut message = RichText::new();
    message.bold(&format!("📝 Changes in {vault}"));
    let source = &data["source"];
    if let Some(name) = source["source"].as_str() {
        message.plain(&format!(
            "\n• source {}: {} added, {} changed, {} removed",
            single_line(name),
            source["added"].as_u64().unwrap_or(0),
            source["changed"].as_u64().unwrap_or(0),
            source["removed"].as_u64().unwrap_or(0)
        ));
    }
    for change in data["changes"].as_array().into_iter().flatten().take(20) {
        message.plain(&format!(
            "\n• {} {}",
            change["change"].as_str().unwrap_or("changed"),
            single_line(change["path"].as_str().unwrap_or_default())
        ));
    }
    Card {
        message,
        whole: true,
    }
}

/// The message for one feed event (`docs/specs/hub-attention.md` §7.2): a
/// bold line with the badge, the sender's stamped grant (session label in
/// italics) and the vault; `Thread:` and the title; the body as formatted
/// Markdown in one expandable quote, cut at a paragraph boundary when it
/// does not fit. Only questions carry a reply hint.
pub(super) fn hub_card(vault: &str, event: &FeedEvent, lead: &str, links: &AppLinks) -> Card {
    let data = &event.data;
    let mut message = RichText::new();
    if event.kind != "post.created" {
        return change_card(vault, data);
    }
    let sender = &data["sender"];
    let name = sender["human"]
        .as_str()
        .or_else(|| sender["grant"].as_str())
        .or_else(|| sender["display"].as_str())
        .unwrap_or("someone");
    let icon = match data["priority"].as_str() {
        Some("urgent") => "🚨",
        Some("high") => "❗",
        _ => "💬",
    };
    let header = message.units();
    message.plain(&neutralized(&format!("{lead}{icon} {}", single_line(name))));
    if let Some(session) = sender["session"]
        .as_str()
        .filter(|_| sender["human"].is_null())
    {
        message
            .plain(" ")
            .italic(&neutralized(&single_line(session)));
    }
    // A task reference the user may read names the task under the thread
    // (§7.2, S3): the thread's own title stays, so a post never reads as
    // belonging to a task by its reference alone. A hidden or unresolved
    // reference leaves the card as for any thread.
    let task = &data["task"];
    let linked = task["state"].as_str() == Some("linked");
    let thread_title = data["thread_title"].as_str().unwrap_or_default();
    let task_title = task["title"].as_str().filter(|_| linked);
    let title_whole = [Some(thread_title), task_title]
        .into_iter()
        .flatten()
        .all(|title| single_line(title).chars().count() <= CARD_TITLE_CHARS);
    message.plain(&format!(" · {}", single_line(vault)));
    message.mark("bold", header).plain("\n");
    // Who → whom (`docs/specs/hub-rethink.md` §4.3): the shown project (a
    // readable task's, else the thread's own), the type, the starter and
    // the audience; never "direct".
    if let Some(line) = who_to_whom(data) {
        message.plain(&neutralized(&line)).plain("\n");
    }
    message
        .plain("Thread: ")
        .plain(&card_title(thread_title))
        .plain("\n");
    if let Some(task_title) = task_title {
        message
            .plain("Task: ")
            .plain(&card_title(task_title))
            .plain("\n");
    }
    let mut body = markdown_entities(
        data["body"].as_str().unwrap_or_default(),
        &links.policy(),
        &|note| links.note(vault, note),
    );
    for file in data["attachments"].as_array().into_iter().flatten() {
        body.push_plain(&neutralized(&format!(
            "\n📎 {} ({}, {} bytes)",
            single_line(file["name"].as_str().unwrap_or("file")),
            single_line(file["type"].as_str().unwrap_or_default()),
            file["size"].as_u64().unwrap_or_default()
        )));
    }
    let question = data["expects_reply"].as_bool() == Some(true);
    let offers_choices = data["choices"]
        .as_array()
        .is_some_and(|choices| !choices.is_empty());
    // The hint goes first in the budget, so a long body is cut instead.
    let hint_room = if question {
        utf16_len(CHOICE_HINT) + 2
    } else {
        0
    };
    let room = MAX_MESSAGE_UNITS
        .saturating_sub(message.units())
        .saturating_sub(hint_room);
    let (body, cut) = body.clipped(room);
    message.quote_formatted(&body);
    if question {
        let hint = if offers_choices && !cut && title_whole {
            CHOICE_HINT
        } else {
            "❓ Reply to this message to answer."
        };
        message.plain("\n\n").italic(hint);
    }
    Card {
        message,
        whole: !cut && title_whole,
    }
}

/// `project · Type · starter → audience` for a feed post's thread, or
/// `None` for data without an audience (older hubs).
fn who_to_whom(data: &serde_json::Value) -> Option<String> {
    let audience = data["audience"]
        .as_str()
        .filter(|audience| !audience.is_empty())?;
    let kind = data["thread_type"].as_str().unwrap_or("chat");
    let kind = vulcan_app::hub::type_label(kind);
    let starter = &data["starter"];
    let starter = starter["human"]
        .as_str()
        .or_else(|| starter["grant"].as_str());
    Some(single_line(&vulcan_app::hub::thread_header(
        data["thread_project"].as_str(),
        &kind,
        starter,
        audience,
    )))
}

const CHOICE_HINT: &str = "❓ Tap a choice below, or reply to this message to answer.";

/// `keyboard` without link buttons: sent when Telegram refuses a button URL.
fn without_link_buttons(keyboard: &[Vec<InlineButton>]) -> Vec<Vec<InlineButton>> {
    keyboard
        .iter()
        .map(|row| {
            row.iter()
                .filter(|button| button.url.is_none())
                .cloned()
                .collect::<Vec<_>>()
        })
        .filter(|row| !row.is_empty())
        .collect()
}

/// The fallbacks for a card Telegram refused (HTTP 400), in order: without
/// link buttons when it names a button, else without the agent text's
/// formatting; then without both. A card still refused after that is
/// dropped by the caller.
fn card_fallbacks(
    error: &TelegramError,
    message: &RichText,
    keyboard: &[Vec<InlineButton>],
) -> Vec<(RichText, Vec<Vec<InlineButton>>)> {
    let TelegramError::Api {
        code: 400,
        description,
    } = error
    else {
        return Vec::new();
    };
    let lower = description.to_ascii_lowercase();
    // Telegram names button errors `BUTTON_*` (`BUTTON_URL_INVALID`); a bad
    // entity URL is a formatting error, which keeps the Open button.
    let first = if lower.contains("button") {
        (message.clone(), without_link_buttons(keyboard))
    } else {
        (message.without_formatting(), keyboard.to_vec())
    };
    vec![
        first,
        (message.without_formatting(), without_link_buttons(keyboard)),
    ]
}

impl Bot<'_> {
    /// Where `vault`'s web app is.
    pub(super) fn app_links(&self, vault: &str) -> AppLinks {
        self.registry.poll().map_or_else(
            |_| AppLinks::default(),
            |config| AppLinks::for_vault(&config, vault),
        )
    }

    /// Sends a card, degrading it when Telegram refuses it.
    pub(super) fn send_card(
        &self,
        chat_id: i64,
        message: &RichText,
        keyboard: &[Vec<InlineButton>],
        silent: bool,
    ) -> Result<TelegramMessage, TelegramError> {
        let mut outcome = self.client.send_rich(chat_id, message, keyboard, silent);
        if let Err(error) = &outcome {
            for (message, keyboard) in card_fallbacks(error, message, keyboard) {
                outcome = self.client.send_rich(chat_id, &message, &keyboard, silent);
                if !matches!(&outcome, Err(TelegramError::Api { code: 400, .. })) {
                    break;
                }
            }
        }
        outcome
    }

    /// Replaces a message with a card, degrading it when Telegram refuses it.
    pub(super) fn edit_card(
        &self,
        chat_id: i64,
        message_id: i64,
        message: &RichText,
        keyboard: &[Vec<InlineButton>],
    ) -> Result<(), TelegramError> {
        let mut outcome = self
            .client
            .edit_message_rich(chat_id, message_id, message, keyboard)
            .map(drop);
        if let Err(error) = outcome.clone() {
            for (message, keyboard) in card_fallbacks(&error, message, keyboard) {
                outcome = self
                    .client
                    .edit_message_rich(chat_id, message_id, &message, &keyboard)
                    .map(drop);
                if !matches!(&outcome, Err(TelegramError::Api { code: 400, .. })) {
                    break;
                }
            }
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn post(data: serde_json::Value) -> FeedEvent {
        FeedEvent {
            position: 7,
            kind: "post.created".to_string(),
            data,
        }
    }

    #[test]
    fn cards_name_sender_thread_and_quote_the_body_as_markdown() {
        let event = post(json!({
            "id": "p1", "thread": "t1", "kind": "progress", "priority": "normal",
            "body": "Validation **passed** on two backends.\n/undo now, ask @eric",
            "sender": {"display": "gandalf (hub-sprite)", "grant": "hub-sprite", "session": "gandalf"},
            "thread_title": "🚀 Task blob-store-validation", "topic": "coordination",
        }));
        let links = AppLinks::at("https://hub.example/mcp");
        let card = hub_card("grimoire", &event, "", &links);
        let header = "💬 hub-sprite gandalf · grimoire";
        assert_eq!(
            card.message.text,
            format!(
                "{header}\nThread: Task blob-store-validation\nValidation passed on two backends.\n/\u{200D}undo now, ask @\u{200D}eric"
            )
        );
        assert!(card.whole);
        let kinds: Vec<_> = card
            .message
            .entities
            .iter()
            .map(|entity| entity.kind)
            .collect();
        assert_eq!(kinds, ["bold", "italic", "expandable_blockquote", "bold"]);
        assert_eq!(card.message.entities[0].length, utf16_len(header));
        // No reply hint on a post that asks nothing.
        assert!(!card.message.text.contains("Reply"));
        assert_eq!(
            links.post("grimoire", "p1").as_deref(),
            Some("https://hub.example/mcp/app/grimoire/hub/post/p1")
        );
        assert_eq!(post_ids(&event), Some(("t1".to_string(), "p1".to_string())));

        // Without formatting, only the bot's chrome stays.
        let plain = card.message.without_formatting();
        let kinds: Vec<_> = plain.entities.iter().map(|entity| entity.kind).collect();
        assert_eq!(kinds, ["bold", "italic", "expandable_blockquote"]);
    }

    #[test]
    fn questions_keep_their_hint_and_long_bodies_are_cut_at_a_paragraph() {
        let paragraph = "word ".repeat(150);
        let body = format!("{paragraph}\n\n").repeat(10);
        let event = post(json!({
            "id": "p2", "thread": "t2", "body": body, "expects_reply": true,
            "choices": ["Ship", "Wait"], "sender": {"grant": "a"}, "thread_title": "T",
        }));
        let card = hub_card("grimoire", &event, "", &AppLinks::default());
        assert!(!card.whole);
        assert!(card.message.units() <= MAX_MESSAGE_UNITS);
        assert!(card
            .message
            .text
            .contains("word\n\n… continues in the app\n\n❓ Reply to this message to answer."));

        let short = post(json!({
            "id": "p3", "thread": "t2", "body": "Ship it?", "expects_reply": true,
            "choices": ["Ship"], "sender": {"grant": "a"}, "thread_title": "T",
        }));
        let card = hub_card("grimoire", &short, "", &AppLinks::default());
        assert!(card.whole);
        assert!(card.message.text.ends_with(CHOICE_HINT));
    }

    #[test]
    fn task_cards_name_the_task_only_when_the_reader_may_read_it() {
        let linked = post(json!({
            "id": "p4", "thread": "t4", "body": "Passed", "sender": {"grant": "hub-sprite"},
            "thread_title": "Validation run",
            "task": {"state": "linked", "slug": "blob", "title": "Blob store validation", "project": "Storage"},
        }));
        let card = hub_card("grimoire", &linked, "", &AppLinks::default());
        let first = card.message.text.lines().next().unwrap().to_string();
        assert!(first.ends_with(" · grimoire"), "{first}");
        assert!(card
            .message
            .text
            .contains("\nThread: Validation run\nTask: Blob store validation\n"));

        let hidden = post(json!({
            "id": "p5", "thread": "t4", "body": "Passed", "sender": {"grant": "hub-sprite"},
            "thread_title": "Validation run", "task": {"state": "hidden"},
        }));
        let card = hub_card("grimoire", &hidden, "", &AppLinks::default());
        assert!(card.message.text.contains("\nThread: Validation run\n"));
        assert!(!card.message.text.contains("Task:"));
        assert!(card
            .message
            .text
            .lines()
            .next()
            .unwrap()
            .ends_with(" · grimoire"));
    }

    #[test]
    fn cards_say_who_to_whom_and_never_direct() {
        let event = post(json!({
            "id": "p6", "thread": "t6", "body": "Disk full", "sender": {"grant": "hub-sprite"},
            "thread_title": "Build host", "thread_project": "infra", "thread_type": "report",
            "audience": "#coordination", "starter": {"display": "hub-sprite", "grant": "hub-sprite"},
        }));
        let card = hub_card("grimoire", &event, "", &AppLinks::default());
        let second = card.message.text.lines().nth(1).unwrap().to_string();
        // Neutralized, as every agent-written line is: no hashtag entity.
        assert_eq!(
            second,
            "infra · Report · hub-sprite → #\u{200D}coordination"
        );
        let to_person = post(json!({
            "id": "p7", "thread": "t7", "body": "A word?", "sender": {"grant": "a"},
            "thread_title": "Hi", "thread_type": "chat", "audience": "eric",
            "starter": {"display": "a", "grant": "a"},
        }));
        let card = hub_card("grimoire", &to_person, "", &AppLinks::default());
        assert!(
            card.message.text.contains("\nChat · a → eric\n"),
            "{}",
            card.message.text
        );
        assert!(!card.message.text.contains("direct"));
    }

    #[test]
    fn only_a_question_addressed_to_the_person_passes_a_mute() {
        // `for_you` and `addressed` as a real hub's feed derives them.
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        std::fs::create_dir_all(root.join(".vulcan")).unwrap();
        std::fs::write(
            root.join(".vulcan/config.toml"),
            "[hub]\nenabled = true\n\n[hub.topics.general]\ndescription = \"All.\"\n\n\
             [hub.humans.eric]\n\n[hub.humans.bob]\n\n[hub.roles]\nowner = [\"human:eric\"]\n",
        )
        .unwrap();
        let paths = vulcan_core::VaultPaths::new(root);
        let hub =
            vulcan_app::hub::Hub::open(&paths, &vulcan_core::load_vault_config(&paths).config.hub)
                .unwrap();
        let now = jiff::Timestamp::now();
        let eric = vulcan_app::hub::HubCaller::human("eric");
        let bob = vulcan_app::hub::HubCaller::human("bob");
        let post = |caller: &vulcan_app::hub::HubCaller,
                    to: Option<&str>,
                    thread: Option<&str>,
                    body: &str,
                    ask: bool| {
            hub.post(
                caller,
                &vulcan_app::hub::PostRequest {
                    to: to.map(|to| to.parse().unwrap()),
                    thread: thread.map(str::to_string),
                    body: body.to_string(),
                    expects_reply: ask,
                    ..vulcan_app::hub::PostRequest::default()
                },
                now,
            )
            .unwrap()
            .thread
            .id
        };
        // A question to @owner; and a topic thread eric posted in, then a
        // question there.
        let to_owner = post(&bob, Some("@owner"), None, "Ship?", true);
        let in_topic = post(&bob, Some("topic:general"), None, "News", false);
        post(&eric, None, Some(&in_topic), "Noted.", false);
        post(&bob, None, Some(&in_topic), "Ship too?", true);
        let feed = hub.feed(&eric, 0, 50, now).unwrap();
        let last = |thread: &str| {
            feed.events
                .iter()
                .rev()
                .find(|event| event.data["thread"] == thread && event.data["expects_reply"] == true)
                .unwrap()
                .clone()
        };
        let (addressed, posted) = (last(&to_owner), last(&in_topic));
        assert_eq!(posted.data["for_you"], true);
        let mute = |thread: &str| HubMute {
            vault: "grimoire".to_string(),
            kind: "thread".to_string(),
            value: thread.to_string(),
            label: "T".to_string(),
            until_ms: i64::MAX,
        };
        // Both notify unmuted.
        assert_eq!(delivery(&addressed, "grimoire", &[], false), Some(false));
        assert_eq!(delivery(&posted, "grimoire", &[], false), Some(false));
        // A mute holds the one eric only posted in, not the one to him.
        assert_eq!(
            delivery(&addressed, "grimoire", &[mute(&to_owner)], false),
            Some(false)
        );
        assert_eq!(
            delivery(&posted, "grimoire", &[mute(&in_topic)], false),
            None
        );
    }

    #[test]
    fn open_links_need_an_https_public_url() {
        assert_eq!(AppLinks::at("http://hub.example/mcp"), AppLinks::default());
        assert_eq!(AppLinks::at("not a url"), AppLinks::default());
        let links = AppLinks::at("https://hub.example/");
        assert_eq!(
            links.post("my vault", "p1").as_deref(),
            Some("https://hub.example/app/my%20vault/hub/post/p1")
        );
        assert_eq!(AppLinks::default().post("grimoire", "p1"), None);
    }

    #[test]
    fn refused_cards_fall_back_without_link_buttons_or_formatting() {
        let mut message = RichText::new();
        message.bold("header");
        let keyboard = vec![
            vec![InlineButton {
                text: "Mute".to_string(),
                callback_data: "x".to_string(),
                url: None,
            }],
            vec![InlineButton::link(
                "Open ↗",
                "https://hub.example/".to_string(),
            )],
        ];
        let button = TelegramError::Api {
            code: 400,
            description: "Bad Request: BUTTON_URL_INVALID".to_string(),
        };
        let fallbacks = card_fallbacks(&button, &message, &keyboard);
        assert_eq!(fallbacks[0].1.len(), 1, "the Open button goes first");
        assert_eq!(fallbacks[0].0, message);
        let entities = TelegramError::Api {
            code: 400,
            description: "Bad Request: can't parse entities".to_string(),
        };
        let fallbacks = card_fallbacks(&entities, &message, &keyboard);
        assert_eq!(fallbacks[0].1.len(), 2, "the buttons stay");
        assert!(card_fallbacks(&TelegramError::RetryAfter(3), &message, &keyboard).is_empty());
    }

    #[test]
    fn change_cards_list_paths() {
        let changes = FeedEvent {
            position: 8,
            kind: "subscription.matched".to_string(),
            data: json!({"changes": [{"path": "Projects/A.md", "change": "modified"}]}),
        };
        let card = hub_card("grimoire", &changes, "", &AppLinks::default());
        assert_eq!(
            card.message.text,
            "📝 Changes in grimoire\n• modified Projects/A.md"
        );
        assert_eq!(post_ids(&changes), None);
    }

    #[test]
    fn change_cards_name_source_changes() {
        let changes = FeedEvent {
            position: 9,
            kind: "subscription.matched".to_string(),
            data: json!({"changes": [], "source": {
                "vault": "grimoire", "source": "team", "generation": 4,
                "added": 1, "changed": 2, "removed": 0,
            }}),
        };
        let card = hub_card("grimoire", &changes, "", &AppLinks::default());
        assert_eq!(
            card.message.text,
            "📝 Changes in grimoire\n• source team: 1 added, 2 changed, 0 removed"
        );
    }

    #[test]
    fn choices_wait_for_a_whole_title() {
        let long = "Should we ship the release candidate today or wait for the last review?";
        let card = hub_card(
            "notes",
            &post(json!({
                "id": "01P", "thread": "01T", "thread_title": long,
                "body": "Short.", "expects_reply": true, "choices": ["Ship", "Wait"],
                "sender": {"grant": "agent"},
            })),
            "",
            &AppLinks::default(),
        );
        assert!(!card.whole);
        assert!(!card.message.text.contains("Tap a choice"));
    }

    #[test]
    fn only_button_errors_drop_the_open_button() {
        let keyboard = vec![vec![InlineButton::link(
            "Open ↗",
            "https://hub.example/".to_string(),
        )]];
        let message = RichText::new();
        let refused = |description: &str| TelegramError::Api {
            code: 400,
            description: description.to_string(),
        };
        let fallbacks = card_fallbacks(
            &refused("Bad Request: BUTTON_URL_INVALID"),
            &message,
            &keyboard,
        );
        assert!(fallbacks[0].1.is_empty());
        let fallbacks = card_fallbacks(
            &refused("Bad Request: can't parse entities: wrong url in text_link"),
            &message,
            &keyboard,
        );
        assert_eq!(fallbacks[0].1.len(), 1, "the Open button stays");
    }

    #[test]
    fn an_https_remote_is_preferred_for_app_links() {
        let mut config = crate::registry::DaemonConfig::default();
        for (id, url) in [
            ("plain", "http://127.0.0.1:8080/mcp"),
            ("public", "https://hub.example/mcp"),
        ] {
            config
                .mcp_remotes
                .push(crate::mcp_remote::McpRemoteDefinition {
                    version: 1,
                    id: crate::mcp_remote::McpRemoteId::parse(id).unwrap(),
                    instance_id: ulid::Ulid::new(),
                    bind: "127.0.0.1:0".to_string(),
                    public_url: url.to_string(),
                    authentication: crate::mcp_remote::McpRemoteAuthentication::IndieAuth {
                        identity: "https://eric.example/".to_string(),
                    },
                    vaults: vec![crate::mcp_remote::McpRemoteVault {
                        wiki_id: crate::registry::WikiId::parse("notes").unwrap(),
                        ceiling_profile: "readonly".to_string(),
                        default_profile: "readonly".to_string(),
                    }],
                    redirect_hosts: Vec::new(),
                    trusted_proxies: Vec::new(),
                    pairing: None,
                });
        }
        let links = AppLinks::for_vault(&config, "notes");
        assert_eq!(
            links.post("notes", "01P").as_deref(),
            Some("https://hub.example/mcp/app/notes/hub/post/01P")
        );
    }
}
