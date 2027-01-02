//! Heartbeats and the state of forwarding devices
//! (`docs/design/central-sync-notifications.md` §5.3, §6).
//!
//! A device holding a `forward` token posts a heartbeat to the collector's
//! ingress every few minutes: its daemon version and interval, and every
//! checkout it syncs with a derived state and the keys of its open,
//! notified problems. A heartbeat makes no record. It updates the device's
//! state in the outbox (on this device's clock; device clocks are never
//! compared), settles the forwarded records whose problem the device no
//! longer reports, and settles the device's staleness.
//!
//! Reconciliation is careful: an open record of the device settles only
//! when its key is missing from two consecutive heartbeats and its newest
//! record was made before the first of them was received, so a snapshot
//! taken just before an opening was delivered never closes it. Reconciled
//! problems make no "fixed" record and are not remembered as settled, so a
//! later notice for the same problem still comes through.

use super::forward::ForwardSource;
use super::ingress::IngressError;
use super::outbox::Outbox;
use super::NotificationPersonConfig;
use super::{plan_deliveries, Notification, NotificationKind, NotificationLevel};
use crate::AppError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// The most checkouts one heartbeat may list.
pub const MAX_HEARTBEAT_CHECKOUTS: usize = 200;
/// The most open problems one checkout may list.
const MAX_OPEN_PROBLEMS: usize = 100;
/// The longest heartbeat interval a device may declare, in minutes.
pub const MAX_HEARTBEAT_MINUTES: u32 = 24 * 60;
/// Heartbeats taken from one device at most this often.
pub const HEARTBEAT_MIN_INTERVAL_MS: i64 = 60 * 1_000;
const MAX_WIKI_CHARS: usize = 100;
const MAX_PROBLEM_CHARS: usize = 64;
const MAX_VERSION_CHARS: usize = 40;
/// The key suffix of a device's staleness records.
pub const STALE_KEY: &str = "stale";

/// A checkout's state, derived on the device (design §6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckoutState {
    /// An open problem of class `needs-you`.
    NeedsYou,
    /// The latest job failed, or an open `persisting` problem has
    /// notified.
    Failing,
    /// Paused by request or held back (battery, metered).
    Paused,
    Ok,
}

impl CheckoutState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NeedsYou => "needs-you",
            Self::Failing => "failing",
            Self::Paused => "paused",
            Self::Ok => "ok",
        }
    }
}

/// One checkout as a heartbeat reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeartbeatCheckout {
    pub wiki: String,
    pub state: CheckoutState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_success_unix_seconds: Option<u64>,
    /// The problem part of each open, notified problem's notice id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_problems: Vec<String>,
}

/// A device's heartbeat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heartbeat {
    #[serde(rename = "type")]
    pub kind: String,
    pub daemon_version: String,
    pub heartbeat_minutes: u32,
    #[serde(default)]
    pub checkouts: Vec<HeartbeatCheckout>,
}

impl Heartbeat {
    /// A heartbeat to send.
    #[must_use]
    pub fn new(
        daemon_version: &str,
        heartbeat_minutes: u32,
        checkouts: Vec<HeartbeatCheckout>,
    ) -> Self {
        Self {
            kind: "heartbeat".to_string(),
            daemon_version: daemon_version.to_string(),
            heartbeat_minutes,
            checkouts,
        }
    }

    /// Checks a received heartbeat's bounds.
    pub fn validate(&self) -> Result<(), IngressError> {
        let invalid = |message: String| Err(IngressError::Invalid(message));
        if self.kind != "heartbeat" {
            return invalid("a heartbeat has `\"type\": \"heartbeat\"`".to_string());
        }
        if self.daemon_version.is_empty()
            || self.daemon_version.chars().count() > MAX_VERSION_CHARS
            || !self
                .daemon_version
                .chars()
                .all(|character| character.is_ascii_graphic())
        {
            return invalid(format!(
                "`daemon_version` is 1 to {MAX_VERSION_CHARS} printable ASCII characters"
            ));
        }
        if self.heartbeat_minutes == 0 || self.heartbeat_minutes > MAX_HEARTBEAT_MINUTES {
            return invalid(format!(
                "`heartbeat_minutes` is 1 to {MAX_HEARTBEAT_MINUTES}"
            ));
        }
        if self.checkouts.len() > MAX_HEARTBEAT_CHECKOUTS {
            return invalid(format!(
                "a heartbeat lists at most {MAX_HEARTBEAT_CHECKOUTS} checkouts"
            ));
        }
        for checkout in &self.checkouts {
            let wiki = &checkout.wiki;
            if wiki.is_empty()
                || wiki.chars().count() > MAX_WIKI_CHARS
                || wiki
                    .chars()
                    .any(|character| character.is_control() || character.is_whitespace())
            {
                return invalid(format!(
                    "a checkout's wiki is 1 to {MAX_WIKI_CHARS} characters without spaces or control characters"
                ));
            }
            if checkout.open_problems.len() > MAX_OPEN_PROBLEMS {
                return invalid(format!(
                    "a checkout lists at most {MAX_OPEN_PROBLEMS} open problems"
                ));
            }
            if checkout.open_problems.iter().any(|problem| {
                problem.is_empty()
                    || problem == STALE_KEY
                    || problem.len() > MAX_PROBLEM_CHARS
                    || !problem
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'-'))
            }) {
                return invalid(format!(
                    "an open problem is at most {MAX_PROBLEM_CHARS} letters, digits, `:` and `-`"
                ));
            }
        }
        Ok(())
    }
}

/// What this device keeps of a forwarding device.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceState {
    /// The collector vault its token belongs to.
    pub vault: String,
    /// The person its records are for.
    pub person: String,
    /// When its last heartbeat was received, on this device's clock.
    pub last_heard_ms: i64,
    pub daemon_version: String,
    pub heartbeat_minutes: u32,
    pub checkouts: Vec<HeartbeatCheckout>,
    /// Open forwarded keys the last heartbeat did not report, each with
    /// when that heartbeat was received.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub missing: BTreeMap<String, i64>,
    /// Set while the device is stale and a record said so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale: Option<StaleState>,
}

/// A device's staleness that a record reported.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleState {
    /// When the first staleness record was made.
    pub since_ms: i64,
    /// When the last record (the first or a weekly reminder) was made.
    pub reminded_ms: i64,
    /// Records made so far.
    pub records: u32,
}

/// Loads every forwarding device's state; a row that no longer parses is
/// skipped.
pub fn load_devices(outbox: &Outbox) -> Result<Vec<(String, DeviceState)>, AppError> {
    Ok(outbox
        .forward_devices()?
        .into_iter()
        .filter_map(|(device, state)| {
            serde_json::from_str(&state)
                .ok()
                .map(|state| (device, state))
        })
        .collect())
}

pub fn load_device(outbox: &Outbox, device: &str) -> Result<Option<DeviceState>, AppError> {
    Ok(outbox
        .forward_device(device)?
        .and_then(|state| serde_json::from_str(&state).ok()))
}

pub fn save_device(outbox: &Outbox, device: &str, state: &DeviceState) -> Result<(), AppError> {
    let json = serde_json::to_string(state).map_err(AppError::operation)?;
    outbox.put_forward_device(device, &json)
}

/// What a heartbeat did, as the ingress answers it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct HeartbeatOutcome {
    /// Forwarded problems settled because the device no longer reports
    /// them.
    pub reconciled: usize,
    /// The device was stale and reports again.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reporting_again: bool,
    /// Refused: the device sent one within the last minute.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub rate_limited: bool,
}

/// Takes a device's heartbeat for the collector `vault`: reconciles its
/// forwarded problems, settles its staleness with a `silent` "reporting
/// again" record, and stores its state.
pub fn record_heartbeat(
    outbox: &mut Outbox,
    person: Option<&NotificationPersonConfig>,
    vault: &str,
    source: &ForwardSource,
    heartbeat: &Heartbeat,
    now_ms: i64,
) -> Result<HeartbeatOutcome, IngressError> {
    let person_config = person.ok_or_else(|| IngressError::UnknownPerson(source.person.clone()))?;
    let mut outcome = HeartbeatOutcome::default();
    let mut state = load_device(outbox, &source.device)?.unwrap_or_default();
    if state.last_heard_ms > 0 && now_ms - state.last_heard_ms < HEARTBEAT_MIN_INTERVAL_MS {
        outcome.rate_limited = true;
        return Ok(outcome);
    }
    let prefix = source.key_prefix();
    let stale_key = format!("{prefix}{STALE_KEY}");
    let reported = heartbeat
        .checkouts
        .iter()
        .flat_map(|checkout| &checkout.open_problems)
        .map(|problem| format!("{prefix}{problem}"))
        .collect::<BTreeSet<_>>();
    let mut missing = BTreeMap::new();
    for (key, newest_ms) in outbox.open_settles_newest(&prefix)? {
        if key == stale_key || reported.contains(&key) {
            continue;
        }
        match state.missing.get(&key) {
            // Missing from the previous heartbeat too, and nothing newer
            // than it: the device closed the problem without telling.
            Some(&first_ms) if newest_ms < first_ms => {
                outbox.settle(&key, now_ms)?;
                outcome.reconciled += 1;
            }
            _ => {
                missing.insert(key, now_ms);
            }
        }
    }
    if let Some(stale) = state.stale.take() {
        outbox.settle(&stale_key, now_ms)?;
        outcome.reporting_again = true;
        let away = now_ms.saturating_sub(stale.since_ms);
        let mut record = Notification::new(
            NotificationKind::Sync,
            NotificationLevel::Silent,
            &source.person,
            vault,
            format!("{stale_key}:again@{now_ms}"),
            &format!("{} is reporting again", source.device),
            format!(
                "{} sent a heartbeat again, {} after it was reported silent.",
                source.device,
                human_duration(away)
            ),
        )
        .threaded(stale_key.clone());
        record.created_ms = now_ms;
        let deliveries = plan_deliveries(&record, person_config, now_ms);
        if !deliveries.is_empty() {
            outbox.enqueue(&record, &deliveries, now_ms)?;
        }
    }
    state.vault = vault.to_string();
    state.person.clone_from(&source.person);
    state.last_heard_ms = now_ms;
    state.daemon_version.clone_from(&heartbeat.daemon_version);
    state.heartbeat_minutes = heartbeat.heartbeat_minutes;
    state.checkouts.clone_from(&heartbeat.checkouts);
    state.missing = missing;
    save_device(outbox, &source.device, &state)?;
    Ok(outcome)
}

/// A duration as a person reads it: minutes, hours or days.
#[must_use]
pub fn human_duration(ms: i64) -> String {
    let minutes = ms.max(0) / 60_000;
    if minutes < 120 {
        format!("{minutes} minute{}", if minutes == 1 { "" } else { "s" })
    } else if minutes < 48 * 60 {
        format!("{} hours", minutes / 60)
    } else {
        format!("{} days", minutes / (24 * 60))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::forward::{parse_forward_notice, record_forwarded};

    const MINUTE: i64 = 60 * 1_000;

    fn person() -> NotificationPersonConfig {
        NotificationPersonConfig {
            email: Some("eric@example.org".to_string()),
            routes: BTreeMap::from([("sync".to_string(), vec!["email".to_string()])]),
            ..NotificationPersonConfig::default()
        }
    }

    fn source() -> ForwardSource {
        ForwardSource {
            device: "mako".to_string(),
            person: "eric".to_string(),
            may_alert: true,
        }
    }

    fn open(outbox: &mut Outbox, notice_id: &str, wikis: &[&str], now: i64) {
        let event = if notice_id.ends_with(":fixed") {
            "sync_recovered"
        } else if notice_id.contains(":reminder") {
            "sync_reminder"
        } else {
            "sync_failed"
        };
        let body = serde_json::to_vec(&serde_json::json!({
            "event": event,
            "wiki_id": wikis[0],
            "wikis": wikis,
            "notice_id": notice_id,
            "cause": "authentication",
            "title": "x on y: cannot sign in",
        }))
        .unwrap();
        let notice = parse_forward_notice(&body).unwrap();
        record_forwarded(outbox, Some(&person()), "grimoire", &source(), &notice, now).unwrap();
    }

    fn beat(outbox: &mut Outbox, problems: &[&str], now: i64) -> HeartbeatOutcome {
        let heartbeat = Heartbeat::new(
            "0.7.2",
            15,
            vec![HeartbeatCheckout {
                wiki: "grimoire".to_string(),
                state: if problems.is_empty() {
                    CheckoutState::Ok
                } else {
                    CheckoutState::Failing
                },
                last_success_unix_seconds: Some(1_798_675_200),
                open_problems: problems.iter().map(ToString::to_string).collect(),
            }],
        );
        heartbeat.validate().unwrap();
        record_heartbeat(
            outbox,
            Some(&person()),
            "grimoire",
            &source(),
            &heartbeat,
            now,
        )
        .unwrap()
    }

    fn open_keys(outbox: &Outbox) -> Vec<String> {
        outbox
            .open_settles_newest("forward:mako:")
            .unwrap()
            .into_iter()
            .map(|(key, _)| key)
            .collect()
    }

    fn outbox() -> (tempfile::TempDir, Outbox) {
        let temporary = tempfile::tempdir().unwrap();
        let outbox = Outbox::open(temporary.path()).unwrap();
        (temporary, outbox)
    }

    #[test]
    fn a_problem_missing_from_two_heartbeats_settles() {
        let (_temporary, mut outbox) = outbox();
        open(&mut outbox, "01GONE:opened", &["grimoire"], 0);
        open(&mut outbox, "01KEPT:opened", &["grimoire"], 0);
        assert_eq!(beat(&mut outbox, &["01KEPT"], 10 * MINUTE).reconciled, 0);
        assert_eq!(open_keys(&outbox).len(), 2, "one heartbeat is not enough");
        let outcome = beat(&mut outbox, &["01KEPT"], 25 * MINUTE);
        assert_eq!(outcome.reconciled, 1);
        assert_eq!(open_keys(&outbox), ["forward:mako:01KEPT"]);
        let state = load_device(&outbox, "mako").unwrap().unwrap();
        assert_eq!(state.last_heard_ms, 25 * MINUTE);
        assert_eq!(state.checkouts[0].state, CheckoutState::Failing);
    }

    #[test]
    fn a_heartbeat_racing_an_opening_does_not_settle_it() {
        let (_temporary, mut outbox) = outbox();
        // The device's snapshot predates the opening's delivery.
        beat(&mut outbox, &[], 10 * MINUTE);
        open(&mut outbox, "01RACE:opened", &["grimoire"], 11 * MINUTE);
        assert_eq!(beat(&mut outbox, &[], 25 * MINUTE).reconciled, 0);
        assert_eq!(open_keys(&outbox).len(), 1);
        // Only two heartbeats both received after it count.
        assert_eq!(beat(&mut outbox, &[], 40 * MINUTE).reconciled, 1);
    }

    #[test]
    fn a_heartbeat_in_between_that_reports_the_problem_restarts_the_count() {
        let (_temporary, mut outbox) = outbox();
        open(&mut outbox, "01FLAP:opened", &["grimoire"], 0);
        beat(&mut outbox, &[], 10 * MINUTE);
        beat(&mut outbox, &["01FLAP"], 25 * MINUTE);
        assert_eq!(beat(&mut outbox, &[], 40 * MINUTE).reconciled, 0);
        assert_eq!(beat(&mut outbox, &[], 55 * MINUTE).reconciled, 1);
    }

    #[test]
    fn a_group_stays_open_while_any_member_reports_its_key() {
        let (_temporary, mut outbox) = outbox();
        // Members of a group report the group's key while any is open.
        open(&mut outbox, "01NET:opened", &["grimoire", "saga"], 0);
        beat(&mut outbox, &["01NET"], 10 * MINUTE);
        beat(&mut outbox, &["01NET"], 25 * MINUTE);
        assert_eq!(open_keys(&outbox).len(), 1);
        // The last member fixed: the key leaves the heartbeats.
        beat(&mut outbox, &[], 40 * MINUTE);
        assert_eq!(beat(&mut outbox, &[], 55 * MINUTE).reconciled, 1);
    }

    #[test]
    fn a_reconciled_problems_later_reminder_still_comes_through() {
        let (_temporary, mut outbox) = outbox();
        open(&mut outbox, "01BACK:opened", &["grimoire"], 0);
        beat(&mut outbox, &[], 10 * MINUTE);
        beat(&mut outbox, &[], 25 * MINUTE);
        assert!(open_keys(&outbox).is_empty());
        open(&mut outbox, "01BACK:reminder-1", &["grimoire"], 30 * MINUTE);
        assert_eq!(open_keys(&outbox), ["forward:mako:01BACK"]);
    }

    #[test]
    fn heartbeats_are_taken_once_a_minute() {
        let (_temporary, mut outbox) = outbox();
        assert!(!beat(&mut outbox, &[], 10 * MINUTE).rate_limited);
        assert!(beat(&mut outbox, &[], 10 * MINUTE + 30_000).rate_limited);
        assert!(!beat(&mut outbox, &[], 11 * MINUTE).rate_limited);
    }

    #[test]
    fn a_stale_device_heard_again_settles_with_a_silent_record() {
        let (_temporary, mut outbox) = outbox();
        beat(&mut outbox, &[], 0);
        let mut state = load_device(&outbox, "mako").unwrap().unwrap();
        state.stale = Some(StaleState {
            since_ms: 10 * MINUTE,
            reminded_ms: 10 * MINUTE,
            records: 1,
        });
        save_device(&outbox, "mako", &state).unwrap();
        let mut silent = Notification::new(
            NotificationKind::Sync,
            NotificationLevel::Notify,
            "eric",
            "grimoire",
            "forward:mako:stale@1",
            "mako has not reported for 3 days",
            "",
        )
        .settling("forward:mako:stale");
        silent.created_ms = 10 * MINUTE;
        let deliveries = plan_deliveries(&silent, &person(), 0);
        outbox.enqueue(&silent, &deliveries, 0).unwrap();
        let outcome = beat(&mut outbox, &[], 3 * 24 * 60 * MINUTE);
        assert!(outcome.reporting_again);
        assert!(open_keys(&outbox).is_empty());
        let due = outbox.due(i64::MAX, 10).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].notification.level, NotificationLevel::Silent);
        assert_eq!(due[0].notification.subject, "mako is reporting again");
        assert!(load_device(&outbox, "mako")
            .unwrap()
            .unwrap()
            .stale
            .is_none());
    }

    #[test]
    fn heartbeats_are_checked() {
        let good = Heartbeat::new("0.7.2", 15, Vec::new());
        assert!(good.validate().is_ok());
        let checkout = |wiki: &str, problems: &[&str]| HeartbeatCheckout {
            wiki: wiki.to_string(),
            state: CheckoutState::Ok,
            last_success_unix_seconds: None,
            open_problems: problems.iter().map(ToString::to_string).collect(),
        };
        for bad in [
            Heartbeat {
                kind: "beat".to_string(),
                ..good.clone()
            },
            Heartbeat::new("", 15, Vec::new()),
            Heartbeat::new("0.7 beta", 15, Vec::new()),
            Heartbeat::new("0.7.2", 0, Vec::new()),
            Heartbeat::new("0.7.2", MAX_HEARTBEAT_MINUTES + 1, Vec::new()),
            Heartbeat::new(
                "0.7.2",
                15,
                (0..=MAX_HEARTBEAT_CHECKOUTS)
                    .map(|index| checkout(&format!("w{index}"), &[]))
                    .collect(),
            ),
            Heartbeat::new("0.7.2", 15, vec![checkout("has space", &[])]),
            Heartbeat::new("0.7.2", 15, vec![checkout("grimoire", &["stale"])]),
            Heartbeat::new("0.7.2", 15, vec![checkout("grimoire", &["bad id"])]),
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn durations_read_in_minutes_hours_and_days() {
        assert_eq!(human_duration(MINUTE), "1 minute");
        assert_eq!(human_duration(90 * MINUTE), "90 minutes");
        assert_eq!(human_duration(5 * 60 * MINUTE), "5 hours");
        assert_eq!(human_duration(3 * 24 * 60 * MINUTE), "3 days");
    }
}
