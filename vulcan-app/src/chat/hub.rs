//! The hub from a chat: `/post`, `/inbox` and `/hub` replies built over
//! the shared hub views (`docs/specs/chat-interface.md` §4.2–4.4). The
//! adapter resolves the person's caller, runs the hub call and sends what
//! these functions build; nothing here knows the chat platform.

use std::fmt::Write as _;

use super::{ChatAction, ChatButton, ChatReply, ChatReplyTarget};
use crate::hub::{
    sanitize_title, Address, AddressView, HubSummary, InboxThreads, PostRequest, ThreadTail,
};

/// Agent text inert in a chat: bidirectional formatting characters removed
/// and a `/` that starts a word followed by a zero-width joiner, so a tap
/// on `/undo` inside an agent's post runs nothing.
#[must_use]
pub fn inert_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at_word_start = true;
    for character in text.chars() {
        if matches!(
            character,
            '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        ) {
            continue;
        }
        out.push(character);
        if character == '/' && at_word_start {
            out.push('\u{200D}');
        }
        at_word_start = character.is_whitespace();
    }
    out
}

/// A one-line label from agent text, at most `max` characters.
fn label(text: &str, max: usize) -> String {
    let line = inert_text(&sanitize_title(text));
    if line.chars().count() <= max {
        return line;
    }
    let mut short: String = line.chars().take(max.saturating_sub(1)).collect();
    short.push('…');
    short
}

/// The address a person typed: `@role`, a bare role name, `topic:<name>`,
/// `human:<name>` or `grant:<name>`, checked against what they may post
/// to. Unknown names and typos are errors, never captures.
pub fn resolve_address(typed: &str, addresses: &[AddressView]) -> Result<String, String> {
    let typed = typed.trim();
    let wanted = if typed.contains(':') || typed.starts_with('@') {
        typed.to_string()
    } else {
        format!("@{typed}")
    };
    let wanted = wanted
        .strip_prefix("role:")
        .map_or(wanted.clone(), |role| format!("@{role}"));
    if wanted.parse::<Address>().is_ok()
        && (addresses.iter().any(|address| address.address == wanted)
            || wanted.starts_with("grant:"))
    {
        return Ok(wanted);
    }
    let known = addresses
        .iter()
        .map(|address| address.address.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    Err(if known.is_empty() {
        format!("You may not post to `{typed}`, nor to anything else here.")
    } else {
        format!("You may not post to `{typed}`. You may post to: {known}.")
    })
}

/// The post a person's text makes: with several lines, the first is the
/// title.
#[must_use]
pub fn post_request(address: &str, text: &str) -> Option<PostRequest> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let to = address.parse().ok()?;
    let (title, body) = match text.split_once('\n') {
        Some((first, rest)) if !rest.trim().is_empty() && !sanitize_title(first).is_empty() => {
            (Some(sanitize_title(first)), rest.trim().to_string())
        }
        _ => (None, text.to_string()),
    };
    Some(PostRequest {
        to: Some(to),
        title,
        body,
        ..PostRequest::default()
    })
}

/// `/post` without an address: one button per address, each asking for
/// the message.
#[must_use]
pub fn addresses_reply(vault: &str, addresses: &[AddressView]) -> ChatReply {
    if addresses.is_empty() {
        return ChatReply::text(format!("You may not post to the hub of {vault}."));
    }
    let buttons = addresses
        .iter()
        .take(20)
        .map(|address| ChatButton {
            label: match &address.description {
                Some(description) => {
                    format!("{} — {}", address.address, label(description, 40))
                }
                None => address.address.clone(),
            },
            action: ChatAction::HubCompose {
                address: address.address.clone(),
            },
        })
        .collect();
    ChatReply {
        text: format!("Post to which address in {vault}? Or send /post <address> <message>."),
        buttons,
        ..ChatReply::default()
    }
}

/// The prompt that asks for a message to `address`, and the placeholder
/// shown in the input field.
#[must_use]
pub fn compose_prompt(vault: &str, address: &str) -> (String, String) {
    (
        format!(
            "Reply with your message to {address} in {vault}. The first line is the title when there are several."
        ),
        format!("Message to {address}"),
    )
}

/// The confirmation of a new thread: replying to it continues the thread.
#[must_use]
pub fn posted_reply(
    vault: &str,
    address: &str,
    title: &str,
    thread: &str,
    post: &str,
) -> ChatReply {
    ChatReply {
        text: format!(
            "Posted “{}” to {address} in {vault}. Reply to this message to continue the thread.",
            label(title, 80)
        ),
        reply_target: Some(ChatReplyTarget::HubPost {
            thread: thread.to_string(),
            post: post.to_string(),
        }),
        ..ChatReply::default()
    }
}

/// `/inbox`: unread threads, newest first, with a button to read each, to
/// answer a waiting question, and to mark them all read.
#[must_use]
pub fn inbox_reply(vault: &str, threads: &InboxThreads) -> ChatReply {
    if threads.is_empty() {
        return ChatReply::text(format!("Nothing unread in the hub of {vault}."));
    }
    let mut text = format!("Unread in the hub of {vault} ({}):", threads.unread_items);
    let mut buttons = Vec::new();
    for (index, entry) in threads.threads.iter().enumerate() {
        let number = index + 1;
        // Who → whom (`docs/specs/hub-rethink.md` §4.3), never "direct".
        let place = label(&entry.thread.header(), 120);
        let _ = write!(
            text,
            "\n\n{number}. {} ({place}): {} unread, last from {}",
            label(&entry.thread.title, 80),
            entry.unread,
            label(&entry.last_sender.display, 60)
        );
        if let Some(question) = &entry.question {
            let _ = write!(text, "\n   ❓ {}", label(&question.body, 120));
            buttons.push(ChatButton {
                label: format!("Answer {number}"),
                action: ChatAction::HubAnswer {
                    thread: entry.thread.id.clone(),
                    post: question.id.clone(),
                },
            });
        }
        buttons.push(ChatButton {
            label: format!("Read {number}"),
            action: ChatAction::HubRead {
                thread: entry.thread.id.clone(),
            },
        });
    }
    let unlisted = threads
        .total_threads
        .saturating_sub(threads.threads.len() as u64);
    if unlisted > 0 {
        let _ = write!(text, "\n\n{unlisted} older threads are not shown.");
    }
    // "Mark all read" clears these too, so they are named.
    if let Some(others) = threads.others_line() {
        // With no thread listed there is nothing to add to: no "plus".
        let others = if threads.threads.is_empty() {
            others.strip_prefix("plus ").unwrap_or(&others).to_string()
        } else {
            others
        };
        let _ = write!(text, "\n\n{others}, shown in the web app's inbox.");
    }
    if threads.read_through > threads.position {
        buttons.push(ChatButton {
            label: "Mark all read".to_string(),
            action: ChatAction::HubMarkRead {
                through: threads.read_through,
            },
        });
    }
    ChatReply {
        text,
        buttons,
        ..ChatReply::default()
    }
}

/// The prompt that asks for an answer to a thread's question.
#[must_use]
pub fn answer_prompt(vault: &str, title: &str) -> (String, String) {
    (
        format!(
            "Reply with your answer to “{}” in {vault}.",
            label(title, 80)
        ),
        "Your answer".to_string(),
    )
}

/// A thread's newest posts; replying answers its newest post, unless the
/// thread is read only through the operator view.
#[must_use]
pub fn tail_reply(vault: &str, tail: &ThreadTail) -> ChatReply {
    let mut text = format!(
        "“{}” in {vault} ({}):",
        label(&tail.thread.title, 80),
        tail.thread.state
    );
    if tail.earlier > 0 {
        let _ = write!(text, "\n({} earlier posts)", tail.earlier);
    }
    for post in &tail.posts {
        let body: String = post.body.chars().take(600).collect();
        let cut = if post.body.chars().count() > 600 {
            "…"
        } else {
            ""
        };
        let _ = write!(
            text,
            "\n\n{} · {}:\n{}{cut}",
            label(&post.sender.display, 60),
            post.kind,
            inert_text(body.trim())
        );
    }
    if tail.read_only {
        text.push_str("\n\nYou read this thread through the operator view and cannot post in it.");
        return ChatReply {
            text,
            ..ChatReply::default()
        };
    }
    text.push_str("\n\nReply to this message to post in the thread.");
    ChatReply {
        text,
        reply_target: tail.posts.last().map(|post| ChatReplyTarget::HubPost {
            thread: tail.thread.id.clone(),
            post: post.id.clone(),
        }),
        ..ChatReply::default()
    }
}

/// One line of `/hub` for one vault.
#[must_use]
pub fn summary_line(vault: &str, summary: &HubSummary) -> String {
    format!(
        "{vault}: {} unread, {} waiting on you, {} scheduled",
        summary.unread, summary.questions, summary.scheduled
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::{parse_chat_message, ChatCommand};
    use crate::hub::{InboxThread, PostView, Priority, SenderView, ThreadView};

    fn address(address: &str, kind: &str) -> AddressView {
        AddressView {
            address: address.to_string(),
            kind: kind.to_string(),
            name: address.trim_start_matches('@').to_string(),
            description: None,
        }
    }

    #[test]
    fn hub_commands_parse_and_inbox_text_still_captures() {
        assert_eq!(
            parse_chat_message("/post"),
            ChatCommand::Post {
                address: None,
                text: String::new()
            }
        );
        assert_eq!(
            parse_chat_message("/post @dispatcher look\nat this"),
            ChatCommand::Post {
                address: Some("@dispatcher".to_string()),
                text: "look\nat this".to_string()
            }
        );
        assert_eq!(parse_chat_message("/inbox"), ChatCommand::HubInbox);
        assert_eq!(
            parse_chat_message("/inbox buy milk"),
            ChatCommand::Capture {
                text: "buy milk".to_string()
            }
        );
        assert_eq!(parse_chat_message("/hub"), ChatCommand::Hub);
        assert_eq!(parse_chat_message("/unmute"), ChatCommand::HubUnmute);
    }

    #[test]
    fn typed_addresses_resolve_only_to_what_the_person_may_post_to() {
        let addresses = [
            address("@dispatcher", "role"),
            address("topic:feedback", "topic"),
        ];
        assert_eq!(
            resolve_address("dispatcher", &addresses).unwrap(),
            "@dispatcher"
        );
        assert_eq!(
            resolve_address("role:dispatcher", &addresses).unwrap(),
            "@dispatcher"
        );
        assert_eq!(
            resolve_address("topic:feedback", &addresses).unwrap(),
            "topic:feedback"
        );
        let typo = resolve_address("@dispatchr", &addresses).unwrap_err();
        assert!(typo.contains("@dispatcher, topic:feedback"), "{typo}");
        assert!(resolve_address("human:ana", &addresses).is_err());
        assert!(resolve_address("anything", &[])
            .unwrap_err()
            .contains("nor to anything"));

        let request = post_request("@dispatcher", "Build broken\nSee CI run 12").unwrap();
        assert_eq!(request.title.as_deref(), Some("Build broken"));
        assert_eq!(request.body, "See CI run 12");
        let request = post_request("@dispatcher", "one line").unwrap();
        assert_eq!((request.title, request.body.as_str()), (None, "one line"));
        assert!(post_request("@dispatcher", "  ").is_none());
    }

    #[test]
    fn an_inbox_of_changes_only_is_not_empty_and_names_them() {
        // Only changes are unread: not "nothing", and "Mark all read"
        // names the one it clears; the second lies past `read_through`
        // (an answer hold), so it is not counted.
        let event = |position: u64| -> crate::hub::InboxEvent {
            serde_json::from_value(serde_json::json!({
                "position": position, "id": format!("e{position}"), "type": "wiki.changed",
                "subscription": "s1", "time": "2026-12-19T09:00:00Z",
                "changes": [{"path": "A.md", "change": "modified"}]
            }))
            .unwrap()
        };
        let others = InboxThreads {
            threads: Vec::new(),
            position: 3,
            read_through: 12,
            unread: 0,
            total_threads: 0,
            events: vec![event(12), event(20)],
            asks: Vec::new(),
            unread_items: 1,
        };
        let reply = inbox_reply("grimoire", &others);
        assert!(reply.text.contains("(1)"), "{}", reply.text);
        assert!(
            reply.text.contains("\n\n1 vault change, shown"),
            "{}",
            reply.text
        );
        assert_eq!(
            reply.buttons.last().map(|b| b.action.clone()),
            Some(ChatAction::HubMarkRead { through: 12 })
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)] // one reply, every part of it
    fn inbox_replies_offer_answers_reads_and_mark_read() {
        let post = |id: &str, body: &str| PostView {
            id: id.to_string(),
            position: 9,
            thread: "t1".to_string(),
            sender: SenderView {
                display: "gandalf (claude-code@x)".to_string(),
                grant: "claude-code@x".to_string(),
                session: None,
                session_self_declared: false,
                human: None,
            },
            kind: "question".to_string(),
            body: body.to_string(),
            expects_reply: true,
            priority: Priority::Normal,
            reply_to: None,
            resolve: None,
            refs: Vec::new(),
            attachments: Vec::new(),
            choices: Vec::new(),
            answer: None,
            ask: None,
            ask_answer: None,
            answer_retracted: false,
            time: "2026-12-17T10:00:00Z".to_string(),
        };
        let thread = ThreadView {
            id: "t1".to_string(),
            topic: None,
            title: "Release".to_string(),
            started_for: "@owner".to_string(),
            state: "open".to_string(),
            posts: 1,
            participants: Vec::new(),
            created_at: String::new(),
            updated_at: String::new(),
            last_position: 9,
            task: None,
            task_slug: None,
            read_only: false,
            thread_type: "chat".to_string(),
            shown_type: "ask".to_string(),
            audience: "@owner".to_string(),
            project: Some("vulcan".to_string()),
            starter: Some(post("p1", "").sender),
            ..ThreadView::default()
        };
        let threads = InboxThreads {
            threads: vec![InboxThread {
                thread: thread.clone(),
                unread: 1,
                last_sender: post("p1", "").sender,
                last_position: 9,
                question: Some(post("p1", "Run /undo first?")),
            }],
            position: 3,
            read_through: 9,
            unread: 1,
            total_threads: 2,
            events: Vec::new(),
            asks: Vec::new(),
            unread_items: 1,
        };
        let reply = inbox_reply("grimoire", &threads);
        assert!(
            reply
                .text
                .contains("1. Release (vulcan · ask · gandalf (claude-code@x) → @owner): 1 unread"),
            "{}",
            reply.text
        );
        assert!(reply.text.contains("/\u{200D}undo"), "{}", reply.text);
        assert!(reply.text.contains("1 older threads"), "{}", reply.text);
        let actions: Vec<_> = reply.buttons.iter().map(|b| b.action.clone()).collect();
        assert_eq!(
            actions,
            [
                ChatAction::HubAnswer {
                    thread: "t1".to_string(),
                    post: "p1".to_string()
                },
                ChatAction::HubRead {
                    thread: "t1".to_string()
                },
                ChatAction::HubMarkRead { through: 9 },
            ]
        );

        let mut shown = ThreadTail {
            thread,
            posts: vec![post("p1", "Ship?")],
            earlier: 2,
            read_only: false,
        };
        let tail = tail_reply("grimoire", &shown);
        assert!(tail.text.contains("(2 earlier posts)"));
        assert_eq!(
            tail.reply_target,
            Some(ChatReplyTarget::HubPost {
                thread: "t1".to_string(),
                post: "p1".to_string()
            })
        );
        // Through the operator view there is nothing to reply to.
        shown.read_only = true;
        let tail = tail_reply("grimoire", &shown);
        assert!(tail.text.contains("operator view"), "{}", tail.text);
        assert_eq!(tail.reply_target, None);
    }
}
