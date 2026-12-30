//! Hub records (design §3.1, slice 3): a person's push feed (`Hub::feed`)
//! turned into `ask`, `message` and `watch` records, and the mutes that
//! hold back a thread or a sender for 7 days (§3.3).
//!
//! Records are built from the feed's own fields only. Their actions name
//! the ask or post they came from; acting on one goes through the same hub
//! calls, with the same authority checks, as answering on the hub, so a
//! notification never grants more than the post or ask it carries.

use super::{ActionTarget, Notification, NotificationAction, NotificationKind, NotificationLevel};
use super::{PermissionAnswer, SUBJECT_MAX};
use crate::hub::{AskType, AskView, FeedEvent, Priority};
use serde::{Deserialize, Serialize};

/// The kinds the hub produces.
pub const HUB_KINDS: [NotificationKind; 3] = [
    NotificationKind::Ask,
    NotificationKind::Message,
    NotificationKind::Watch,
];

/// How long a Mute holds (design §3.3).
pub const MUTE_MS: i64 = 7 * 24 * 60 * 60 * 1_000;

/// What a mute holds back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MuteKind {
    Thread,
    Sender,
}

impl MuteKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Thread => "thread",
            Self::Sender => "sender",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        [Self::Thread, Self::Sender]
            .into_iter()
            .find(|kind| kind.as_str() == value)
    }
}

/// A thread or sender a person muted in one vault, kept in the sender's
/// outbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mute {
    pub person: String,
    pub vault: String,
    pub kind: MuteKind,
    /// A thread ID, or a sender as [`sender_key`] names it.
    pub value: String,
    /// The thread's title or the sender's name, for listings.
    pub label: String,
    pub until_ms: i64,
}

/// The settlement key of ask `ask` in `vault`: answered, expired or
/// withdrawn anywhere, its records settle on every channel.
#[must_use]
pub fn ask_key(vault: &str, ask: &str) -> String {
    format!("ask:{vault}:{ask}")
}

/// The prefix of [`ask_key`] for every ask of `vault`.
#[must_use]
pub fn ask_key_prefix(vault: &str) -> String {
    format!("ask:{vault}:")
}

/// The ask a feed event's post carries, if any.
#[must_use]
pub fn event_ask(event: &FeedEvent) -> Option<AskView> {
    if event.kind != "post.created" || !event.data["ask"].is_object() {
        return None;
    }
    serde_json::from_value(event.data["ask"].clone()).ok()
}

/// The kind of record a feed event makes for its reader: an ask they may
/// answer now is an `ask`; a post for them (in a thread addressed to them
/// or a role they hold, or one they posted in) a `message`; any other post
/// and changes to subscribed paths a `watch`. Asks of their own settling
/// make none.
#[must_use]
pub fn feed_kind(event: &FeedEvent) -> Option<NotificationKind> {
    match event.kind.as_str() {
        "post.created" => {
            let ask = &event.data["ask"];
            if ask["answerable"].as_bool() == Some(true) && ask["state"] == "pending" {
                Some(NotificationKind::Ask)
            } else if event.data["for_you"].as_bool() == Some(true) {
                Some(NotificationKind::Message)
            } else {
                Some(NotificationKind::Watch)
            }
        }
        "subscription.matched" => Some(NotificationKind::Watch),
        _ => None,
    }
}

/// Who a Mute of this post's sender mutes: the person, or the agent's grant.
#[must_use]
pub fn sender_key(data: &serde_json::Value) -> String {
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

/// A post's sender as people read it.
fn sender_label(data: &serde_json::Value) -> String {
    data["sender"]["human"]
        .as_str()
        .or_else(|| data["sender"]["grant"].as_str())
        .unwrap_or("someone")
        .to_string()
}

/// Whether `mutes` hold back `event` in `vault`. An ask the reader may
/// answer, an urgent post and a question in a thread addressed to them (or
/// a role they hold) pass every mute; having posted in a muted thread does
/// not pass it (`docs/specs/chat-interface.md` §7).
#[must_use]
pub fn muted(event: &FeedEvent, vault: &str, mutes: &[Mute]) -> bool {
    if event.kind != "post.created" {
        return false;
    }
    let data = &event.data;
    if feed_kind(event) == Some(NotificationKind::Ask) || data["priority"] == "urgent" {
        return false;
    }
    // Older hubs send no `addressed`: a question without a topic was
    // addressed then.
    let addressed = data["addressed"]
        .as_bool()
        .unwrap_or_else(|| data["topic"].is_null());
    if data["expects_reply"].as_bool() == Some(true) && addressed {
        return false;
    }
    let thread = data["thread"].as_str().unwrap_or_default();
    let sender = sender_key(data);
    mutes.iter().any(|mute| {
        mute.vault == vault
            && match mute.kind {
                MuteKind::Thread => mute.value == thread,
                MuteKind::Sender => mute.value == sender,
            }
    })
}

/// The record of `event` for `person` in `vault`, linked to `link` (the
/// ask's or post's page in the web app). Levels follow hub-attention §5.2:
/// an ask is `notify`, `alert` when urgent and `silent` for an `ack`; a
/// message `notify` (`alert` when urgent); a watched post `silent`
/// (`notify` when high, `alert` when urgent). Records of one hub thread
/// thread together on channels that thread.
#[must_use]
pub fn hub_record(
    vault: &str,
    person: &str,
    event: &FeedEvent,
    link: Option<String>,
) -> Option<Notification> {
    let kind = feed_kind(event)?;
    let dedupe = format!("hub:{vault}:{}", event.position);
    if event.kind == "subscription.matched" {
        return Some(change_record(vault, person, event, dedupe, link));
    }
    let data = &event.data;
    let thread = data["thread"].as_str().unwrap_or_default().to_string();
    let thread_title = data["thread_title"].as_str().unwrap_or_default();
    let priority = data["priority"].as_str().unwrap_or("normal");
    let urgent = priority == Priority::Urgent.as_str();
    if kind == NotificationKind::Ask {
        let ask = event_ask(event)?;
        let level = if urgent || ask.urgency == Priority::Urgent {
            NotificationLevel::Alert
        } else if ask.kind == AskType::Ack {
            NotificationLevel::Silent
        } else {
            NotificationLevel::Notify
        };
        let mut actions = ask
            .buttons
            .iter()
            .map(|label| NotificationAction::Answer {
                choice: label.clone(),
                label: label.clone(),
                permission: (ask.kind == AskType::Permission).then(|| {
                    if label.eq_ignore_ascii_case("allow") {
                        PermissionAnswer::Allow
                    } else {
                        PermissionAnswer::Deny
                    }
                }),
            })
            .collect::<Vec<_>>();
        if ask.text && ask.kind != AskType::Permission {
            actions.push(NotificationAction::Reply);
        }
        actions.push(NotificationAction::Open);
        let record = Notification::new(
            kind,
            level,
            person,
            vault,
            dedupe,
            &ask.title,
            ask_body(&ask),
        )
        .linking(link)
        .threaded(format!("hub:{vault}:{thread}"))
        .settling(ask_key(vault, &ask.id))
        .acting(
            ActionTarget::Ask {
                ask: ask.id.clone(),
                thread,
            },
            actions,
        );
        return Some(record);
    }
    let level = match (kind, priority) {
        (_, "urgent") => NotificationLevel::Alert,
        (NotificationKind::Message, _) | (_, "high") => NotificationLevel::Notify,
        _ => NotificationLevel::Silent,
    };
    let sender = sender_label(data);
    let subject = super::cut(
        &format!("{sender}: {}", single_line(thread_title)),
        SUBJECT_MAX,
    );
    let body = data["body"].as_str().unwrap_or_default().to_string();
    let mut actions = Vec::new();
    if kind == NotificationKind::Message {
        actions.push(NotificationAction::Reply);
    }
    actions.extend([
        NotificationAction::MuteThread,
        NotificationAction::MuteSender,
        NotificationAction::Open,
    ]);
    Some(
        Notification::new(kind, level, person, vault, dedupe, &subject, body)
            .linking(link)
            .threaded(format!("hub:{vault}:{thread}"))
            .acting(
                ActionTarget::Post {
                    thread,
                    post: data["id"].as_str().unwrap_or_default().to_string(),
                    thread_title: thread_title.to_string(),
                    sender: sender_key(data),
                    sender_label: sender,
                },
                actions,
            ),
    )
}

/// The body of an ask's record: who asks, a permission ask's scope whole,
/// then its text.
fn ask_body(ask: &AskView) -> String {
    let asker = ask.asker.human.as_deref().unwrap_or(&ask.asker.grant);
    let mut parts = Vec::new();
    if let Some(scope) = &ask.scope {
        let mut lines = vec![format!("Action: {}", single_line(&scope.action))];
        lines.extend(
            scope
                .target
                .as_deref()
                .map(|target| format!("Target: {}", single_line(target))),
        );
        lines.extend(
            scope
                .cost
                .as_deref()
                .map(|cost| format!("Cost: {}", single_line(cost))),
        );
        parts.push(lines.join("  \n"));
    }
    if let Some(body) = ask.body.as_deref().filter(|body| !body.trim().is_empty()) {
        parts.push(body.trim().to_string());
    }
    parts.push(format!(
        "{} from {} in “{}”.",
        crate::hub::type_label(ask.kind.as_str()),
        single_line(asker),
        single_line(&ask.thread_title)
    ));
    parts.join("\n\n")
}

/// The record of changes to subscribed paths: their paths, and a source
/// change's counts.
fn change_record(
    vault: &str,
    person: &str,
    event: &FeedEvent,
    dedupe: String,
    link: Option<String>,
) -> Notification {
    let data = &event.data;
    let mut lines = Vec::new();
    let source = &data["source"];
    if let Some(name) = source["source"].as_str() {
        lines.push(format!(
            "- source {}: {} added, {} changed, {} removed",
            single_line(name),
            source["added"].as_u64().unwrap_or(0),
            source["changed"].as_u64().unwrap_or(0),
            source["removed"].as_u64().unwrap_or(0)
        ));
    }
    let changes = data["changes"].as_array().map_or(&[][..], Vec::as_slice);
    for change in changes.iter().take(20) {
        lines.push(format!(
            "- {} `{}`",
            change["change"].as_str().unwrap_or("changed"),
            single_line(change["path"].as_str().unwrap_or_default()).replace('`', "'")
        ));
    }
    if changes.len() > 20 {
        lines.push(format!("- and {} more", changes.len() - 20));
    }
    let subject = match changes.len() {
        0 => format!("Changes in {vault}"),
        1 => format!("1 change in {vault}"),
        count => format!("{count} changes in {vault}"),
    };
    Notification::new(
        NotificationKind::Watch,
        NotificationLevel::Silent,
        person,
        vault,
        dedupe,
        &subject,
        lines.join("\n"),
    )
    .linking(link)
}

/// `text` on one line.
fn single_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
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

    fn ask_event(kind: &str, buttons: &[&str], text: bool, urgency: &str) -> FeedEvent {
        post(json!({
            "id": "01POST",
            "thread": "01THREAD",
            "thread_title": "Release",
            "body": "Ship it?",
            "priority": "normal",
            "for_you": true,
            "sender": { "grant": "agent@box" },
            "ask": {
                "id": "01ASK",
                "thread": "01THREAD",
                "thread_title": "Release",
                "thread_type": "chat",
                "audience": "",
                "position": 7,
                "state_position": 7,
                "asker": { "display": "agent@box", "grant": "agent@box" },
                "to": "human:eric",
                "type": kind,
                "title": "Push to main?",
                "body": "Tests pass.",
                "choices": buttons,
                "buttons": buttons,
                "text": text,
                "scope": (kind == "permission").then(|| json!({
                    "action": "git push origin main",
                    "target": "vulcan"
                })),
                "deadline": "2027-01-01T00:00:00Z",
                "urgency": urgency,
                "origin": "mcp",
                "state": "pending",
                "settled": false,
                "created_at": "2026-12-30T00:00:00Z",
                "answerable": true,
                "mine": false
            }
        }))
    }

    #[test]
    fn asks_answer_with_their_buttons_and_settle_by_ask() {
        let event = ask_event("permission", &["Allow", "Deny"], false, "urgent");
        assert_eq!(feed_kind(&event), Some(NotificationKind::Ask));
        let record = hub_record(
            "notes",
            "eric",
            &event,
            Some("https://hub.example/app/notes/hub/ask/01ASK".to_string()),
        )
        .expect("record");
        assert_eq!(record.kind, NotificationKind::Ask);
        assert_eq!(record.level, NotificationLevel::Alert);
        assert_eq!(record.subject, "Push to main?");
        assert!(record.summary.starts_with("Action: git push origin main"));
        assert_eq!(record.settles.as_deref(), Some("ask:notes:01ASK"));
        assert_eq!(record.thread_key(), Some("hub:notes:01THREAD"));
        assert_eq!(record.dedupe, "hub:notes:7");
        assert_eq!(
            record.actions,
            [
                NotificationAction::Answer {
                    choice: "Allow".to_string(),
                    label: "Allow".to_string(),
                    permission: Some(PermissionAnswer::Allow),
                },
                NotificationAction::Answer {
                    choice: "Deny".to_string(),
                    label: "Deny".to_string(),
                    permission: Some(PermissionAnswer::Deny),
                },
                NotificationAction::Open,
            ]
        );
        let question = hub_record(
            "notes",
            "eric",
            &ask_event("question", &[], true, "normal"),
            None,
        )
        .expect("record");
        assert_eq!(question.level, NotificationLevel::Notify);
        assert_eq!(
            question.actions,
            [NotificationAction::Reply, NotificationAction::Open]
        );
        let ack = hub_record(
            "notes",
            "eric",
            &ask_event("ack", &["OK"], false, "normal"),
            None,
        )
        .expect("record");
        assert_eq!(ack.level, NotificationLevel::Silent);
    }

    #[test]
    fn posts_are_messages_or_watches_and_mutes_hold_only_what_they_may() {
        let message = post(json!({
            "id": "01POST",
            "thread": "01THREAD",
            "thread_title": "Weekly\nreview",
            "body": "Done with the report.\n\nDetails follow.",
            "priority": "normal",
            "for_you": true,
            "addressed": true,
            "sender": { "grant": "agent@box" }
        }));
        let record = hub_record("notes", "eric", &message, None).expect("record");
        assert_eq!(record.kind, NotificationKind::Message);
        assert_eq!(record.level, NotificationLevel::Notify);
        assert_eq!(record.subject, "agent@box: Weekly review");
        assert_eq!(record.summary, "Done with the report.");
        assert_eq!(record.settles, None);
        assert_eq!(record.actions[0], NotificationAction::Reply);
        let mut watched = message.clone();
        watched.data["for_you"] = json!(false);
        let record = hub_record("notes", "eric", &watched, None).expect("record");
        assert_eq!(record.kind, NotificationKind::Watch);
        assert_eq!(record.level, NotificationLevel::Silent);
        assert_eq!(
            record.actions,
            [
                NotificationAction::MuteThread,
                NotificationAction::MuteSender,
                NotificationAction::Open
            ]
        );

        let mute = |kind, value: &str| Mute {
            person: "eric".to_string(),
            vault: "notes".to_string(),
            kind,
            value: value.to_string(),
            label: String::new(),
            until_ms: i64::MAX,
        };
        let by_thread = [mute(MuteKind::Thread, "01THREAD")];
        assert!(muted(&message, "notes", &by_thread));
        assert!(!muted(&message, "other", &by_thread));
        assert!(muted(
            &message,
            "notes",
            &[mute(MuteKind::Sender, "agent@box")]
        ));
        let mut urgent = message.clone();
        urgent.data["priority"] = json!("urgent");
        assert!(!muted(&urgent, "notes", &by_thread));
        let mut question = message.clone();
        question.data["expects_reply"] = json!(true);
        assert!(!muted(&question, "notes", &by_thread));
        let ask = ask_event("permission", &["Allow", "Deny"], false, "normal");
        assert!(!muted(&ask, "notes", &by_thread));
    }

    #[test]
    fn changes_are_silent_watches_listing_their_paths() {
        let event = FeedEvent {
            position: 9,
            kind: "subscription.matched".to_string(),
            data: json!({ "changes": [
                { "change": "modified", "path": "Projects/A.md" },
                { "change": "added", "path": "Projects/B.md" }
            ] }),
        };
        let record = hub_record("notes", "eric", &event, None).expect("record");
        assert_eq!(record.kind, NotificationKind::Watch);
        assert_eq!(record.level, NotificationLevel::Silent);
        assert_eq!(record.subject, "2 changes in notes");
        assert!(record.body.contains("- added `Projects/B.md`"));
        let settled = FeedEvent {
            position: 10,
            kind: "ask.settled".to_string(),
            data: json!({}),
        };
        assert_eq!(hub_record("notes", "eric", &settled, None), None);
    }
}
