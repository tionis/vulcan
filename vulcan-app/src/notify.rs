//! The notification pipeline (`docs/design/notifications.md`): producers
//! write one [`Notification`] record to a device-local [`outbox::Outbox`],
//! the router ([`plan_deliveries`]) applies the person's routes and quiet
//! hours, and each channel ([`NotifyChannel`]) is implemented once.
//!
//! Everything here is synchronous; the daemon calls it from a worker thread.

pub mod devices;
pub mod email;
pub mod forward;
pub mod health;
pub mod home_assistant;
pub mod hub;
pub mod ingress;
pub mod outbox;
pub mod render;

use serde::{Deserialize, Serialize};
pub use vulcan_core::config::{
    NotificationDetail, NotificationKind, NotificationPersonConfig, NotificationsConfig,
};

/// The longest subject a record keeps, in characters.
pub const SUBJECT_MAX: usize = 120;
/// The longest summary a record keeps, in characters.
pub const SUMMARY_MAX: usize = 280;

/// The channels this Vulcan delivers.
pub const IMPLEMENTED_CHANNELS: &[&str] = &["email", "home_assistant"];
/// The channels that can take back a sent notification once its record
/// settles.
pub const CLEARABLE_CHANNELS: &[&str] = &["home_assistant"];

/// How insistently a notification reaches its person
/// (`docs/specs/hub-attention.md` §5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationLevel {
    /// Breaks through quiet hours.
    Alert,
    /// The default: sounds outside quiet hours.
    Notify,
    /// Delivered without sound.
    Silent,
    /// Only in the web app; never sent.
    Feed,
}

impl NotificationLevel {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Alert => "alert",
            Self::Notify => "notify",
            Self::Silent => "silent",
            Self::Feed => "feed",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        [Self::Alert, Self::Notify, Self::Silent, Self::Feed]
            .into_iter()
            .find(|level| level.as_str() == value)
    }
}

/// One notification for one person (design §3.1). Producers build it from
/// their own fields only; the renderer sanitizes it once per channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notification {
    /// A ULID.
    pub id: String,
    /// The producer's key for this occurrence: a duplicate of a record not
    /// yet settled is dropped.
    pub dedupe: String,
    /// The key whose settlement clears the record, such as a sync problem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settles: Option<String>,
    /// A `[notifications.people]` name.
    pub person: String,
    pub vault: String,
    pub kind: NotificationKind,
    pub level: NotificationLevel,
    /// At most [`SUBJECT_MAX`] characters.
    pub subject: String,
    /// The first paragraph of the body, at most [`SUMMARY_MAX`] characters.
    pub summary: String,
    /// Markdown, or plain text when [`Self::plain_text`] is set.
    pub body: String,
    /// A deep link into the web app (`https` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// What the record threads with on channels that thread (one mail
    /// thread per key); defaults to `settles`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    /// What the record's actions act on (the design's `reply_to`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<ActionTarget>,
    /// The buttons the record offers, in order; each channel shows what its
    /// capabilities allow (design §5.1, §5.4).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<NotificationAction>,
    /// The body is plain text from outside (a forwarded sync notice):
    /// renderers escape it instead of reading Markdown, so it cannot place
    /// a link.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub plain_text: bool,
    pub created_ms: i64,
}

impl Notification {
    /// A record with a fresh ID, its subject and summary bounded.
    #[must_use]
    pub fn new(
        kind: NotificationKind,
        level: NotificationLevel,
        person: &str,
        vault: &str,
        dedupe: impl Into<String>,
        subject: &str,
        body: impl Into<String>,
    ) -> Self {
        let body = clean_body(&body.into());
        Self {
            id: ulid::Ulid::new().to_string(),
            dedupe: dedupe.into(),
            settles: None,
            person: person.to_string(),
            vault: vault.to_string(),
            kind,
            level,
            subject: cut(clean_line(subject).trim(), SUBJECT_MAX),
            summary: summary_of(&body),
            body,
            link: None,
            thread: None,
            target: None,
            actions: Vec::new(),
            plain_text: false,
            created_ms: vulcan_core::current_utc_timestamp_ms(),
        }
    }

    /// Marks the body as plain text (see [`Self::plain_text`]).
    #[must_use]
    pub fn plain(mut self) -> Self {
        self.plain_text = true;
        self
    }

    /// Settled with `key`, and threaded with it unless a thread is set.
    #[must_use]
    pub fn settling(mut self, key: impl Into<String>) -> Self {
        self.settles = Some(key.into());
        self
    }

    #[must_use]
    pub fn threaded(mut self, key: impl Into<String>) -> Self {
        self.thread = Some(key.into());
        self
    }

    /// Links to `link` when it is an `https` URL; anything else is dropped.
    #[must_use]
    pub fn linking(mut self, link: Option<String>) -> Self {
        self.link = link.filter(|link| {
            url::Url::parse(link).is_ok_and(|url| url.scheme() == "https" && url.has_host())
        });
        self
    }

    /// Offers `actions` on `target`.
    #[must_use]
    pub fn acting(mut self, target: ActionTarget, actions: Vec<NotificationAction>) -> Self {
        self.target = Some(target);
        self.actions = actions;
        self
    }

    /// The thread key: `thread`, else `settles`.
    #[must_use]
    pub fn thread_key(&self) -> Option<&str> {
        self.thread.as_deref().or(self.settles.as_deref())
    }
}

/// What a record's actions act on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "target", rename_all = "snake_case")]
pub enum ActionTarget {
    /// A task, calendar or birthday reminder occurrence.
    Reminder { occurrence: String },
    /// A hub ask in the record's vault, answered as the person.
    Ask { ask: String, thread: String },
    /// A hub post in the record's vault: a reply goes to its thread, a
    /// mute holds back its thread or its sender.
    Post {
        thread: String,
        post: String,
        thread_title: String,
        /// The sender as a mute names it (`human:<name>` or a grant name).
        sender: String,
        sender_label: String,
    },
    /// A sample from `vulcan notify test`: its actions answer only
    /// themselves.
    Test,
}

/// One button of a record (design §5.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum NotificationAction {
    /// Opens the record's link; needs no token.
    Open,
    Done,
    /// A duration such as `1h`, or `tomorrow`.
    Snooze {
        option: String,
    },
    /// Asks when to remind again: the typed reply is the time.
    Later,
    Acknowledge,
    /// Asks for text: an ask's answer, or a reply in a post's thread.
    Reply,
    /// Holds back the post's thread for 7 days.
    MuteThread,
    /// Holds back the post's sender for 7 days.
    MuteSender,
    /// Answers an ask with one of its choices.
    Answer {
        choice: String,
        label: String,
        /// Set on the choices of a permission ask, which channels restrict
        /// (design §5.4).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permission: Option<PermissionAnswer>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionAnswer {
    Allow,
    Deny,
}

impl NotificationAction {
    /// The button's label.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Open => "Open".to_string(),
            Self::Done => "Done".to_string(),
            Self::Snooze { option } if option == "tomorrow" => "Tomorrow".to_string(),
            Self::Snooze { option } => format!("Snooze {option}"),
            Self::Later => "Later…".to_string(),
            Self::Acknowledge => "Acknowledge".to_string(),
            Self::Reply => "Reply…".to_string(),
            Self::MuteThread => "Mute thread".to_string(),
            Self::MuteSender => "Mute sender".to_string(),
            Self::Answer { label, .. } => cut(&strip_controls(label), 40),
        }
    }

    /// Whether pressing it asks for text first.
    #[must_use]
    pub const fn text_input(&self) -> bool {
        matches!(self, Self::Later | Self::Reply)
    }

    /// The action as stored with a token.
    #[must_use]
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// `value` with control and bidirectional characters removed.
fn strip_controls(value: &str) -> String {
    crate::hub::markdown::strip_invisible(value)
        .chars()
        .filter(|ch| !ch.is_control())
        .collect()
}

/// The alphabet of action tokens: Crockford's base 32 in lowercase, so a
/// token survives a channel that changes its case.
const TOKEN_ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
/// The length of an action token: 128 random bits in base 32.
pub const TOKEN_LENGTH: usize = 26;

/// A fresh action token (design §5.1): 128 random bits.
#[must_use]
pub fn new_action_token() -> String {
    let mut bytes = [0_u8; 16];
    // The operating system's generator; a failure leaves a token that
    // still differs per call through the ULID below.
    if getrandom::fill(&mut bytes).is_err() {
        bytes = ulid::Ulid::new().0.to_be_bytes();
    }
    let value = u128::from_be_bytes(bytes);
    (0..TOKEN_LENGTH)
        .rev()
        .map(|index| {
            let digit = (value >> (index * 5)) & 0x1f;
            char::from(TOKEN_ALPHABET[usize::try_from(digit).unwrap_or_default()])
        })
        .collect()
}

/// `value` as an action token, lowercased, when it looks like one; any
/// other string (an action of someone else's notification) is `None`.
#[must_use]
pub fn action_token(value: &str) -> Option<String> {
    let token = value.trim().to_ascii_lowercase();
    (token.len() == TOKEN_LENGTH && token.bytes().all(|byte| TOKEN_ALPHABET.contains(&byte)))
        .then_some(token)
}

/// `text` as one line safe to print: control characters (escape
/// sequences, newlines) become spaces, and bidirectional controls and
/// zero-width characters are dropped. Senders outside the device (ingress
/// tokens, forwarding devices) choose subjects, and `vulcan notify status`
/// prints them to a terminal.
#[must_use]
pub fn clean_line(text: &str) -> String {
    text.chars()
        .filter(|&character| !crate::hub::markdown::is_invisible(character))
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect()
}

/// A body without control characters other than line breaks and tabs, and
/// without bidirectional controls and zero-width characters.
fn clean_body(text: &str) -> String {
    text.chars()
        .filter(|&character| {
            !crate::hub::markdown::is_invisible(character)
                && (!character.is_control() || matches!(character, '\n' | '\t'))
        })
        .collect()
}

/// The first paragraph of `body`, cut at [`SUMMARY_MAX`] characters.
fn summary_of(body: &str) -> String {
    let first = body
        .trim()
        .split("\n\n")
        .next()
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" ");
    cut(&first, SUMMARY_MAX)
}

/// `text` cut to `max` characters, ending in `…` when cut.
#[must_use]
pub fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut cut = text.chars().take(max.saturating_sub(1)).collect::<String>();
    cut.push('…');
    cut
}

/// One delivery the router plans for a record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedDelivery {
    pub channel: String,
    pub detail: NotificationDetail,
    /// Inside the person's quiet hours: sent without sound.
    pub quiet: bool,
}

/// The deliveries of `notification` for `person` at `now_ms` (design §3.3):
/// the channels its kind is routed to that this Vulcan implements, quiet
/// inside the person's quiet hours unless it is an `alert`. A `feed` record
/// and an unrouted kind are sent nowhere.
#[must_use]
pub fn plan_deliveries(
    notification: &Notification,
    person: &NotificationPersonConfig,
    now_ms: i64,
) -> Vec<PlannedDelivery> {
    if notification.level == NotificationLevel::Feed {
        return Vec::new();
    }
    let quiet = notification.level != NotificationLevel::Alert
        && person.quiet().is_some_and(|range| {
            let local = jiff::Timestamp::from_millisecond(now_ms)
                .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
                .to_zoned(person.zone());
            let minute = u16::try_from(local.hour()).unwrap_or(0) * 60
                + u16::try_from(local.minute()).unwrap_or(0);
            range.contains(minute)
        });
    person
        .channels_for(notification.kind)
        .filter(|channel| IMPLEMENTED_CHANNELS.contains(channel))
        .filter(|channel| match *channel {
            "email" => person.email.is_some(),
            "home_assistant" => !person.home_assistant.is_empty(),
            _ => true,
        })
        .map(|channel| PlannedDelivery {
            channel: channel.to_string(),
            detail: person.detail_for(channel),
            quiet,
        })
        .collect()
}

/// What a channel can do beyond showing text and an Open link.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Capabilities {
    pub buttons: bool,
    pub text_reply: bool,
    pub clear: bool,
}

/// What a channel returns for a sent notification, to clear or thread it
/// later (a Home Assistant tag, a mail `Message-ID`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelRef(pub String);

/// Why a delivery failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryError {
    /// The network, a 5xx, or a rate limit: retried with backoff.
    Retryable(String),
    /// Credentials, an unknown recipient, a missing setting: not retried,
    /// shown in status.
    Configuration(String),
}

impl DeliveryError {
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::Retryable(message) | Self::Configuration(message) => message,
        }
    }

    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        matches!(self, Self::Retryable(_))
    }
}

impl std::fmt::Display for DeliveryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Retryable(message) => write!(formatter, "{message} (will retry)"),
            Self::Configuration(message) => write!(formatter, "{message} (configuration)"),
        }
    }
}

/// One button as a channel sends it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelAction {
    pub label: String,
    /// What a press returns; `None` opens the record's link.
    pub token: Option<String>,
    /// The press asks for text first.
    pub text_input: bool,
    /// The device must be unlocked to press it.
    pub authentication_required: bool,
}

/// A record as one channel sends it.
#[derive(Debug, Clone, Copy)]
pub struct Rendered<'a> {
    pub notification: &'a Notification,
    pub detail: NotificationDetail,
    pub quiet: bool,
    /// The address to send to, from the person's configuration.
    pub recipient: &'a str,
    /// Whether an earlier record of the same thread already went out on this
    /// channel, so this one follows it.
    pub follows_thread: bool,
    /// The buttons, with their tokens issued.
    pub actions: &'a [ChannelAction],
    /// Sent in place of another channel that failed (design §7.2).
    pub fallback: bool,
}

/// A way of reaching a person (design §3.4).
pub trait NotifyChannel {
    /// The channel's name in routes, such as `email`.
    fn name(&self) -> &'static str;
    fn capabilities(&self) -> Capabilities;
    fn send(&self, notification: &Rendered<'_>) -> Result<ChannelRef, DeliveryError>;
    fn clear(&self, reference: &ChannelRef) -> Result<(), DeliveryError>;
}

#[cfg(test)]
mod tests {
    #[test]
    fn records_carry_no_terminal_escapes_or_invisible_characters() {
        let record = super::Notification::new(
            super::NotificationKind::External,
            super::NotificationLevel::Notify,
            "eric",
            "grimoire",
            "k",
            "Disk \u{1b}[31mfull\u{1b}[0m\r\nBcc: x \u{202E}evil\u{200B}",
            "Line one\u{1b}]52;c;bad\u{7}\nLine \u{2066}two\r",
        );
        assert!(
            !record.subject.chars().any(char::is_control),
            "{:?}",
            record.subject
        );
        assert!(!record.subject.contains('\u{202E}') && !record.subject.contains('\u{200B}'));
        assert!(record.subject.starts_with("Disk  [31mfull"));
        assert!(!record.body.contains('\u{1b}') && !record.body.contains('\u{7}'));
        assert!(!record.body.contains('\u{2066}') && !record.body.contains('\r'));
        assert!(record.body.contains('\n'), "line breaks stay");
        assert!(!record.summary.chars().any(char::is_control));
    }

    use super::*;

    fn person(toml: &str) -> NotificationPersonConfig {
        toml::from_str(toml).expect("person parses")
    }

    fn at(hour: i8, minute: i8) -> i64 {
        jiff::civil::date(2026, 12, 29)
            .at(hour, minute, 0, 0)
            .to_zoned(jiff::tz::TimeZone::get("Europe/Berlin").expect("zone"))
            .expect("zoned")
            .timestamp()
            .as_millisecond()
    }

    #[test]
    fn records_bound_subject_and_summary_and_keep_https_links_only() {
        let body = format!("{}\nsecond line\n\nAnother paragraph.", "word ".repeat(80));
        let record = Notification::new(
            NotificationKind::Sync,
            NotificationLevel::Notify,
            "eric",
            "grimoire",
            "sync:1",
            &"s".repeat(200),
            body,
        )
        .linking(Some("http://insecure.example/x".to_string()));
        assert_eq!(record.subject.chars().count(), SUBJECT_MAX);
        assert!(record.subject.ends_with('…'));
        assert_eq!(record.summary.chars().count(), SUMMARY_MAX);
        assert!(!record.summary.contains("Another"));
        assert_eq!(record.link, None);
        let record = record
            .linking(Some("https://hub.example/app/grimoire/".to_string()))
            .settling("problem-1");
        assert_eq!(
            record.link.as_deref(),
            Some("https://hub.example/app/grimoire/")
        );
        assert_eq!(record.thread_key(), Some("problem-1"));
    }

    #[test]
    fn action_tokens_are_random_base32_and_case_insensitive() {
        let token = new_action_token();
        assert_eq!(token.len(), TOKEN_LENGTH);
        assert_ne!(token, new_action_token());
        assert_eq!(
            action_token(&token.to_ascii_uppercase()).as_deref(),
            Some(token.as_str())
        );
        assert_eq!(action_token("ALARM"), None);
        assert_eq!(action_token(&"u".repeat(TOKEN_LENGTH)), None);
        let action = NotificationAction::Answer {
            choice: "allow".to_string(),
            label: "Allow\u{202e}\n".to_string(),
            permission: Some(PermissionAnswer::Allow),
        };
        assert_eq!(action.label(), "Allow");
        assert_eq!(
            serde_json::from_str::<NotificationAction>(&action.to_json()).expect("parses"),
            action
        );
        assert_eq!(
            NotificationAction::Snooze {
                option: "tomorrow".to_string()
            }
            .label(),
            "Tomorrow"
        );
    }

    #[test]
    fn the_router_follows_routes_and_quiet_hours() {
        let eric = person(
            r#"
            email = "eric@example.org"
            time_zone = "Europe/Berlin"
            quiet_hours = "23:00-07:00"
            detail = { email = "title" }
            [routes]
            sync = ["home_assistant", "email"]
            "#,
        );
        let with_phone = person(
            r#"
            email = "eric@example.org"
            home_assistant = ["mobile_app_pixel"]
            [routes]
            sync = ["home_assistant", "email"]
            "#,
        );
        let record = |kind, level| {
            Notification::new(kind, level, "eric", "grimoire", "k", "Subject", "Body")
        };
        let notify = record(NotificationKind::Sync, NotificationLevel::Notify);
        assert_eq!(
            plan_deliveries(&notify, &with_phone, at(12, 0))
                .into_iter()
                .map(|delivery| (delivery.channel, delivery.detail))
                .collect::<Vec<_>>(),
            [
                ("home_assistant".to_string(), NotificationDetail::Title),
                ("email".to_string(), NotificationDetail::Full),
            ]
        );
        assert_eq!(
            plan_deliveries(&notify, &eric, at(12, 0)),
            [PlannedDelivery {
                channel: "email".to_string(),
                detail: NotificationDetail::Title,
                quiet: false,
            }]
        );
        assert!(plan_deliveries(&notify, &eric, at(23, 30))[0].quiet);
        let alert = record(NotificationKind::Sync, NotificationLevel::Alert);
        assert!(!plan_deliveries(&alert, &eric, at(23, 30))[0].quiet);
        let feed = record(NotificationKind::Sync, NotificationLevel::Feed);
        assert!(plan_deliveries(&feed, &eric, at(12, 0)).is_empty());
        let unrouted = record(NotificationKind::Digest, NotificationLevel::Silent);
        assert!(plan_deliveries(&unrouted, &eric, at(12, 0)).is_empty());
    }
}
