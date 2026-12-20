//! Ask cards in Telegram (`docs/specs/hub-attention.md` §7.2): a badge,
//! the scope in a `pre` block that is never cut, one answer per row, a
//! one-hour snooze; a tap answers at once with five seconds to take it
//! back, and the card shrinks to one line once the ask settles anywhere.
//! A pinned "Needs me (n)" message per chat lists what waits, across the
//! vaults the bot serves; `/asks` sends the same list.

use vulcan_app::chat::state::HubAskCard;
use vulcan_app::chat::ChatAction;
use vulcan_app::hub::{
    AnswerInput, AskFilter, AskType, AskView, FeedEvent, Hub, HubCaller, HubError, Priority,
};

use super::hub::{card_title, hub_card, AppLinks, Card};
use super::markdown::{markdown_entities, neutralized};
use super::render::{single_line, utf16_len, RichText, MAX_MESSAGE_UNITS};
use super::{Bot, CALLBACK_PREFIX, PLATFORM};
use crate::registry::DaemonBotUser;
use crate::telegram_api::{InlineButton, TelegramCallbackQuery, TelegramError};

/// How long an ask waits before its card is sent again, once.
const RESEND_AFTER: jiff::SignedDuration = jiff::SignedDuration::from_hours(12);
/// The asks the pinned message and `/asks` offer buttons for.
const LISTED_ASKS: usize = 8;
const CONTINUES: &str = "\n… continues in the app";

/// The ask a feed event's post carries, if any.
pub(super) fn event_ask(event: &FeedEvent) -> Option<AskView> {
    if event.kind != "post.created" || !event.data["ask"].is_object() {
        return None;
    }
    serde_json::from_value(event.data["ask"].clone()).ok()
}

/// The badge of an ask type; posts never carry one.
fn badge(kind: AskType) -> &'static str {
    match kind {
        AskType::Permission => "🔐 Permission",
        AskType::Decision => "🔀 Decision",
        AskType::Question => "❓ Question",
        AskType::Review => "👀 Review",
        AskType::Ack => "☑️ Ack",
    }
}

fn badge_icon(kind: AskType) -> &'static str {
    badge(kind).split(' ').next().unwrap_or_default()
}

/// A button's label: Allow and Deny of a permission ask get their marks,
/// any other answer an arrow.
fn button_label(kind: AskType, label: &str) -> String {
    match (kind, label) {
        (AskType::Permission, "Allow") => "✅ Allow".to_string(),
        (AskType::Permission, "Deny") => "⛔ Deny".to_string(),
        _ => format!("→ {}", single_line(label)),
    }
}

fn parse_time(text: &str) -> Option<jiff::Timestamp> {
    text.parse().ok()
}

fn local(time: jiff::Timestamp) -> jiff::Zoned {
    time.to_zoned(jiff::tz::TimeZone::system())
}

/// `just now`, `5 min ago`, `3 h ago`, `2 d ago`.
fn ago(then: jiff::Timestamp, now: jiff::Timestamp) -> String {
    let minutes = now.duration_since(then).as_mins().max(0);
    match minutes {
        0 => "just now".to_string(),
        1..=59 => format!("{minutes} min ago"),
        60..=1439 => format!("{} h ago", minutes / 60),
        _ => format!("{} d ago", minutes / 1440),
    }
}

/// The card of an ask (`docs/specs/hub-attention.md` §7.2): chrome from
/// validated fields, the scope whole in `pre`, the title whole, the body in
/// an expandable quote cut to what fits.
pub(super) fn ask_card(
    vault: &str,
    event: &FeedEvent,
    ask: &AskView,
    lead: &str,
    links: &AppLinks,
) -> Card {
    let mut message = RichText::new();
    let header = message.units();
    message.plain(&neutralized(&format!(
        "{lead}{} · {} · {}",
        badge(ask.kind),
        single_line(vault),
        single_line(ask.asker.human.as_deref().unwrap_or(&ask.asker.grant))
    )));
    if let Some(session) = ask
        .asker
        .session
        .as_deref()
        .filter(|_| ask.asker.human.is_none())
    {
        message
            .plain(" ")
            .italic(&neutralized(&single_line(session)));
    }
    message.mark("bold", header);
    // Who → whom, as on every card (`docs/specs/hub-rethink.md` §4.3).
    if !ask.audience.is_empty() {
        let kind = vulcan_app::hub::type_label(&ask.thread_type);
        let starter = ask
            .starter
            .as_ref()
            .map(|starter| starter.human.as_deref().unwrap_or(&starter.grant));
        message
            .plain("\n")
            .plain(&neutralized(&single_line(&vulcan_app::hub::thread_header(
                ask.thread_project.as_deref(),
                &kind,
                starter,
                &ask.audience,
            ))));
    }
    message
        .plain("\nThread: ")
        .plain(&card_title(&ask.thread_title));
    if let Some(scope) = &ask.scope {
        let mut block = vec![format!("ACTION  {}", single_line(&scope.action))];
        if let Some(target) = &scope.target {
            block.push(format!("TARGET  {}", single_line(target)));
        }
        if let Some(cost) = &scope.cost {
            block.push(format!("COST    {}", single_line(cost)));
        }
        message.plain("\n").pre(&block.join("\n"));
    }
    // The title is always whole: on its own line unless the thread line
    // already shows all of it.
    let title = single_line(&ask.title);
    if title != single_line(&ask.thread_title) || title.chars().count() > 60 {
        message.plain("\n").bold(&neutralized(&title));
    }
    let chrome = chrome_line(ask, jiff::Timestamp::now());
    let hint = ask.answerable && ask.text && ask.state == "pending";
    let reserved = utf16_len(&chrome)
        + 2
        + utf16_len(CONTINUES)
        + if hint { utf16_len(REPLY_HINT) + 2 } else { 0 };
    let body = event.data["body"].as_str().unwrap_or_default();
    let mut cut = false;
    if !body.trim().is_empty() && body.trim() != ask.title.trim() {
        let formatted = markdown_entities(body, &links.policy(), &|note| links.note(vault, note));
        let room = MAX_MESSAGE_UNITS
            .saturating_sub(message.units())
            .saturating_sub(reserved);
        let (formatted, clipped) = formatted.clipped(room);
        cut = clipped;
        message.plain("\n").quote_formatted(&formatted);
        if cut {
            message.italic(CONTINUES);
        }
    }
    message.plain("\n").italic(&chrome);
    if hint {
        message.plain("\n\n").italic(REPLY_HINT);
    }
    Card {
        message,
        whole: !cut,
    }
}

const REPLY_HINT: &str = "❓ Reply to this message to answer.";

/// `asked 2 min ago · waits for you · until 24 Dec 18:00`, or the state of
/// an ask no longer pending.
fn chrome_line(ask: &AskView, now: jiff::Timestamp) -> String {
    let asked = parse_time(&ask.created_at)
        .map_or_else(String::new, |then| format!("asked {}", ago(then, now)));
    let waits = match ask.state.as_str() {
        "pending" if ask.answerable => "waits for you".to_string(),
        "pending" => format!("waits for {}", single_line(&ask.to)),
        state => state.to_string(),
    };
    let until = parse_time(&ask.deadline).map_or_else(String::new, |deadline| {
        format!(" · until {}", local(deadline).strftime("%-d %b %H:%M"))
    });
    format!("{asked} · {waits}{until}")
}

/// The one line a settled card becomes: `✅ Allow · you, via web, 14:02 —
/// Thread: …`, `↩ Withdrawn: session ended`, `⌛ Expired`, `Allow lapsed`.
pub(super) fn settled_line(ask: &AskView, human: &str) -> String {
    let thread = format!(" — Thread: {}", card_title(&ask.thread_title));
    let line = match ask.state.as_str() {
        "answered" => {
            let answer = ask.answer.as_ref();
            let what = answer
                .and_then(|answer| answer.choice.clone().or_else(|| answer.text.clone()))
                .map_or_else(|| "Answered".to_string(), |what| single_line(&what));
            if ask
                .outcome
                .as_ref()
                .is_some_and(|outcome| outcome.outcome == "lapsed")
            {
                format!("{what} lapsed")
            } else {
                let by = answer.map_or_else(String::new, |answer| {
                    let who = if answer.by.human.as_deref() == Some(human) {
                        "you".to_string()
                    } else {
                        single_line(&answer.by.display)
                    };
                    let via = answer
                        .via
                        .as_deref()
                        .map_or_else(String::new, |via| format!(", via {via}"));
                    let at = parse_time(&answer.at).map_or_else(String::new, |at| {
                        format!(", {}", local(at).strftime("%H:%M"))
                    });
                    format!(" · {who}{via}{at}")
                });
                // A Deny (or Changes requested) is not a green tick.
                let mark = match answer.and_then(|answer| answer.choice.as_deref()) {
                    Some("Deny" | "Changes requested") => "⛔",
                    _ => "✅",
                };
                format!("{mark} {what}{by}")
            }
        }
        "withdrawn" => match ask.reason.as_deref() {
            Some(reason) => format!("↩ Withdrawn: {}", single_line(reason)),
            None => "↩ Withdrawn".to_string(),
        },
        "expired" => "⌛ Expired".to_string(),
        other => other.to_string(),
    };
    neutralized(&format!("{line}{thread}"))
}

/// The list the pinned message and `/asks` show.
fn needs_me_text(asks: &[(String, AskView)]) -> RichText {
    let mut text = RichText::new();
    if asks.is_empty() {
        text.plain("Nothing needs you.");
        return text;
    }
    text.bold(&format!("📌 Needs me ({})", asks.len()));
    for (vault, ask) in asks.iter().take(LISTED_ASKS) {
        text.plain(&neutralized(&format!(
            "\n{} {} · {}",
            badge_icon(ask.kind),
            single_line(&ask.title),
            single_line(vault)
        )));
    }
    if asks.len() > LISTED_ASKS {
        text.plain(&format!(
            "\n… and {} more in the app",
            asks.len() - LISTED_ASKS
        ));
    }
    text
}

impl Bot<'_> {
    /// The card and buttons of a feed event: an ask card for a post that
    /// carries an ask, one line for a settled ask, else the post card.
    pub(super) fn event_card(
        &mut self,
        chat_id: i64,
        vault: &str,
        event: &FeedEvent,
        lead: &str,
        links: &AppLinks,
    ) -> (Card, Vec<Vec<InlineButton>>) {
        if event.kind == "ask.settled" {
            let mut message = RichText::new();
            if let Ok(ask) = serde_json::from_value::<AskView>(event.data.clone()) {
                message.plain(&settled_line(&ask, ""));
            }
            return (
                Card {
                    message,
                    whole: true,
                },
                Vec::new(),
            );
        }
        if let Some(ask) = event_ask(event) {
            let card = ask_card(vault, event, &ask, lead, links);
            let keyboard = self.ask_buttons(chat_id, vault, &ask, links);
            return (card, keyboard);
        }
        let card = hub_card(vault, event, lead, links);
        let keyboard = self.delivery_buttons(chat_id, vault, event, &card, links);
        (card, keyboard)
    }

    fn button(
        &mut self,
        chat_id: i64,
        vault: &str,
        text: String,
        action: &ChatAction,
    ) -> Option<InlineButton> {
        let now = vulcan_core::current_utc_timestamp_ms();
        let token = self
            .state
            .store_action(PLATFORM, chat_id, vault, action, now)
            .ok()?;
        Some(InlineButton {
            text,
            callback_data: format!("{CALLBACK_PREFIX}{token}"),
            url: None,
        })
    }

    /// One row per answer, then Snooze and `Open ↗`; an ask the reader may
    /// not answer gets only `Open ↗`.
    fn ask_buttons(
        &mut self,
        chat_id: i64,
        vault: &str,
        ask: &AskView,
        links: &AppLinks,
    ) -> Vec<Vec<InlineButton>> {
        let mut rows = Vec::new();
        let mut last = Vec::new();
        if ask.answerable && ask.state == "pending" {
            for label in &ask.buttons {
                let action = ChatAction::HubAskAnswer {
                    ask: ask.id.clone(),
                    thread: ask.thread.clone(),
                    position: ask.position,
                    choice: label.clone(),
                };
                if let Some(button) =
                    self.button(chat_id, vault, button_label(ask.kind, label), &action)
                {
                    rows.push(vec![button]);
                }
            }
            let snooze = ChatAction::HubAskSnooze {
                thread: ask.thread.clone(),
                position: ask.position,
            };
            last.extend(self.button(chat_id, vault, "⏰ Snooze 1 h".to_string(), &snooze));
        }
        if let Some(url) = links.ask(vault, &ask.id) {
            last.push(InlineButton::link("Open ↗", url));
        }
        if !last.is_empty() {
            rows.push(last);
        }
        rows
    }

    /// Remembers a sent ask card the reader may answer, so it can be
    /// shortened once the ask settles.
    pub(super) fn note_ask_card(
        &mut self,
        chat_id: i64,
        vault: &str,
        event: &FeedEvent,
        message_id: i64,
    ) {
        let Some(ask) = event_ask(event).filter(|ask| ask.answerable && ask.state == "pending")
        else {
            return;
        };
        let _ = self.state.put_hub_ask_card(
            PLATFORM,
            &HubAskCard {
                chat_id,
                message_id,
                vault: vault.to_string(),
                ask: ask.id,
                thread: ask.thread,
                position: ask.position,
                resent: false,
            },
        );
    }

    /// Shortens the cards of asks that settled, wherever they were
    /// answered, and sends once more the card of an ask pending for 12
    /// hours: silently in quiet hours unless it is urgent.
    pub(super) fn follow_ask_cards(
        &mut self,
        chat_id: i64,
        vault: &str,
        human: &str,
        hub: &Hub,
        caller: &HubCaller,
        quiet: bool,
    ) {
        let Ok(cards) = self.state.hub_ask_cards(PLATFORM, chat_id, vault) else {
            return;
        };
        let now = jiff::Timestamp::now();
        for card in cards {
            let ask = match hub.ask_detail(caller, &card.ask, now) {
                Ok(ask) => ask,
                Err(HubError::NotFound(_) | HubError::PermissionDenied(_)) => {
                    let _ = self
                        .state
                        .remove_hub_ask_card(PLATFORM, chat_id, card.message_id);
                    continue;
                }
                Err(_) => continue,
            };
            if ask.settled {
                let _ = self.client.edit_message_text(
                    chat_id,
                    card.message_id,
                    &settled_line(&ask, human),
                );
                let _ = self
                    .state
                    .remove_hub_ask_card(PLATFORM, chat_id, card.message_id);
                continue;
            }
            let waited = parse_time(&ask.created_at)
                .is_some_and(|created| now.duration_since(created) >= RESEND_AFTER);
            if ask.state == "pending" && waited && !card.resent {
                let silent = quiet && ask.urgency != Priority::Urgent;
                self.resend_ask_card(chat_id, vault, &ask, &card, true, silent);
            }
        }
    }

    /// Sends an ask's card again at the bottom of the chat, and shortens
    /// the old one so only one card answers.
    fn resend_ask_card(
        &mut self,
        chat_id: i64,
        vault: &str,
        ask: &AskView,
        old: &HubAskCard,
        resent: bool,
        silent: bool,
    ) {
        let links = self.app_links(vault);
        let event = FeedEvent {
            position: ask.position,
            kind: "post.created".to_string(),
            data: serde_json::json!({ "body": ask.body.clone().unwrap_or_default() }),
        };
        let card = ask_card(vault, &event, ask, "", &links);
        let keyboard = self.ask_buttons(chat_id, vault, ask, &links);
        let Ok(sent) = self.send_card(chat_id, &card.message, &keyboard, silent) else {
            return;
        };
        let _ = self.client.edit_message_text(
            chat_id,
            old.message_id,
            &format!(
                "⤵ Sent again below — Thread: {}",
                card_title(&ask.thread_title)
            ),
        );
        let _ = self
            .state
            .remove_hub_ask_card(PLATFORM, chat_id, old.message_id);
        let _ = self.state.put_hub_ask_card(
            PLATFORM,
            &HubAskCard {
                message_id: sent.message_id,
                resent: resent || old.resent,
                ..old.clone()
            },
        );
        let _ = self.state.set_reply_target(
            PLATFORM,
            chat_id,
            sent.message_id,
            vault,
            &vulcan_app::chat::ChatReplyTarget::HubPost {
                thread: ask.thread.clone(),
                post: ask.id.clone(),
            },
            vulcan_core::current_utc_timestamp_ms(),
        );
    }

    /// The asks waiting for a person in every vault the bot serves them.
    fn needs_me(&self, user: &DaemonBotUser) -> Vec<(String, AskView)> {
        let now = jiff::Timestamp::now();
        let mut asks = Vec::new();
        for vault in &user.vaults {
            let Ok(context) = self.hub_context(user, vault.as_str()) else {
                continue;
            };
            if let Ok(list) = context.hub.asks(&context.caller, AskFilter::NeedsMe, now) {
                // Not the answers still inside their Undo window.
                asks.extend(
                    list.asks
                        .into_iter()
                        .filter(|ask| ask.answerable)
                        .map(|ask| (vault.as_str().to_string(), ask)),
                );
            }
        }
        asks.sort_by(|(_, a), (_, b)| a.deadline.cmp(&b.deadline));
        asks
    }

    fn needs_me_buttons(
        &mut self,
        chat_id: i64,
        asks: &[(String, AskView)],
    ) -> Vec<Vec<InlineButton>> {
        let mut rows = Vec::new();
        for (vault, ask) in asks.iter().take(LISTED_ASKS) {
            let action = ChatAction::HubAskResend {
                ask: ask.id.clone(),
                thread: ask.thread.clone(),
                position: ask.position,
            };
            let mut title: String = single_line(&ask.title).chars().take(40).collect();
            if single_line(&ask.title).chars().count() > 40 {
                title.push('…');
            }
            let label = format!("{} {title}", badge_icon(ask.kind));
            if let Some(button) = self.button(chat_id, vault, label, &action) {
                rows.push(vec![button]);
            }
        }
        rows
    }

    /// Keeps the chat's pinned "Needs me (n)" message current: sent and
    /// pinned when something waits, edited when the list changes, unpinned
    /// when it empties.
    pub(super) fn refresh_needs_me(&mut self, user: &DaemonBotUser) {
        let chat_id = user.telegram_id;
        let asks = self.needs_me(user);
        let key = format!("{PLATFORM}.needs_me.{chat_id}");
        let stored = self.state.adapter_value(&key).ok().flatten();
        let (pinned, signature) = stored
            .as_deref()
            .and_then(|value| value.split_once('|'))
            .map_or((None, ""), |(id, signature)| {
                (id.parse::<i64>().ok(), signature)
            });
        let current: Vec<&str> = asks.iter().map(|(_, ask)| ask.id.as_str()).collect();
        let current = current.join(",");
        if current == signature && (pinned.is_some() || asks.is_empty()) {
            return;
        }
        if asks.is_empty() {
            if let Some(pinned) = pinned {
                let _ = self.client.unpin_chat_message(chat_id, pinned);
                let _ = self
                    .client
                    .edit_message_text(chat_id, pinned, "Nothing needs you.");
            }
            let _ = self.state.set_adapter_value(&key, None);
            return;
        }
        let text = needs_me_text(&asks);
        let keyboard = self.needs_me_buttons(chat_id, &asks);
        // An edit of a list the person deleted fails: send a new one, else
        // the signature would be saved and the list stay lost.
        let edited =
            pinned.filter(
                |pinned| match self.edit_card(chat_id, *pinned, &text, &keyboard) {
                    Ok(()) => true,
                    Err(TelegramError::Api { description, .. }) => {
                        description.contains("message is not modified")
                    }
                    Err(_) => false,
                },
            );
        let message_id = if let Some(pinned) = edited {
            pinned
        } else {
            let Ok(sent) = self.send_card(chat_id, &text, &keyboard, true) else {
                return;
            };
            let _ = self.client.pin_chat_message(chat_id, sent.message_id);
            sent.message_id
        };
        let _ = self
            .state
            .set_adapter_value(&key, Some(&format!("{message_id}|{current}")));
    }

    /// `/asks`: the list of asks waiting, with a button per ask that sends
    /// its card again.
    pub(super) fn hub_asks_command(&mut self, user: &DaemonBotUser, chat_id: i64) {
        if user.hub_human.is_none() {
            let _ = self.client.send_message(
                chat_id,
                "You are not a hub person on this bot; the device owner maps you with --hub-human.",
                &[],
            );
            return;
        }
        let asks = self.needs_me(user);
        let text = needs_me_text(&asks);
        let keyboard = self.needs_me_buttons(chat_id, &asks);
        let _ = self.send_card(chat_id, &text, &keyboard, true);
    }

    /// The buttons of an ask card. Returns the toast to show.
    pub(super) fn press_hub_ask(
        &mut self,
        user: &DaemonBotUser,
        callback: &TelegramCallbackQuery,
        chat_id: i64,
        vault: &str,
        action: &ChatAction,
    ) -> Option<String> {
        let message_id = callback.message.as_ref().map(|message| message.message_id);
        let context = match self.hub_context(user, vault) {
            Ok(context) => context,
            Err(error) => return Some(error),
        };
        let human = user.hub_human.clone().unwrap_or_default();
        let now = jiff::Timestamp::now();
        match action {
            ChatAction::HubAskAnswer {
                ask,
                thread,
                position,
                choice,
            } => {
                let input = AnswerInput {
                    choice: Some(choice.clone()),
                    text: None,
                };
                match context.hub.answer_ask(&context.caller, ask, &input, now) {
                    Ok(outcome) => {
                        let message_id = message_id?;
                        let undo = ChatAction::HubAskRetract {
                            ask: ask.clone(),
                            thread: thread.clone(),
                            position: *position,
                        };
                        let keyboard: Vec<Vec<InlineButton>> = self
                            .button(chat_id, vault, "↩ Undo".to_string(), &undo)
                            .into_iter()
                            .map(|button| vec![button])
                            .collect();
                        let mut text = RichText::new();
                        text.plain(&neutralized(&format!(
                            "✅ {} — Thread: {}",
                            single_line(choice),
                            card_title(&outcome.ask.thread_title)
                        )));
                        let _ = self.edit_card(chat_id, message_id, &text, &keyboard);
                        None
                    }
                    Err(error) => {
                        // Settled elsewhere: the card shrinks and the toast
                        // says what was recorded.
                        if let (Some(message_id), Ok(view)) = (
                            message_id,
                            context.hub.ask_detail(&context.caller, ask, now),
                        ) {
                            if view.state != "pending" {
                                let _ = self.client.edit_message_text(
                                    chat_id,
                                    message_id,
                                    &settled_line(&view, &human),
                                );
                                let _ = self
                                    .state
                                    .remove_hub_ask_card(PLATFORM, chat_id, message_id);
                            }
                        }
                        Some(error.to_string())
                    }
                }
            }
            ChatAction::HubAskRetract {
                ask,
                thread,
                position,
            } => match context.hub.retract_answer(&context.caller, ask, now) {
                Ok(_) => {
                    if let (Some(message_id), Some((event, _))) =
                        (message_id, self.post_event(user, vault, thread, *position))
                    {
                        let links = self.app_links(vault);
                        let (card, keyboard) = self.event_card(chat_id, vault, &event, "", &links);
                        let _ = self.edit_card(chat_id, message_id, &card.message, &keyboard);
                    }
                    Some("Answer taken back.".to_string())
                }
                Err(error) => Some(error.to_string()),
            },
            ChatAction::HubAskSnooze { thread, position } => {
                Some(self.press_ask_snooze(user, chat_id, vault, message_id?, thread, *position))
            }
            ChatAction::HubAskResend {
                ask,
                thread,
                position,
            } => self.press_ask_resend(user, chat_id, vault, ask, thread, *position),
            _ => None,
        }
    }

    /// `⏰ Snooze 1 h`: the card comes back in an hour and shrinks now.
    fn press_ask_snooze(
        &mut self,
        user: &DaemonBotUser,
        chat_id: i64,
        vault: &str,
        message_id: i64,
        thread: &str,
        position: u64,
    ) -> String {
        let toast = self.set_hub_reminder(chat_id, vault, thread, position, message_id, "1h");
        if let Some((event, title)) = self.post_event(user, vault, thread, position) {
            if event_ask(&event).is_some() {
                let _ = self.client.edit_message_text(
                    chat_id,
                    message_id,
                    &format!("⏰ Snoozed for 1 h — Thread: {}", card_title(&title)),
                );
                let _ = self
                    .state
                    .remove_hub_ask_card(PLATFORM, chat_id, message_id);
            }
        }
        toast
    }

    /// A "Needs me" button: the ask's card again, at the bottom.
    fn press_ask_resend(
        &mut self,
        user: &DaemonBotUser,
        chat_id: i64,
        vault: &str,
        ask: &str,
        thread: &str,
        position: u64,
    ) -> Option<String> {
        let human = user.hub_human.clone().unwrap_or_default();
        let Some((event, _)) = self.post_event(user, vault, thread, position) else {
            return Some("That ask is gone.".to_string());
        };
        let Some(view) = event_ask(&event) else {
            return Some("That ask is gone.".to_string());
        };
        if view.state != "pending" {
            return Some(settled_line(&view, &human));
        }
        let old = self
            .state
            .hub_ask_cards(PLATFORM, chat_id, vault)
            .unwrap_or_default()
            .into_iter()
            .filter(|card| card.ask == ask)
            .collect::<Vec<_>>();
        if let Some(first) = old.first() {
            for card in &old[1..] {
                let _ = self
                    .state
                    .remove_hub_ask_card(PLATFORM, chat_id, card.message_id);
            }
            // Asked for by a tap: the person is looking at the chat.
            self.resend_ask_card(chat_id, vault, &view, first, false, true);
        } else {
            let links = self.app_links(vault);
            let (card, keyboard) = self.event_card(chat_id, vault, &event, "", &links);
            if let Ok(sent) = self.send_card(chat_id, &card.message, &keyboard, false) {
                self.note_ask_card(chat_id, vault, &event, sent.message_id);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_read_as_minutes_hours_and_days_ago() {
        let now: jiff::Timestamp = "2026-12-18T12:00:00Z".parse().unwrap();
        let at = |text: &str| text.parse::<jiff::Timestamp>().unwrap();
        assert_eq!(ago(at("2026-12-18T12:00:00Z"), now), "just now");
        assert_eq!(ago(at("2026-12-18T11:58:00Z"), now), "2 min ago");
        assert_eq!(ago(at("2026-12-18T09:00:00Z"), now), "3 h ago");
        assert_eq!(ago(at("2026-12-16T12:00:00Z"), now), "2 d ago");
    }

    #[test]
    fn permission_buttons_carry_their_marks_and_others_an_arrow() {
        assert_eq!(button_label(AskType::Permission, "Allow"), "✅ Allow");
        assert_eq!(button_label(AskType::Permission, "Deny"), "⛔ Deny");
        assert_eq!(button_label(AskType::Decision, "Ship"), "→ Ship");
        assert_eq!(badge(AskType::Ack), "☑️ Ack");
    }

    #[test]
    fn a_settled_deny_is_not_a_green_tick() {
        let ask = |choice: &str| -> AskView {
            serde_json::from_value(serde_json::json!({
                "id": "01A", "thread": "01T", "thread_title": "Claude Code: Bash",
                "position": 1, "state_position": 2,
                "asker": { "display": "agent", "grant": "agent@host" },
                "to": "human:eric", "type": "permission", "title": "Claude Code: Bash",
                "text": false, "deadline": "2026-12-18T13:00:00.000Z", "urgency": "high",
                "origin": "channel", "state": "answered", "settled": true,
                "created_at": "2026-12-18T12:00:00.000Z",
                "answer": {
                    "choice": choice,
                    "by": { "display": "eric", "grant": "telegram@normandy", "human": "eric" },
                    "via": "telegram", "at": "2026-12-18T12:01:00.000Z",
                    "retract_until": "2026-12-18T12:01:05.000Z"
                }
            }))
            .unwrap()
        };
        assert!(settled_line(&ask("Deny"), "eric").starts_with("⛔ Deny · you, via telegram"));
        // The card says who → whom.
        let mut shown = ask("Allow");
        shown.thread_project = Some("vulcan".to_string());
        shown.thread_type = "incident".to_string();
        shown.audience = "eric".to_string();
        shown.starter = Some(shown.asker.clone());
        let event = FeedEvent {
            position: 2,
            kind: "ask.settled".to_string(),
            data: serde_json::json!({ "body": "" }),
        };
        let card = ask_card("grimoire", &event, &shown, "", &AppLinks::default());
        assert!(
            card.message
                .text
                .contains("\nvulcan · Incident · agent@host → eric\nThread: "),
            "{}",
            card.message.text
        );
        assert!(settled_line(&ask("Allow"), "eric").starts_with("✅ Allow"));
    }
}
