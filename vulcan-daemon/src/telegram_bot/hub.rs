//! Telegram as the hub's human delivery adapter (`docs/specs/agent-hub.md`
//! §11). A bot user mapped to a hub person (`hub_human`) gets that person's
//! push feed in each of their vaults whose `[hub.humans.<name>] delivery`
//! lists `telegram`; replying to a delivered post posts the reply in its
//! thread as `human:<name>` via `telegram@<device>`.

use std::fmt::Write as _;

use vulcan_app::chat::ChatReplyTarget;
use vulcan_app::hub::{FeedEvent, Hub, HubCaller, PostRequest};
use vulcan_core::{load_vault_config, HubAccess, VaultPaths};

use super::render::{agent_text, clip_units, single_line, utf16_len, RichText, MAX_MESSAGE_UNITS};
use super::{sanitize_error, user_guard, Bot, PLATFORM};
use crate::registry::{DaemonBotUser, WikiRegistration};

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
        let Some(after) = offset.and_then(|offset| u64::try_from(offset).ok()) else {
            // The first round starts at the hub's end, not its history.
            if let Ok(bounds) = hub.store().bounds() {
                let tail = bounds.next.saturating_sub(1);
                let _ = self
                    .state
                    .set_offset(&key, i64::try_from(tail).unwrap_or(i64::MAX));
            }
            return;
        };
        let Ok(page) = hub.feed(&caller, after, HUB_BATCH, jiff::Timestamp::now()) else {
            return;
        };
        let chat_id = user.telegram_id;
        for event in &page.events {
            let Ok(message) =
                self.client
                    .send_rich(chat_id, &hub_message(wiki.id.as_str(), event), &[], false)
            else {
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
        .bold(&format!("{icon} {sender} · {kind} · {place} · {vault}"))
        .plain("\n");
    // The hint goes first in the budget, so a long body is cut instead.
    let hint = if question {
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
