//! Notification routing (`[notifications]`): which person receives which
//! kinds of notification on which channels, and when they stay quiet. See
//! `docs/design/notifications.md` §4.
//!
//! The shared vault config says what is routed where. How a channel is
//! reached, with its credentials, lives in each sending device's
//! `daemon.toml`, never here.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct NotificationsConfig {
    /// The device that sends this vault's vault-wide notifications
    /// (validation problems, digests): a device ID from `vulcan device show`
    /// or a `VULCAN_RUNNER` name, checked as a route's `owner_device` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<String>,
    /// The people notifications are for, by name (named like their
    /// `[hub.humans]` entries when the vault has a hub).
    #[serde(default)]
    pub people: BTreeMap<String, NotificationPersonConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct NotificationPersonConfig {
    /// The address the email channel sends to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// The Home Assistant notify services the person's phones are reached
    /// through, such as `mobile_app_pixel`; each record goes to all of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub home_assistant: Vec<String>,
    /// The Home Assistant user IDs whose presses on a notification's
    /// buttons count as this person's (design §5.2). A press by anyone else
    /// is ignored.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub home_assistant_users: Vec<String>,
    /// The IANA time zone of `quiet_hours` and `digest_time`; UTC when
    /// unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    /// `HH:MM-HH:MM`, local time: inside it everything but `alert` goes
    /// without sound. May wrap midnight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours: Option<String>,
    /// `HH:MM`, local time: when the daily digest goes out, once a day.
    /// Unset, 07:00.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest_time: Option<String>,
    /// How much of a notification each channel carries (`full`, `title`,
    /// `minimal`), by channel name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub detail: BTreeMap<String, NotificationDetail>,
    /// Kind → channels. A kind without a route reaches only the web app.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub routes: BTreeMap<String, Vec<String>>,
}

/// How much of a notification a channel carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationDetail {
    /// Subject and body.
    Full,
    /// The subject only.
    Title,
    /// The kind and vault only.
    Minimal,
}

impl NotificationDetail {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Title => "title",
            Self::Minimal => "minimal",
        }
    }
}

/// What a notification is about (design §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationKind {
    Ask,
    Message,
    Watch,
    Reminder,
    Digest,
    Validation,
    Sync,
    Route,
    External,
}

impl NotificationKind {
    pub const ALL: [Self; 9] = [
        Self::Ask,
        Self::Message,
        Self::Watch,
        Self::Reminder,
        Self::Digest,
        Self::Validation,
        Self::Sync,
        Self::Route,
        Self::External,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Message => "message",
            Self::Watch => "watch",
            Self::Reminder => "reminder",
            Self::Digest => "digest",
            Self::Validation => "validation",
            Self::Sync => "sync",
            Self::Route => "route",
            Self::External => "external",
        }
    }

    /// The kind as a subject prefix, such as `Sync`.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ask => "Ask",
            Self::Message => "Message",
            Self::Watch => "Watch",
            Self::Reminder => "Reminder",
            Self::Digest => "Digest",
            Self::Validation => "Validation",
            Self::Sync => "Sync",
            Self::Route => "Route",
            Self::External => "External",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

/// The channels a route may name.
pub const NOTIFICATION_CHANNELS: &[&str] = &["email", "home_assistant"];

/// A quiet-hours range in local minutes of the day; `start == end` is
/// empty, and `start > end` wraps midnight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuietHours {
    pub start_minute: u16,
    pub end_minute: u16,
}

impl QuietHours {
    /// Parses `HH:MM-HH:MM`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        let (start, end) = value.trim().split_once('-')?;
        Some(Self {
            start_minute: parse_clock(start)?,
            end_minute: parse_clock(end)?,
        })
    }

    /// Whether `minute` (of the local day) falls inside the range.
    #[must_use]
    pub fn contains(self, minute: u16) -> bool {
        if self.start_minute <= self.end_minute {
            (self.start_minute..self.end_minute).contains(&minute)
        } else {
            minute >= self.start_minute || minute < self.end_minute
        }
    }
}

/// Parses `HH:MM` into minutes of the day.
#[must_use]
pub fn parse_clock(value: &str) -> Option<u16> {
    let (hours, minutes) = value.trim().split_once(':')?;
    if hours.is_empty() || hours.len() > 2 || minutes.len() != 2 {
        return None;
    }
    let hours = hours.parse::<u16>().ok().filter(|hours| *hours < 24)?;
    let minutes = minutes
        .parse::<u16>()
        .ok()
        .filter(|minutes| *minutes < 60)?;
    Some(hours * 60 + minutes)
}

/// One problem in `[notifications]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationConfigIssue {
    /// The key at fault, such as `notifications.people.eric.routes.sync`.
    pub key: String,
    pub message: String,
}

impl NotificationsConfig {
    /// Whether any person routes `kind` to some channel.
    #[must_use]
    pub fn routes_kind(&self, kind: NotificationKind) -> bool {
        self.people
            .values()
            .any(|person| person.channels_for(kind).next().is_some())
    }

    /// Problems a reader of this configuration would trip over: unknown
    /// kinds and channels, email routes without an address, and times and
    /// time zones that do not parse.
    #[must_use]
    pub fn issues(&self) -> Vec<NotificationConfigIssue> {
        let mut issues = Vec::new();
        if self
            .sender
            .as_deref()
            .is_some_and(|sender| sender.trim().is_empty())
        {
            issues.push(NotificationConfigIssue {
                key: "notifications.sender".to_string(),
                message: "is empty; name a device ID or `VULCAN_RUNNER` name".to_string(),
            });
        }
        if self.sender.is_none()
            && [NotificationKind::Validation, NotificationKind::Digest]
                .into_iter()
                .any(|kind| self.routes_kind(kind))
        {
            issues.push(NotificationConfigIssue {
                key: "notifications.sender".to_string(),
                message: "is not set, so no device sends the validation problems and digests \
                          that routes ask for; name the sending device"
                    .to_string(),
            });
        }
        for (name, person) in &self.people {
            let prefix = format!("notifications.people.{name}");
            let mut issue = |field: &str, message: String| {
                issues.push(NotificationConfigIssue {
                    key: format!("{prefix}.{field}"),
                    message,
                });
            };
            if let Some(email) = &person.email {
                if !plausible_address(email) {
                    issue("email", format!("`{email}` is not an email address"));
                }
            }
            for service in &person.home_assistant {
                if !is_service_name(service) {
                    issue(
                        "home_assistant",
                        format!("`{service}` is not a notify service name like `mobile_app_pixel`"),
                    );
                }
            }
            if let Some(zone) = &person.time_zone {
                if jiff::tz::TimeZone::get(zone).is_err() {
                    issue("time_zone", format!("`{zone}` is not a known time zone"));
                }
            }
            if let Some(range) = &person.quiet_hours {
                if QuietHours::parse(range).is_none() {
                    issue(
                        "quiet_hours",
                        format!("`{range}` is not a range like `23:00-07:00`"),
                    );
                }
            }
            if let Some(time) = &person.digest_time {
                if parse_clock(time).is_none() {
                    issue(
                        "digest_time",
                        format!("`{time}` is not a time like `07:00`"),
                    );
                }
            }
            for channel in person.detail.keys() {
                if !NOTIFICATION_CHANNELS.contains(&channel.as_str()) {
                    issue(
                        &format!("detail.{channel}"),
                        format!("`{channel}` is not a channel (email, home_assistant)"),
                    );
                }
            }
            for (kind, channels) in &person.routes {
                if NotificationKind::parse(kind).is_none() {
                    issue(
                        &format!("routes.{kind}"),
                        format!(
                            "`{kind}` is not a notification kind ({})",
                            NotificationKind::ALL
                                .map(NotificationKind::as_str)
                                .join(", ")
                        ),
                    );
                }
                for channel in channels {
                    if !NOTIFICATION_CHANNELS.contains(&channel.as_str()) {
                        issue(
                            &format!("routes.{kind}"),
                            format!("`{channel}` is not a channel (email, home_assistant)"),
                        );
                    } else if channel == "email" && person.email.is_none() {
                        issue(
                            &format!("routes.{kind}"),
                            "routes to email, but the person has no `email`".to_string(),
                        );
                    } else if channel == "home_assistant" && person.home_assistant.is_empty() {
                        issue(
                            &format!("routes.{kind}"),
                            "routes to home_assistant, but the person has no `home_assistant` \
                             notify services"
                                .to_string(),
                        );
                    }
                }
            }
            let routes_home_assistant = person
                .routes
                .values()
                .flatten()
                .any(|channel| channel == "home_assistant");
            if routes_home_assistant && person.home_assistant_users.is_empty() {
                issue(
                    "home_assistant_users",
                    "is empty, so no press on a Home Assistant notification counts; list the \
                     person's Home Assistant user IDs"
                        .to_string(),
                );
            }
        }
        issues
    }
}

impl NotificationPersonConfig {
    /// The channels `kind` is routed to, in order, without duplicates.
    pub fn channels_for(&self, kind: NotificationKind) -> impl Iterator<Item = &str> {
        let channels = self
            .routes
            .get(kind.as_str())
            .map_or(&[][..], Vec::as_slice);
        channels
            .iter()
            .enumerate()
            .filter(move |(index, channel)| !channels[..*index].contains(channel))
            .map(|(_, channel)| channel.as_str())
    }

    /// The detail `channel` carries: as configured, else `full` for email
    /// and `title` for Home Assistant, whose pushes leave the house.
    #[must_use]
    pub fn detail_for(&self, channel: &str) -> NotificationDetail {
        self.detail
            .get(channel)
            .copied()
            .unwrap_or(if channel == "email" {
                NotificationDetail::Full
            } else {
                NotificationDetail::Title
            })
    }

    /// The person's time zone; UTC when unset or unknown.
    #[must_use]
    pub fn zone(&self) -> jiff::tz::TimeZone {
        self.time_zone
            .as_deref()
            .and_then(|zone| jiff::tz::TimeZone::get(zone).ok())
            .unwrap_or(jiff::tz::TimeZone::UTC)
    }

    /// The parsed quiet hours, if set and valid.
    #[must_use]
    pub fn quiet(&self) -> Option<QuietHours> {
        self.quiet_hours.as_deref().and_then(QuietHours::parse)
    }

    /// When the digest goes out, in local minutes of the day.
    #[must_use]
    pub fn digest_minute(&self) -> u16 {
        self.digest_time
            .as_deref()
            .and_then(parse_clock)
            .unwrap_or(7 * 60)
    }
}

/// A notify service as Home Assistant names it: lowercase ASCII letters,
/// digits and `_`, without the `notify.` domain.
fn is_service_name(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
}

/// `local@domain` with no spaces, angle brackets or control characters:
/// enough to catch a typo, not a full RFC 5321 check.
fn plausible_address(value: &str) -> bool {
    let Some((local, domain)) = value.rsplit_once('@') else {
        return false;
    };
    !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !value
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || matches!(ch, '<' | '>' | ',' | ';'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_hours_parse_and_wrap_midnight() {
        let night = QuietHours::parse("23:00-07:00").expect("range");
        assert!(night.contains(23 * 60));
        assert!(night.contains(3 * 60));
        assert!(!night.contains(7 * 60));
        assert!(!night.contains(12 * 60));
        let lunch = QuietHours::parse("12:00-13:30").expect("range");
        assert!(lunch.contains(12 * 60 + 45));
        assert!(!lunch.contains(13 * 60 + 30));
        assert!(QuietHours::parse("25:00-07:00").is_none());
        assert!(QuietHours::parse("23:00").is_none());
        assert!(QuietHours::parse("7:5-8:00").is_none());
    }

    #[test]
    fn issues_name_the_key_at_fault() {
        let config: NotificationsConfig = toml::from_str(
            r#"
            sender = "citadel"
            [people.eric]
            email = "eric@example.org"
            time_zone = "Mars/Olympus"
            quiet_hours = "late"
            digest_time = "7"
            detail = { pager = "full" }
            [people.eric.routes]
            sync = ["email", "pigeon"]
            gossip = ["email"]
            [people.ada.routes]
            digest = ["email"]
            [people.bob]
            home_assistant = ["notify.mobile_app_phone"]
            [people.bob.routes]
            reminder = ["home_assistant"]
            [people.cy.routes]
            ask = ["home_assistant"]
            "#,
        )
        .expect("config parses");
        let keys = config
            .issues()
            .into_iter()
            .map(|issue| issue.key)
            .collect::<Vec<_>>();
        assert_eq!(
            keys,
            [
                "notifications.people.ada.routes.digest",
                "notifications.people.bob.home_assistant",
                "notifications.people.bob.home_assistant_users",
                "notifications.people.cy.routes.ask",
                "notifications.people.cy.home_assistant_users",
                "notifications.people.eric.time_zone",
                "notifications.people.eric.quiet_hours",
                "notifications.people.eric.digest_time",
                "notifications.people.eric.detail.pager",
                "notifications.people.eric.routes.gossip",
                "notifications.people.eric.routes.sync",
            ]
        );
    }

    #[test]
    fn a_valid_configuration_has_no_issues_and_routes_in_order() {
        let config: NotificationsConfig = toml::from_str(
            r#"
            [people.eric]
            email = "eric@example.org"
            home_assistant = ["mobile_app_pixel"]
            home_assistant_users = ["8f2c"]
            time_zone = "Europe/Berlin"
            quiet_hours = "23:00-07:00"
            [people.eric.routes]
            sync = ["home_assistant", "email", "email"]
            "#,
        )
        .expect("config parses");
        assert!(config.issues().is_empty(), "{:?}", config.issues());
        let mut unsent = config.clone();
        unsent
            .people
            .get_mut("eric")
            .expect("eric")
            .routes
            .insert("digest".to_string(), vec!["email".to_string()]);
        assert_eq!(
            unsent
                .issues()
                .into_iter()
                .map(|issue| issue.key)
                .collect::<Vec<_>>(),
            ["notifications.sender"]
        );
        let eric = &config.people["eric"];
        assert_eq!(
            eric.channels_for(NotificationKind::Sync)
                .collect::<Vec<_>>(),
            ["home_assistant", "email"]
        );
        assert!(config.routes_kind(NotificationKind::Sync));
        assert!(!config.routes_kind(NotificationKind::Digest));
        assert_eq!(eric.detail_for("email"), NotificationDetail::Full);
        assert_eq!(eric.detail_for("home_assistant"), NotificationDetail::Title);
        assert_eq!(eric.digest_minute(), 7 * 60);
    }
}
