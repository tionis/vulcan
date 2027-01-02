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
}

/// A device's staleness that a record reported. It is kept apart from
/// [`DeviceState`] (which only heartbeats write), under
/// [`stale_state_key`], so the staleness producer never writes over a
/// heartbeat.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleState {
    /// When the first staleness record was made.
    pub since_ms: i64,
    /// When the last record (the first or a weekly reminder) was made.
    pub reminded_ms: i64,
    /// Records made so far.
    pub records: u32,
}

/// Where a device's [`StaleState`] is kept in the outbox's producer state.
#[must_use]
pub fn stale_state_key(device: &str) -> String {
    format!("forward-stale:{device}")
}

pub fn load_stale(outbox: &Outbox, device: &str) -> Result<Option<StaleState>, AppError> {
    Ok(outbox
        .state(&stale_state_key(device))?
        .and_then(|state| serde_json::from_str(&state).ok()))
}

fn save_stale(outbox: &Outbox, device: &str, stale: StaleState) -> Result<(), AppError> {
    let json = serde_json::to_string(&stale).map_err(AppError::operation)?;
    outbox.set_state(&stale_state_key(device), &json)
}

/// Forgets a device: its state, staleness and settled problems. Its open
/// records stay until they settle or age out. `Ok(false)` when nothing was
/// known of it.
pub fn forget_device(outbox: &Outbox, device: &str) -> Result<bool, AppError> {
    let stale = outbox.state(&stale_state_key(device))?.is_some();
    outbox.remove_state(&stale_state_key(device))?;
    // Its staleness record ends with it: left open, its dedupe key would
    // swallow the record of a device later known by the same name.
    outbox.settle(
        &format!("forward:{device}:{STALE_KEY}"),
        vulcan_core::current_utc_timestamp_ms(),
    )?;
    Ok(outbox.forget_forward_device(device)? || stale)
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
    // A last heard in the future (this device's clock was set back) is not
    // recent; this heartbeat replaces it with now.
    let since = now_ms - state.last_heard_ms;
    if state.heartbeat_minutes > 0 && (0..HEARTBEAT_MIN_INTERVAL_MS).contains(&since) {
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
    if let Some(stale) = load_stale(outbox, &source.device)? {
        outbox.remove_state(&stale_state_key(&source.device))?;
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
        .plain()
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

/// How long a gap between the listener's alive marks may be before it
/// counts as downtime.
pub const ALIVE_GAP_MS: i64 = 2 * 60 * 1_000;
/// How often a stale device is reminded of.
pub const STALE_REMINDER_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
/// How long every device must be silent, while the listener runs, before
/// "nobody reporting" (or four of the longest heartbeat intervals, when
/// longer).
pub const SILENCE_AFTER_MS: i64 = 24 * 60 * 60 * 1_000;
/// The producer state of a silence of every device.
const SILENCE_STATE: &str = "forward-silence";
/// The settle key of a silence of every device.
pub const SILENCE_KEY: &str = "forward-silence";

/// A time nobody reported that a record said so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Silence {
    /// When the last device was heard before it.
    since_ms: i64,
}

/// How long of `[from_ms, now_ms]` this device could not hear anyone: the
/// gaps between the listener's alive spans (the time after the last span
/// counts once it exceeds [`ALIVE_GAP_MS`]) and the recorded silences,
/// merged. Nothing before the first span counts, so a device that never
/// marked its listener counts no downtime.
pub fn downtime_ms(outbox: &Outbox, from_ms: i64, now_ms: i64) -> Result<i64, AppError> {
    let spans = outbox.listener_spans(from_ms)?;
    let mut down = Vec::new();
    for pair in spans.windows(2) {
        down.push((pair[0].1, pair[1].0));
    }
    if let Some(&(_, end)) = spans.last() {
        if now_ms - end > ALIVE_GAP_MS {
            down.push((end, now_ms));
        }
    }
    down.extend(outbox.forward_silences(from_ms)?);
    down.sort_unstable();
    let mut total = 0;
    let mut covered_until = from_ms;
    for (start, end) in down {
        let start = start.max(covered_until);
        let end = end.min(now_ms);
        if end > start {
            total += end - start;
            covered_until = end;
        }
    }
    Ok(total)
}

/// Who a forwarding device reports to, for the producers' records.
pub trait DeviceRoutes {
    /// The collector `vault`'s `[notifications]`, when it is still served.
    fn notifications(&self, vault: &str) -> Option<super::NotificationsConfig>;
}

impl<F: Fn(&str) -> Option<super::NotificationsConfig>> DeviceRoutes for F {
    fn notifications(&self, vault: &str) -> Option<super::NotificationsConfig> {
        self(vault)
    }
}

/// What the staleness producer did on one run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StalenessOutcome {
    /// Devices newly reported stale or reminded of.
    pub stale_records: usize,
    /// Whether every device is silent ("nobody reporting").
    pub silence: bool,
}

/// The staleness producer (design §6.3), run about once a minute on the
/// collector. A device is stale when it has gone unheard for longer than
/// its `stale_after` plus two of its intervals, not counting downtime; it
/// gets one `sync` record, reminded weekly, settled by its next heartbeat.
/// When no device at all has been heard for more than [`SILENCE_AFTER_MS`]
/// (or four of the longest intervals) while the listener ran (with at
/// least two devices whose staleness is on), one
/// "nobody reporting" record replaces the per-device ones until any device
/// is heard, and the silence then counts as downtime.
pub fn produce_staleness(
    outbox: &mut Outbox,
    routes: &dyn DeviceRoutes,
    now_ms: i64,
) -> Result<StalenessOutcome, AppError> {
    let mut outcome = StalenessOutcome::default();
    let devices = load_devices(outbox)?
        .into_iter()
        .filter(|(_, state)| state.heartbeat_minutes > 0)
        .collect::<Vec<_>>();
    if settle_or_hold_silence(outbox, routes, &devices, now_ms)? {
        outcome.silence = true;
        return Ok(outcome);
    }
    for (device, state) in &devices {
        let Some(notifications) = routes.notifications(&state.vault) else {
            continue;
        };
        let Some(stale_after) = notifications.stale_after_ms(device) else {
            continue;
        };
        let interval = i64::from(state.heartbeat_minutes) * 60_000;
        let unheard =
            now_ms - state.last_heard_ms - downtime_ms(outbox, state.last_heard_ms, now_ms)?;
        if unheard <= stale_after + 2 * interval {
            continue;
        }
        let stale = load_stale(outbox, device)?;
        let records = match stale {
            None => 1,
            Some(stale) if now_ms - stale.reminded_ms >= STALE_REMINDER_MS => stale.records + 1,
            Some(_) => continue,
        };
        let key = format!("forward:{device}:{STALE_KEY}");
        let mut record = Notification::new(
            NotificationKind::Sync,
            NotificationLevel::Notify,
            &state.person,
            &state.vault,
            format!("{key}@{records}"),
            &format!("{device} has not reported for {}", human_duration(unheard)),
            format!(
                "{device} last sent a heartbeat {} ago (daemon {}). It may be off, asleep or \
                 unable to reach this device; `vulcan notify devices` shows every device.",
                human_duration(now_ms - state.last_heard_ms),
                state.daemon_version
            ),
        )
        // The version is the device's own text.
        .plain()
        .settling(key);
        record.created_ms = now_ms;
        if let Some(person) = notifications.people.get(&state.person) {
            let deliveries = plan_deliveries(&record, person, now_ms);
            if !deliveries.is_empty() && outbox.enqueue(&record, &deliveries, now_ms)? {
                outcome.stale_records += 1;
            }
        }
        save_stale(
            outbox,
            device,
            StaleState {
                since_ms: stale.map_or(now_ms, |stale| stale.since_ms),
                reminded_ms: now_ms,
                records,
            },
        )?;
    }
    Ok(outcome)
}

/// Holds, opens or ends a silence of every device. `Ok(true)` while it
/// holds, when no per-device staleness is produced.
fn settle_or_hold_silence(
    outbox: &mut Outbox,
    routes: &dyn DeviceRoutes,
    devices: &[(String, DeviceState)],
    now_ms: i64,
) -> Result<bool, AppError> {
    // A device whose staleness is off is not expected to report, so it
    // neither makes nor ends a silence.
    let devices = devices
        .iter()
        .filter(|(name, state)| {
            routes
                .notifications(&state.vault)
                .and_then(|notifications| notifications.stale_after_ms(name))
                .is_some()
        })
        .collect::<Vec<_>>();
    let Some(newest) = devices.iter().map(|(_, state)| state.last_heard_ms).max() else {
        return Ok(false);
    };
    let longest = devices
        .iter()
        .map(|(_, state)| i64::from(state.heartbeat_minutes) * 60_000)
        .max()
        .unwrap_or_default();
    let current = outbox
        .state(SILENCE_STATE)?
        .and_then(|state| serde_json::from_str::<Silence>(&state).ok());
    if let Some(silence) = current {
        if newest > silence.since_ms {
            // Someone was heard: the silence ends and counts as downtime.
            outbox.put_forward_silence(silence.since_ms, newest)?;
            outbox.settle(SILENCE_KEY, now_ms)?;
            outbox.remove_state(SILENCE_STATE)?;
            return Ok(false);
        }
        return Ok(true);
    }
    if devices.len() < 2 {
        return Ok(false);
    }
    let silent = now_ms - newest - downtime_ms(outbox, newest, now_ms)?;
    // A night with every laptop asleep is no outage.
    if silent <= SILENCE_AFTER_MS.max(4 * longest) {
        return Ok(false);
    }
    let recipients = devices
        .iter()
        .map(|(_, state)| (state.vault.clone(), state.person.clone()))
        .collect::<BTreeSet<_>>();
    let duration = human_duration(now_ms - newest);
    for (vault, person) in recipients {
        let Some(notifications) = routes.notifications(&vault) else {
            continue;
        };
        let Some(person_config) = notifications.people.get(&person) else {
            continue;
        };
        let mut record = Notification::new(
            NotificationKind::Sync,
            NotificationLevel::Notify,
            &person,
            &vault,
            format!("{SILENCE_KEY}@{newest}"),
            &format!("No device has reported for {duration}: check the ingress and its proxy"),
            format!(
                "None of the {} forwarding devices has sent a heartbeat for {duration}, which \
                 points at the notification ingress or the proxy in front of it rather than at \
                 the devices. Devices are not reported stale while this lasts.",
                devices.len()
            ),
        )
        .settling(SILENCE_KEY);
        record.created_ms = now_ms;
        let deliveries = plan_deliveries(&record, person_config, now_ms);
        if !deliveries.is_empty() {
            outbox.enqueue(&record, &deliveries, now_ms)?;
        }
    }
    let json = serde_json::to_string(&Silence { since_ms: newest }).map_err(AppError::operation)?;
    outbox.set_state(SILENCE_STATE, &json)?;
    Ok(true)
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
    fn a_forwarded_notice_does_not_count_as_hearing_from_the_device() {
        let (_temporary, mut outbox) = outbox();
        beat(&mut outbox, &[], 0);
        open(&mut outbox, "01LATE:opened", &["grimoire"], 10 * MINUTE);
        let state = load_device(&outbox, "mako").unwrap().unwrap();
        assert_eq!(state.last_heard_ms, 0);
    }

    /// A fixed notice of `problem` closing `closes`.
    fn fixed(outbox: &mut Outbox, problem: &str, closes: &[&str], now: i64) {
        let body = serde_json::to_vec(&serde_json::json!({
            "event": "sync_recovered",
            "wiki_id": "grimoire",
            "notice_id": format!("{problem}:fixed"),
            "cause": "network",
            "closes": closes,
            "title": "grimoire on y: syncing again",
        }))
        .unwrap();
        let notice = parse_forward_notice(&body).unwrap();
        record_forwarded(outbox, Some(&person()), "grimoire", &source(), &notice, now).unwrap();
    }

    /// One outage opens alpha (A) and beta (B) as one notice, `A:opened`.
    fn group_opened(outbox: &mut Outbox) {
        open(outbox, "01A:opened", &["grimoire", "saga"], 0);
        assert_eq!(open_keys(outbox), ["forward:mako:01A"]);
    }

    #[test]
    fn a_group_stays_open_when_its_first_member_is_fixed_first() {
        let (_temporary, mut outbox) = outbox();
        group_opened(&mut outbox);
        // alpha fixed: beta still holds the group's key, so nothing closes.
        fixed(&mut outbox, "01A", &[], MINUTE);
        assert_eq!(open_keys(&outbox), ["forward:mako:01A"]);
        assert!(!outbox.forward_settled("mako", "01A").unwrap());
        // beta's reminder, under its own key, survives three heartbeats,
        // which report beta's own key and the group's.
        open(&mut outbox, "01B:reminder-1", &["saga"], 2 * MINUTE);
        for at in [10, 25, 40] {
            beat(&mut outbox, &["01A", "01B"], at * MINUTE);
        }
        assert_eq!(open_keys(&outbox), ["forward:mako:01A", "forward:mako:01B"]);
        // beta fixed last: both keys close.
        fixed(&mut outbox, "01B", &["01A", "01B"], 50 * MINUTE);
        assert!(open_keys(&outbox).is_empty());
        assert!(outbox.forward_settled("mako", "01A").unwrap());
    }

    #[test]
    fn a_group_stays_open_when_its_second_member_is_fixed_first() {
        let (_temporary, mut outbox) = outbox();
        group_opened(&mut outbox);
        fixed(&mut outbox, "01B", &["01B"], MINUTE);
        assert_eq!(open_keys(&outbox), ["forward:mako:01A"]);
        fixed(&mut outbox, "01A", &["01A"], 2 * MINUTE);
        assert!(open_keys(&outbox).is_empty());
    }

    #[test]
    fn both_members_fixed_at_once_close_the_group() {
        let (_temporary, mut outbox) = outbox();
        group_opened(&mut outbox);
        fixed(&mut outbox, "01A", &["01A", "01B"], MINUTE);
        assert!(open_keys(&outbox).is_empty());
    }

    #[test]
    fn a_fix_from_an_older_device_settles_its_own_key() {
        let (_temporary, mut outbox) = outbox();
        open(&mut outbox, "01OLD:opened", &["grimoire"], 0);
        // `open` sends no `closes`, as an older device does not.
        open(&mut outbox, "01OLD:fixed", &["grimoire"], MINUTE);
        assert!(open_keys(&outbox).is_empty());
    }

    #[test]
    fn closes_is_bounded_and_never_names_staleness() {
        let notice = |closes: serde_json::Value, id: &str| {
            parse_forward_notice(
                &serde_json::to_vec(&serde_json::json!({
                    "event": "sync_recovered", "wiki_id": "grimoire",
                    "notice_id": id, "closes": closes,
                }))
                .unwrap(),
            )
        };
        assert!(notice(serde_json::json!(["01A"]), "01A:fixed").is_ok());
        assert!(notice(serde_json::json!(["stale"]), "01A:fixed").is_err());
        assert!(notice(serde_json::json!(["bad key"]), "01A:fixed").is_err());
        let keys = |count: usize| {
            (0..count)
                .map(|index| format!("k{index}"))
                .collect::<Vec<_>>()
        };
        assert!(
            notice(serde_json::json!(keys(512)), "01A:fixed").is_ok(),
            "all a device's ledger keeps on one fix"
        );
        assert!(notice(serde_json::json!(keys(513)), "01A:fixed").is_err());
        assert!(
            notice(serde_json::json!([]), "stale:fixed").is_err(),
            "no `stale` problem"
        );
    }

    #[test]
    fn a_clock_set_back_does_not_refuse_heartbeats() {
        let (_temporary, mut outbox) = outbox();
        assert!(!beat(&mut outbox, &[], 10 * DAY).rate_limited);
        // The collector's clock goes back a day.
        assert!(!beat(&mut outbox, &[], 9 * DAY).rate_limited);
        assert_eq!(
            load_device(&outbox, "mako").unwrap().unwrap().last_heard_ms,
            9 * DAY,
            "clamped to now"
        );
        assert!(beat(&mut outbox, &[], 9 * DAY + 30_000).rate_limited);
    }

    #[test]
    fn a_clock_set_back_does_not_add_a_span_a_minute() {
        let (_temporary, outbox) = outbox();
        outbox.mark_listener_alive(10 * DAY, ALIVE_GAP_MS).unwrap();
        for minute in 0..5 {
            outbox
                .mark_listener_alive(9 * DAY + minute * MINUTE, ALIVE_GAP_MS)
                .unwrap();
        }
        let spans = outbox.listener_spans(0).unwrap();
        assert_eq!(spans.len(), 1, "{spans:?}");
        assert_eq!(spans[0].1, 9 * DAY + 4 * MINUTE);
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
        save_stale(
            &outbox,
            "mako",
            StaleState {
                since_ms: 10 * MINUTE,
                reminded_ms: 10 * MINUTE,
                records: 1,
            },
        )
        .unwrap();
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
        assert!(load_stale(&outbox, "mako").unwrap().is_none());
    }

    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;

    fn routes(vault: &str) -> Option<super::super::NotificationsConfig> {
        (vault == "grimoire").then(|| super::super::NotificationsConfig {
            people: BTreeMap::from([("eric".to_string(), person())]),
            ..super::super::NotificationsConfig::default()
        })
    }

    /// Marks the listener alive every hour over `[from, to]`, as one span.
    fn alive(outbox: &Outbox, from: i64, to: i64) {
        let mut at = from;
        while at <= to {
            outbox.mark_listener_alive(at, HOUR + MINUTE).unwrap();
            at += HOUR;
        }
        outbox.mark_listener_alive(to, HOUR + MINUTE).unwrap();
    }

    fn heartbeat_from(outbox: &mut Outbox, device: &str, now: i64) {
        let source = ForwardSource {
            device: device.to_string(),
            ..source()
        };
        let heartbeat = Heartbeat::new("0.7.2", 15, Vec::new());
        record_heartbeat(
            outbox,
            Some(&person()),
            "grimoire",
            &source,
            &heartbeat,
            now,
        )
        .unwrap();
    }

    fn subjects(outbox: &Outbox) -> Vec<String> {
        outbox
            .due(i64::MAX, 100)
            .unwrap()
            .into_iter()
            .map(|due| due.notification.subject)
            .collect()
    }

    /// The staleness limit of a 15-minute device with the default 3 days.
    const LIMIT: i64 = 3 * DAY + 30 * MINUTE;

    #[test]
    fn a_device_goes_stale_after_three_days_and_is_reminded_weekly() {
        let (_temporary, mut outbox) = outbox();
        heartbeat_from(&mut outbox, "mako", 0);
        alive(&outbox, 0, LIMIT);
        assert_eq!(
            produce_staleness(&mut outbox, &routes, LIMIT)
                .unwrap()
                .stale_records,
            0
        );
        alive(&outbox, LIMIT, LIMIT + MINUTE);
        let outcome = produce_staleness(&mut outbox, &routes, LIMIT + MINUTE).unwrap();
        assert_eq!(outcome.stale_records, 1);
        assert_eq!(subjects(&outbox), ["mako has not reported for 3 days"]);
        // Not daily: the next record is a week later.
        alive(&outbox, LIMIT + MINUTE, LIMIT + 2 * DAY);
        produce_staleness(&mut outbox, &routes, LIMIT + 2 * DAY).unwrap();
        assert_eq!(subjects(&outbox).len(), 1);
        let week = LIMIT + MINUTE + STALE_REMINDER_MS;
        alive(&outbox, LIMIT + 2 * DAY, week);
        assert_eq!(
            produce_staleness(&mut outbox, &routes, week)
                .unwrap()
                .stale_records,
            1
        );
        assert_eq!(subjects(&outbox).len(), 2);
        assert_eq!(load_stale(&outbox, "mako").unwrap().unwrap().records, 2);
    }

    #[test]
    fn staleness_records_carry_the_devices_text_as_plain_text() {
        let (_temporary, mut outbox) = outbox();
        let source = source();
        let heartbeat = Heartbeat::new("[x](https://evil.example.org)", 15, Vec::new());
        heartbeat.validate().unwrap();
        record_heartbeat(
            &mut outbox,
            Some(&person()),
            "grimoire",
            &source,
            &heartbeat,
            0,
        )
        .unwrap();
        // The listener was down for a day: the body says when the device
        // was really last heard, not the time with downtime removed.
        alive(&outbox, 0, HOUR);
        alive(&outbox, DAY + HOUR, LIMIT + DAY + MINUTE);
        produce_staleness(&mut outbox, &routes, LIMIT + DAY + MINUTE).unwrap();
        let due = outbox.due(i64::MAX, 10).unwrap();
        let record = &due[0].notification;
        assert!(record.plain_text, "a device version cannot place a link");
        assert!(record.body.contains("[x](https://evil.example.org)"));
        assert!(
            record.body.contains("heartbeat 4 days ago"),
            "{}",
            record.body
        );
        assert!(record.subject.contains("3 days"), "{}", record.subject);
    }

    #[test]
    fn daily_restarts_do_not_postpone_staleness() {
        let (_temporary, mut outbox) = outbox();
        heartbeat_from(&mut outbox, "mako", 0);
        // The listener restarts daily for a self-update, down 90 seconds.
        let mut day = 0;
        while day * DAY < LIMIT + MINUTE {
            alive(
                &outbox,
                day * DAY + 90_000,
                ((day + 1) * DAY).min(LIMIT + MINUTE),
            );
            day += 1;
        }
        assert!(downtime_ms(&outbox, 0, LIMIT + MINUTE).unwrap() < 10 * MINUTE);
        // Each restart counts its 90 seconds, so staleness waits minutes,
        // not a day.
        let later = LIMIT + 10 * MINUTE;
        alive(&outbox, LIMIT + MINUTE, later);
        assert_eq!(
            produce_staleness(&mut outbox, &routes, later)
                .unwrap()
                .stale_records,
            1
        );
    }

    #[test]
    fn a_long_outage_counts_as_downtime() {
        let (_temporary, mut outbox) = outbox();
        heartbeat_from(&mut outbox, "mako", 0);
        alive(&outbox, 0, DAY);
        // The listener is down for four days.
        alive(&outbox, 5 * DAY, 5 * DAY + HOUR);
        assert_eq!(downtime_ms(&outbox, 0, 5 * DAY + HOUR).unwrap(), 4 * DAY);
        assert_eq!(
            produce_staleness(&mut outbox, &routes, 5 * DAY + HOUR)
                .unwrap()
                .stale_records,
            0
        );
        let limit = LIMIT + 4 * DAY;
        alive(&outbox, 5 * DAY + HOUR, limit + MINUTE);
        assert_eq!(
            produce_staleness(&mut outbox, &routes, limit + MINUTE)
                .unwrap()
                .stale_records,
            1
        );
    }

    #[test]
    fn a_listener_down_right_now_counts_after_two_minutes() {
        let (_temporary, outbox) = outbox();
        alive(&outbox, 0, HOUR);
        assert_eq!(downtime_ms(&outbox, 0, HOUR + MINUTE).unwrap(), 0);
        assert_eq!(downtime_ms(&outbox, 0, 2 * HOUR).unwrap(), HOUR);
        // Before the first mark nothing is known, so nothing counts.
        assert_eq!(downtime_ms(&outbox, -DAY, HOUR).unwrap(), 0);
    }

    #[test]
    fn a_gap_of_more_than_two_minutes_between_marks_is_downtime() {
        let (_temporary, outbox) = outbox();
        // Marks every minute, as the listener writes them.
        let mark = |at: i64| outbox.mark_listener_alive(at, ALIVE_GAP_MS).unwrap();
        for minute in 0..=10 {
            mark(minute * MINUTE);
        }
        // A two-minute gap (a quick restart) is still the listener running.
        for minute in 12..=20 {
            mark(minute * MINUTE);
        }
        assert_eq!(downtime_ms(&outbox, 0, 20 * MINUTE).unwrap(), 0);
        // Three minutes without a mark are three minutes of downtime.
        for minute in 23..=30 {
            mark(minute * MINUTE);
        }
        assert_eq!(downtime_ms(&outbox, 0, 30 * MINUTE).unwrap(), 3 * MINUTE);
        assert_eq!(outbox.listener_spans(0).unwrap().len(), 2);
        // Only the part inside the window counts.
        assert_eq!(
            downtime_ms(&outbox, 21 * MINUTE, 30 * MINUTE).unwrap(),
            2 * MINUTE
        );
    }

    #[test]
    fn a_restart_does_not_reset_staleness() {
        let (_temporary, mut outbox) = outbox();
        heartbeat_from(&mut outbox, "mako", 0);
        alive(&outbox, 0, LIMIT - HOUR);
        // The listener restarts after five minutes down: a new span begins.
        let restarted = LIMIT - HOUR + 5 * MINUTE;
        outbox.mark_listener_alive(restarted, ALIVE_GAP_MS).unwrap();
        alive(&outbox, restarted, LIMIT + 10 * MINUTE);
        assert_eq!(outbox.listener_spans(0).unwrap().len(), 2);
        assert_eq!(
            downtime_ms(&outbox, 0, LIMIT + 10 * MINUTE).unwrap(),
            5 * MINUTE
        );
        // Unheard time still runs from the last heartbeat, less the five
        // minutes down, not from the restart.
        assert_eq!(
            produce_staleness(&mut outbox, &routes, LIMIT + 5 * MINUTE)
                .unwrap()
                .stale_records,
            0
        );
        assert_eq!(
            produce_staleness(&mut outbox, &routes, LIMIT + 10 * MINUTE)
                .unwrap()
                .stale_records,
            1
        );
    }

    #[test]
    fn a_proxy_outage_is_one_record_and_no_device_goes_stale() {
        let (_temporary, mut outbox) = outbox();
        heartbeat_from(&mut outbox, "mako", 0);
        heartbeat_from(&mut outbox, "normandy", 0);
        // A night with every device asleep is not yet a silence.
        alive(&outbox, 0, 20 * HOUR);
        assert!(
            !produce_staleness(&mut outbox, &routes, 20 * HOUR)
                .unwrap()
                .silence
        );
        assert!(subjects(&outbox).is_empty());
        alive(&outbox, 20 * HOUR, DAY + MINUTE);
        let outcome = produce_staleness(&mut outbox, &routes, DAY + MINUTE).unwrap();
        assert!(outcome.silence);
        assert_eq!(
            subjects(&outbox),
            ["No device has reported for 24 hours: check the ingress and its proxy"]
        );
        // Four days of silence: still one record, no device stale.
        alive(&outbox, DAY + MINUTE, 4 * DAY);
        assert!(
            produce_staleness(&mut outbox, &routes, 4 * DAY)
                .unwrap()
                .silence
        );
        assert_eq!(subjects(&outbox).len(), 1);
        // The proxy is fixed and mako is heard: the silence settles and
        // counts as downtime, so normandy is not stale at once.
        heartbeat_from(&mut outbox, "mako", 4 * DAY);
        alive(&outbox, 4 * DAY, 4 * DAY + MINUTE);
        let outcome = produce_staleness(&mut outbox, &routes, 4 * DAY + MINUTE).unwrap();
        assert!(!outcome.silence);
        assert_eq!(outcome.stale_records, 0);
        assert!(subjects(&outbox).is_empty(), "the silence record settled");
        // normandy stays silent: stale once 3 days pass after the silence.
        let limit = 4 * DAY + LIMIT;
        alive(&outbox, 4 * DAY + MINUTE, limit + MINUTE);
        heartbeat_from(&mut outbox, "mako", limit);
        let outcome = produce_staleness(&mut outbox, &routes, limit + MINUTE).unwrap();
        assert_eq!(outcome.stale_records, 1);
        assert_eq!(subjects(&outbox), ["normandy has not reported for 3 days"]);
    }

    #[test]
    fn a_device_with_staleness_off_takes_no_part_in_a_silence() {
        let (_temporary, mut outbox) = outbox();
        heartbeat_from(&mut outbox, "mako", 0);
        heartbeat_from(&mut outbox, "normandy", 0);
        alive(&outbox, 0, 2 * DAY);
        let normandy_off = |vault: &str| {
            routes(vault).map(|mut config| {
                config.devices.insert(
                    "normandy".to_string(),
                    vulcan_core::config::NotificationDeviceConfig {
                        stale_after: Some("off".to_string()),
                    },
                );
                config
            })
        };
        // Only mako is watched, and one device alone is never a silence.
        assert!(
            !produce_staleness(&mut outbox, &normandy_off, 2 * DAY)
                .unwrap()
                .silence
        );
    }

    #[test]
    fn one_device_alone_is_never_a_silence() {
        let (_temporary, mut outbox) = outbox();
        heartbeat_from(&mut outbox, "mako", 0);
        alive(&outbox, 0, DAY);
        assert!(
            !produce_staleness(&mut outbox, &routes, DAY)
                .unwrap()
                .silence
        );
    }

    #[test]
    fn staleness_follows_the_devices_setting() {
        let (_temporary, mut outbox) = outbox();
        heartbeat_from(&mut outbox, "mako", 0);
        alive(&outbox, 0, 10 * DAY);
        let off = |vault: &str| {
            routes(vault).map(|mut config| {
                config.devices.insert(
                    "mako".to_string(),
                    vulcan_core::config::NotificationDeviceConfig {
                        stale_after: Some("off".to_string()),
                    },
                );
                config
            })
        };
        assert_eq!(
            produce_staleness(&mut outbox, &off, 10 * DAY)
                .unwrap()
                .stale_records,
            0
        );
        // An unknown vault (no longer served) reports nothing either.
        let none = |_: &str| None;
        assert_eq!(
            produce_staleness(&mut outbox, &none, 10 * DAY)
                .unwrap()
                .stale_records,
            0
        );
    }

    #[test]
    fn forgetting_a_stale_device_settles_its_record_so_the_next_comes_through() {
        let (_temporary, mut outbox) = outbox();
        heartbeat_from(&mut outbox, "mako", 0);
        alive(&outbox, 0, LIMIT + MINUTE);
        produce_staleness(&mut outbox, &routes, LIMIT + MINUTE).unwrap();
        assert_eq!(
            outbox.open_settles_newest("forward:mako:").unwrap().len(),
            1
        );
        assert!(forget_device(&outbox, "mako").unwrap());
        assert!(outbox
            .open_settles_newest("forward:mako:")
            .unwrap()
            .is_empty());
        // The device comes back and goes silent again: a new record.
        heartbeat_from(&mut outbox, "mako", 2 * LIMIT);
        alive(&outbox, LIMIT + MINUTE, 3 * LIMIT + MINUTE);
        assert_eq!(
            produce_staleness(&mut outbox, &routes, 3 * LIMIT + MINUTE)
                .unwrap()
                .stale_records,
            1
        );
    }

    #[test]
    fn forgetting_a_device_removes_its_state() {
        let (_temporary, mut outbox) = outbox();
        heartbeat_from(&mut outbox, "mako", 0);
        assert!(forget_device(&outbox, "mako").unwrap());
        assert!(load_device(&outbox, "mako").unwrap().is_none());
        assert!(!forget_device(&outbox, "mako").unwrap());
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
