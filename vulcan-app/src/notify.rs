//! The notification pipeline (`docs/design/notifications.md`): producers
//! write one [`Notification`] record to a device-local [`outbox::Outbox`],
//! the router ([`plan_deliveries`]) applies the person's routes and quiet
//! hours, and each channel ([`NotifyChannel`]) is implemented once.
//!
//! Everything here is synchronous; the daemon calls it from a worker thread.

pub mod email;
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

/// The channels this Vulcan delivers. Routes may already name
/// `home_assistant`, which arrives with NTF.2; until then it is skipped.
pub const IMPLEMENTED_CHANNELS: &[&str] = &["email"];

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
    /// Markdown.
    pub body: String,
    /// A deep link into the web app (`https` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// What the record threads with on channels that thread (one mail
    /// thread per key); defaults to `settles`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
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
        let body = body.into();
        Self {
            id: ulid::Ulid::new().to_string(),
            dedupe: dedupe.into(),
            settles: None,
            person: person.to_string(),
            vault: vault.to_string(),
            kind,
            level,
            subject: cut(subject.trim(), SUBJECT_MAX),
            summary: summary_of(&body),
            body,
            link: None,
            thread: None,
            created_ms: vulcan_core::current_utc_timestamp_ms(),
        }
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

    /// The thread key: `thread`, else `settles`.
    #[must_use]
    pub fn thread_key(&self) -> Option<&str> {
        self.thread.as_deref().or(self.settles.as_deref())
    }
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
        .filter(|channel| *channel != "email" || person.email.is_some())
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
        let record = |kind, level| {
            Notification::new(kind, level, "eric", "grimoire", "k", "Subject", "Body")
        };
        let notify = record(NotificationKind::Sync, NotificationLevel::Notify);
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
