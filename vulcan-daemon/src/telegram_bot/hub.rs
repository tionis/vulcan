//! Telegram as the hub's human delivery adapter (`docs/specs/agent-hub.md`
//! §11). A bot user mapped to a hub person (`hub_human`) gets that person's
//! push feed in each of their vaults whose `[hub.humans.<name>] delivery`
//! lists `telegram`; replying to a delivered post posts the reply in its
//! thread as `human:<name>` via `telegram@<device>`.

use std::fmt::Write as _;

use vulcan_app::chat::ChatReplyTarget;
use vulcan_app::hub::{FeedEvent, Hub, HubCaller, PostRequest};
use vulcan_core::{load_vault_config, HubAccess, VaultPaths};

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
                    .send_message(chat_id, &hub_message_text(wiki.id.as_str(), event), &[])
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
    pub(super) fn reply_to_hub_post(
        &mut self,
        user: &DaemonBotUser,
        chat_id: i64,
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
        let text = outcome.unwrap_or_else(|error| error);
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

/// The message for one feed event. Post bodies are quoted as what their
/// sender wrote.
fn hub_message_text(vault: &str, event: &FeedEvent) -> String {
    let data = &event.data;
    if event.kind != "post.created" {
        let changes = data["changes"]
            .as_array()
            .into_iter()
            .flatten()
            .take(20)
            .map(|change| {
                format!(
                    "• {} {}",
                    change["change"].as_str().unwrap_or("changed"),
                    change["path"].as_str().unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        return format!("📝 Changes in {vault}:\n{changes}");
    }
    let sender = data["sender"]["display"].as_str().unwrap_or("someone");
    let place = data["topic"]
        .as_str()
        .map_or_else(|| "direct".to_string(), |topic| format!("#{topic}"));
    let title = data["thread_title"].as_str().unwrap_or_default();
    let mut body: String = data["body"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .take(HUB_BODY_CHARS)
        .collect();
    if data["body"]
        .as_str()
        .is_some_and(|full| full.chars().count() > HUB_BODY_CHARS)
    {
        body.push('…');
    }
    for file in data["attachments"].as_array().into_iter().flatten() {
        let _ = write!(
            body,
            "\n📎 {} ({}, {} bytes)",
            file["name"].as_str().unwrap_or("file"),
            file["type"].as_str().unwrap_or_default(),
            file["size"].as_u64().unwrap_or_default()
        );
    }
    let kind = data["kind"].as_str().unwrap_or("message");
    let question = if data["expects_reply"].as_bool() == Some(true) {
        "\n\n❓ Reply to this message to answer."
    } else {
        "\n\nReply to this message to post in the thread."
    };
    let icon = match data["priority"].as_str() {
        Some("urgent") => "🚨",
        Some("high") => "❗",
        _ => "💬",
    };
    format!("{icon} {sender} · {kind} · {place} · {vault}\n{title}\n\n{body}{question}")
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
                "id": "p1", "thread": "t1", "body": "Merge it?", "kind": "question",
                "expects_reply": true, "priority": "high",
                "sender": {"display": "gandalf-ec (claude-code@normandy)"},
                "thread_title": "Release", "topic": "coordination",
            }),
        };
        let text = hub_message_text("grimoire", &event);
        assert!(text.starts_with("❗ gandalf-ec (claude-code@normandy) · question · #coordination · grimoire\nRelease\n\nMerge it?"), "{text}");
        assert!(text.ends_with("Reply to this message to answer."), "{text}");
        assert_eq!(post_ids(&event), Some(("t1".to_string(), "p1".to_string())));

        let changes = FeedEvent {
            position: 8,
            kind: "subscription.matched".to_string(),
            data: json!({"changes": [{"path": "Projects/A.md", "change": "modified"}]}),
        };
        assert_eq!(
            hub_message_text("grimoire", &changes),
            "📝 Changes in grimoire:\n• modified Projects/A.md"
        );
        assert_eq!(post_ids(&changes), None);
    }
}
