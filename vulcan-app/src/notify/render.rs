//! How a notification reads as a mail (design §6.1–6.2): the subject with
//! its level prefix, filter and threading headers, and a plain-text and an
//! HTML part from the sanitized Markdown. Raw HTML in bodies is shown as
//! text, links are kept only when they are `https:` or `mailto:` (shown
//! with their host), and images are never loaded.

use super::{NotificationDetail, NotificationLevel, Rendered};
use crate::hub::markdown::{image_name, safe_link, strip_invisible, LinkPolicy};
use pulldown_cmark::{CowStr, Event, Parser, Tag, TagEnd};
use std::fmt::Write as _;

/// A mail ready for a transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailContent {
    pub subject: String,
    /// `X-Vulcan-*` and `List-Id`, in order.
    pub headers: Vec<(String, String)>,
    /// This mail's `Message-ID`, with angle brackets.
    pub message_id: String,
    /// The thread's first `Message-ID`, for `In-Reply-To` and `References`,
    /// when this mail follows it.
    pub in_reply_to: Option<String>,
    pub text: String,
    pub html: String,
}

/// Renders `notification` as a mail from an address at `domain`.
#[must_use]
pub fn render_email(rendered: &Rendered<'_>, domain: &str) -> EmailContent {
    let record = rendered.notification;
    let vault = header_text(&record.vault);
    let kind = record.kind.label();
    let prefix = match record.level {
        NotificationLevel::Alert => "[urgent] ",
        NotificationLevel::Silent => "[fyi] ",
        NotificationLevel::Notify | NotificationLevel::Feed => "",
    };
    let subject = match rendered.detail {
        NotificationDetail::Minimal => format!("{prefix}{kind} · {vault}"),
        NotificationDetail::Full | NotificationDetail::Title => {
            format!("{prefix}{kind}: {} · {vault}", header_text(&record.subject))
        }
    };
    let headers = mail_headers(record, &vault);
    let own = format!("<{}@{domain}>", record.id.to_ascii_lowercase());
    let (message_id, in_reply_to) = match record.thread_key() {
        Some(thread) => {
            let root = format!("<{}@{domain}>", thread_token(&record.vault, thread));
            if rendered.follows_thread {
                (own, Some(root))
            } else {
                (root, None)
            }
        }
        None => (own, None),
    };
    let link = record.link.as_deref();
    let body = match rendered.detail {
        NotificationDetail::Full if !record.body.trim().is_empty() => record.body.as_str(),
        NotificationDetail::Full => record.summary.as_str(),
        NotificationDetail::Title | NotificationDetail::Minimal => "",
    };
    let footer = format!(
        "Vulcan · {} · {} · {}",
        record.kind.as_str(),
        record.level.as_str(),
        vault
    );
    let mut text = String::new();
    let fallback = "Sent by email because Home Assistant was unreachable.";
    if rendered.fallback {
        let _ = write!(text, "{fallback}\n\n");
    }
    if let Some(link) = link {
        let _ = write!(text, "Open: {link}\n\n");
    }
    if !body.is_empty() {
        text.push_str(&strip_invisible(body.trim()));
        text.push_str("\n\n");
    }
    text.push_str("-- \n");
    text.push_str(&footer);
    text.push('\n');
    let mut html =
        String::from("<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"></head><body>\n");
    if rendered.fallback {
        let _ = writeln!(html, "<p><em>{fallback}</em></p>");
    }
    if let Some(link) = link {
        let host = url::Url::parse(link)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .unwrap_or_default();
        let _ = writeln!(
            html,
            "<p><a href=\"{}\">Open</a> ({})</p>",
            attribute(link),
            escape(&host)
        );
    }
    if !body.is_empty() {
        if record.plain_text {
            html.push_str(&plain_html(body));
        } else {
            html.push_str(&body_html(body));
        }
    }
    let _ = write!(
        html,
        "<p style=\"color:#777;font-size:smaller\">{}</p>\n</body></html>\n",
        escape(&footer)
    );
    EmailContent {
        subject,
        headers,
        message_id,
        in_reply_to,
        text,
        html,
    }
}

/// The filter headers of a mail: `X-Vulcan-*` and `List-Id`.
fn mail_headers(record: &super::Notification, vault: &str) -> Vec<(String, String)> {
    vec![
        (
            "X-Vulcan-Kind".to_string(),
            record.kind.as_str().to_string(),
        ),
        (
            "X-Vulcan-Level".to_string(),
            record.level.as_str().to_string(),
        ),
        ("X-Vulcan-Vault".to_string(), vault.to_string()),
        (
            "List-Id".to_string(),
            format!("<{}.{}.vulcan>", record.kind.as_str(), list_label(vault)),
        ),
    ]
}

/// `value` without line breaks, control or bidirectional characters, so it
/// can stand in a header.
#[must_use]
pub fn header_text(value: &str) -> String {
    strip_invisible(value)
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The vault as a `List-Id` label: lowercase ASCII letters, digits and `-`.
fn list_label(vault: &str) -> String {
    let label = vault
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>();
    let label = label.trim_matches('-');
    if label.is_empty() {
        "vault".to_string()
    } else {
        label.to_string()
    }
}

/// A stable token for one thread of one vault.
fn thread_token(vault: &str, thread: &str) -> String {
    let hash = blake3::hash(format!("{vault}\n{thread}").as_bytes());
    format!("thread-{}", &hash.to_hex()[..32])
}

/// A plain-text body as HTML: escaped, its line breaks kept, nothing
/// linked.
fn plain_html(source: &str) -> String {
    format!(
        "<div style=\"white-space:pre-wrap\">{}</div>\n",
        escape(&strip_invisible(source.trim()))
    )
}

/// Body Markdown as HTML with nothing that acts.
fn body_html(source: &str) -> String {
    let policy = LinkPolicy::default();
    let mut events: Vec<Event<'_>> = Vec::new();
    let mut links: Vec<Option<String>> = Vec::new();
    let mut image: Option<(String, String)> = None;
    let mut options = vulcan_core::fragment_parser_options();
    options.remove(pulldown_cmark::Options::ENABLE_FOOTNOTES);
    for event in Parser::new_ext(source, options) {
        if let Some((alt, destination)) = image.as_mut() {
            match event {
                Event::End(TagEnd::Image) => {
                    let name = image_name(alt, destination);
                    events.push(Event::Text(CowStr::from(format!("🖼 {name}"))));
                    image = None;
                }
                Event::Text(text) | Event::Code(text) => alt.push_str(&text),
                _ => {}
            }
            continue;
        }
        match event {
            Event::Start(Tag::Image { dest_url, .. }) => {
                image = Some((String::new(), dest_url.to_string()));
            }
            Event::Start(Tag::Link { dest_url, .. }) => {
                let kept = mail_link(&dest_url, &policy);
                if let Some((href, _)) = &kept {
                    events.push(Event::InlineHtml(CowStr::from(format!(
                        "<a href=\"{}\">",
                        attribute(href)
                    ))));
                }
                links.push(kept.map(|(_, host)| format!("</a> ({})", escape(&host))));
            }
            Event::End(TagEnd::Link) => {
                if let Some(Some(close)) = links.pop() {
                    events.push(Event::InlineHtml(CowStr::from(close)));
                }
            }
            Event::Html(raw) | Event::InlineHtml(raw) => events.push(Event::Text(raw)),
            other => events.push(other),
        }
    }
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, events.into_iter());
    html
}

/// The address and shown host of a link a mail may keep: `https:` (as the
/// hub's link rules allow it) or `mailto:`.
fn mail_link(raw: &str, policy: &LinkPolicy<'_>) -> Option<(String, String)> {
    let cleaned = strip_invisible(raw);
    if let Some(address) = cleaned.trim().strip_prefix("mailto:") {
        let url = url::Url::parse(&format!("mailto:{address}")).ok()?;
        let host = address.rsplit_once('@')?.1.split('?').next()?.to_string();
        return Some((url.to_string(), host));
    }
    safe_link(&cleaned, policy)
        .filter(|link| link.href.starts_with("https:"))
        .map(|link| (link.href, link.host))
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn attribute(value: &str) -> String {
    escape(value).replace('"', "&quot;").replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::{Notification, NotificationKind};

    fn record(level: NotificationLevel) -> Notification {
        Notification::new(
            NotificationKind::Sync,
            level,
            "eric",
            "My Vault",
            "sync:1",
            "Sync failed\r\nBcc: someone \u{202E}evil",
            "Pull failed: [details](https://forge.example/x), [bad](javascript:alert(1)), \
             [plain](http://insecure.example/), <script>alert(1)</script> \
             ![tracker](https://track.example/p.png) [mail](mailto:eric@example.org)",
        )
        .linking(Some("https://hub.example/app/My%20Vault/".to_string()))
        .settling("problem-1")
    }

    fn render(record: &Notification, detail: NotificationDetail, follows: bool) -> EmailContent {
        render_email(
            &Rendered {
                notification: record,
                detail,
                quiet: false,
                recipient: "eric@example.org",
                follows_thread: follows,
                actions: &[],
                fallback: false,
            },
            "notify.example.org",
        )
    }

    #[test]
    fn a_fallback_mail_says_why_it_came_by_email() {
        let record = record(NotificationLevel::Notify);
        let mail = render_email(
            &Rendered {
                notification: &record,
                detail: NotificationDetail::Title,
                quiet: false,
                recipient: "eric@example.org",
                follows_thread: false,
                actions: &[],
                fallback: true,
            },
            "notify.example.org",
        );
        assert!(mail
            .text
            .starts_with("Sent by email because Home Assistant was unreachable."));
        assert!(mail.html.contains("<em>Sent by email because"));
        assert!(!render(&record, NotificationDetail::Title, false)
            .text
            .contains("unreachable"));
    }

    #[test]
    fn subjects_carry_the_level_kind_and_vault_without_header_injection() {
        let alert = render(
            &record(NotificationLevel::Alert),
            NotificationDetail::Full,
            false,
        );
        assert_eq!(
            alert.subject,
            "[urgent] Sync: Sync failed Bcc: someone evil · My Vault"
        );
        let silent = render(
            &record(NotificationLevel::Silent),
            NotificationDetail::Minimal,
            false,
        );
        assert_eq!(silent.subject, "[fyi] Sync · My Vault");
        assert!(alert
            .headers
            .contains(&("List-Id".to_string(), "<sync.my-vault.vulcan>".to_string())));
        assert!(alert
            .headers
            .contains(&("X-Vulcan-Level".to_string(), "alert".to_string())));
    }

    #[test]
    fn plain_text_bodies_link_nothing_and_keep_their_lines() {
        let record = record(NotificationLevel::Notify).plain();
        let mail = render(&record, NotificationDetail::Full, false);
        assert!(
            !mail.html.contains("<a href=\"https://forge.example"),
            "{}",
            mail.html
        );
        assert!(!mail.html.contains("<script>"));
        assert!(mail.html.contains("[details](https://forge.example/x)"));
        assert!(mail.html.contains("&lt;script&gt;"));
        assert!(mail.html.contains("white-space:pre-wrap"));
        assert!(!mail.html.contains("<img"));
        // The "Open" link is the record's own, and a forwarded record has
        // none; this one keeps it.
        assert!(mail
            .html
            .contains("<a href=\"https://hub.example/app/My%20Vault/\">Open</a>"));
        assert!(mail.text.contains("[details](https://forge.example/x)"));
    }

    #[test]
    fn bodies_keep_only_https_and_mailto_links_and_escape_html() {
        let mail = render(
            &record(NotificationLevel::Notify),
            NotificationDetail::Full,
            false,
        );
        assert!(mail
            .html
            .contains("<a href=\"https://hub.example/app/My%20Vault/\">Open</a> (hub.example)"));
        assert!(mail
            .html
            .contains("<a href=\"https://forge.example/x\">details</a> (forge.example)"));
        assert!(mail
            .html
            .contains("<a href=\"mailto:eric@example.org\">mail</a> (example.org)"));
        assert!(!mail.html.contains("javascript:"));
        assert!(!mail.html.contains("href=\"http://insecure"));
        assert!(!mail.html.contains("<script>"));
        assert!(mail.html.contains("&lt;script&gt;"));
        assert!(!mail.html.contains("<img"));
        assert!(mail.html.contains("🖼 tracker"));
        assert!(mail
            .text
            .starts_with("Open: https://hub.example/app/My%20Vault/\n"));
        let title = render(
            &record(NotificationLevel::Notify),
            NotificationDetail::Title,
            false,
        );
        assert!(!title.text.contains("Pull failed"));
        assert!(!title.html.contains("Pull failed"));
    }

    #[test]
    fn mails_of_one_thread_reply_to_its_first() {
        let first = render(
            &record(NotificationLevel::Notify),
            NotificationDetail::Full,
            false,
        );
        let later_record = record(NotificationLevel::Silent);
        let later = render(&later_record, NotificationDetail::Full, true);
        assert_eq!(
            later.in_reply_to.as_deref(),
            Some(first.message_id.as_str())
        );
        assert_ne!(later.message_id, first.message_id);
        assert!(first.message_id.ends_with("@notify.example.org>"));
        let unthreaded = Notification::new(
            NotificationKind::Digest,
            NotificationLevel::Silent,
            "eric",
            "v",
            "d",
            "Digest",
            "",
        );
        let mail = render(&unthreaded, NotificationDetail::Full, true);
        assert_eq!(mail.in_reply_to, None);
    }
}
