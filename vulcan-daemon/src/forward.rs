//! Central sync notifications, the device side
//! (`docs/design/central-sync-notifications.md`): what this device's
//! checkouts look like to a collector, for its heartbeats and for
//! `vulcan notify devices`, and the heartbeats themselves. Sync notices
//! reach the collector through the alert ledger's `forward` sink; a
//! heartbeat bypasses the ledger, so a missed one is missed and a device
//! back after a day sends one, not 96.

use crate::problems::{Problem, ProblemClass};
use crate::registry::DaemonConfig;
use crate::registry::DaemonForwardConfig;
use crate::supervisor::SupervisedSyncJob;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};
use vulcan_app::notify::devices::{
    load_devices, load_stale, CheckoutState, Heartbeat, HeartbeatCheckout, MAX_HEARTBEAT_CHECKOUTS,
};
use vulcan_app::notify::outbox::Outbox;
use vulcan_sync::SyncJobState;

/// Every checkout this device's daemon syncs, with its derived state
/// (design §6.1), from the registry, the retained jobs and the open
/// problems under `state_root`. Reads files only, so it works without a
/// running daemon.
pub fn local_checkouts(
    config: &DaemonConfig,
    state_root: &Path,
) -> Result<Vec<HeartbeatCheckout>, String> {
    // An unreadable state is an error, never "no problems": two heartbeats
    // saying so would settle every forwarded problem on the collector.
    let problems = crate::problems::stored_problems(state_root)
        .map_err(|error| format!("cannot read problems.json: {error}"))?;
    let jobs = crate::supervisor::SyncSupervisor::inspect_at(state_root.join("daemon/jobs.json"))
        .and_then(|supervisor| supervisor.list())
        .map_err(|error| format!("cannot read jobs.json: {error}"))?;
    let mut by_wiki: BTreeMap<&str, Vec<&SupervisedSyncJob>> = BTreeMap::new();
    for job in &jobs {
        if let Some(wiki) = job.job.wiki_id.as_deref() {
            by_wiki.entry(wiki).or_default().push(job);
        }
    }
    Ok(config
        .vaults
        .iter()
        .filter(|registration| registration.sync_backend.as_deref() != Some("none"))
        .take(MAX_HEARTBEAT_CHECKOUTS)
        .map(|registration| {
            let wiki = registration.id.as_str();
            let own = problems
                .iter()
                .filter(|problem| problem.wiki_id == wiki)
                .collect::<Vec<_>>();
            let jobs = by_wiki.get(wiki).map_or(&[][..], Vec::as_slice);
            checkout(wiki, registration.sync_paused, &own, jobs)
        })
        .collect())
}

/// When a heartbeat is due (design §6.1): at daemon start, every interval,
/// and when the wall clock jumps ahead of the monotonic clock by more than
/// two intervals, which is a resume from sleep (the daemon has no sleep
/// event of its own; the monotonic clock stops while the machine sleeps).
#[derive(Debug, Clone)]
pub struct HeartbeatTimer {
    interval: Duration,
    last_sent: Option<Instant>,
    last_check: Option<(Instant, SystemTime)>,
    /// The last attempt reached nobody.
    unreachable: bool,
}

impl HeartbeatTimer {
    #[must_use]
    pub fn new(minutes: u32) -> Self {
        Self {
            interval: Duration::from_secs(u64::from(minutes) * 60),
            last_sent: None,
            last_check: None,
            unreachable: false,
        }
    }

    /// Whether a heartbeat is due at `(mono, wall)`; call [`Self::sent`]
    /// after sending one.
    pub fn due(&mut self, mono: Instant, wall: SystemTime) -> bool {
        let resumed = self.last_check.is_some_and(|(then_mono, then_wall)| {
            let wall_elapsed = wall.duration_since(then_wall).unwrap_or_default();
            let mono_elapsed = mono.saturating_duration_since(then_mono);
            wall_elapsed.saturating_sub(mono_elapsed) > 2 * self.interval
        });
        self.last_check = Some((mono, wall));
        resumed
            || self
                .last_sent
                .is_none_or(|sent| mono.saturating_duration_since(sent) >= self.interval)
    }

    pub fn sent(&mut self, mono: Instant) {
        self.last_sent = Some(mono);
        self.unreachable = false;
    }

    /// Notes an attempt that reached nobody, which leaves the heartbeat due.
    /// Whether it is the first in a row: a device offline for hours tries at
    /// every wake but logs once.
    pub fn unreachable(&mut self) -> bool {
        !std::mem::replace(&mut self.unreachable, true)
    }
}

/// This device's heartbeat: its version, interval and checkouts; an error
/// when its sync state cannot be read.
pub fn heartbeat(
    config: &DaemonConfig,
    state_root: &Path,
    minutes: u32,
) -> Result<Heartbeat, String> {
    Ok(Heartbeat::new(
        env!("CARGO_PKG_VERSION"),
        minutes,
        local_checkouts(config, state_root)?,
    ))
}

/// What became of one heartbeat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeartbeatSend {
    /// Taken, or refused as too soon after another (429).
    Sent,
    /// The collector answered with another status: missed, not retried.
    Refused(u16),
    /// Nothing reached the collector (the network is not up after a
    /// resume, say): worth trying again at the next wake.
    Transport(String),
    /// Not sent: the sync state or the token could not be read.
    Skipped(String),
}

/// Posts `body` to the collector with the device token; the HTTP status,
/// or why nothing was sent.
pub fn post_forward(
    forward: &DaemonForwardConfig,
    client: &reqwest::blocking::Client,
    body: &[u8],
    idempotency_key: Option<&str>,
) -> Result<u16, String> {
    let token = std::env::var(&forward.token_env).map_err(|_| {
        format!(
            "`{}` is not set (put the token in daemon.env)",
            forward.token_env
        )
    })?;
    let mut request = client
        .post(forward.url())
        .header("User-Agent", "vulcan-daemon/1")
        .header("Content-Type", "application/json")
        .bearer_auth(token)
        .body(body.to_vec());
    if let Some(key) = idempotency_key {
        request = request.header("Idempotency-Key", key);
    }
    request
        .send()
        .map(|response| response.status().as_u16())
        .map_err(|error| format!("cannot reach {}: {error}", forward.url()))
}

/// Sends this device's heartbeat, logging what went wrong; a 429 (one was
/// taken within the last minute) is fine. A transport error is left to the
/// caller to log, since it is retried at every wake.
#[must_use = "a transport error should be retried"]
pub fn send_heartbeat(
    forward: &DaemonForwardConfig,
    client: &reqwest::blocking::Client,
    config: &DaemonConfig,
    state_root: &Path,
) -> HeartbeatSend {
    let outcome = match heartbeat(config, state_root, forward.heartbeat_minutes)
        .and_then(|beat| serde_json::to_vec(&beat).map_err(|error| error.to_string()))
    {
        Err(error) => HeartbeatSend::Skipped(error),
        Ok(body) => match std::env::var(&forward.token_env) {
            Err(_) => HeartbeatSend::Skipped(format!("`{}` is not set", forward.token_env)),
            Ok(_) => match post_forward(forward, client, &body, None) {
                Ok(status) if (200..300).contains(&status) || status == 429 => HeartbeatSend::Sent,
                Ok(status) => HeartbeatSend::Refused(status),
                Err(error) => HeartbeatSend::Transport(error),
            },
        },
    };
    match &outcome {
        HeartbeatSend::Sent | HeartbeatSend::Transport(_) => {}
        HeartbeatSend::Refused(status) => eprintln!(
            "level=warning event=notify_heartbeat_failed status={status}; the collector refused the heartbeat"
        ),
        HeartbeatSend::Skipped(error) => {
            eprintln!("level=warning event=notify_heartbeat_skipped; {error}");
        }
    }
    outcome
}

/// What `vulcan notify forward test` did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ForwardTestReport {
    pub url: String,
    pub vault: String,
    pub device: String,
    /// The heartbeat sent (or, with `dry_run`, that would be sent); absent
    /// when heartbeats are off (`heartbeat_minutes = 0`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heartbeat: Option<Heartbeat>,
    /// The collector's answers, absent on a dry run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heartbeat_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice_status: Option<u16>,
    pub dry_run: bool,
    /// Whether both were taken: the heartbeat (a 429 means the daemon sent
    /// one within the last minute, which is as good) and the notice.
    pub ok: bool,
    /// What a refusal most likely means.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// Sends a heartbeat and a test notice, which the collector records as a
/// `silent` record, to check `[notifications.forward]` end to end.
pub fn forward_test(
    forward: &DaemonForwardConfig,
    config: &DaemonConfig,
    state_root: &Path,
    dry_run: bool,
) -> Result<ForwardTestReport, String> {
    let device = vulcan_app::hub::local_device_name();
    // With heartbeats off none is sent: one would register an interval the
    // device never keeps, and it would go stale.
    let beat = if forward.heartbeat_minutes == 0 {
        None
    } else {
        Some(heartbeat(config, state_root, forward.heartbeat_minutes)?)
    };
    let mut report = ForwardTestReport {
        url: forward.url(),
        vault: forward.vault.clone(),
        device: device.clone(),
        heartbeat: beat,
        heartbeat_status: None,
        notice_status: None,
        dry_run,
        ok: false,
        hint: None,
    };
    if dry_run {
        return Ok(report);
    }
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| error.to_string())?;
    let heartbeat_status = match &report.heartbeat {
        Some(beat) => {
            let body = serde_json::to_vec(beat).map_err(|error| error.to_string())?;
            Some(post_forward(forward, &client, &body, None)?)
        }
        None => None,
    };
    let notice_id = format!("test-{}:test", ulid::Ulid::new());
    let notice = serde_json::json!({
        "version": 1,
        "event": vulcan_app::notify::forward::SYNC_FORWARD_TEST,
        "wiki_id": forward.vault,
        "notice_id": notice_id,
        "machine": device,
        "title": format!("{} on {device}: forwarding works", forward.vault),
        "body": "A test notice from `vulcan notify forward test`; nothing to do.",
    });
    let body = serde_json::to_vec(&notice).map_err(|error| error.to_string())?;
    let notice_status = post_forward(
        forward,
        &client,
        &body,
        Some(&format!("vulcan-sync-notice-{notice_id}")),
    )?;
    let taken = |status: u16| (200..300).contains(&status);
    report.ok = heartbeat_status.is_none_or(|status| taken(status) || status == 429)
        && taken(notice_status);
    report.hint = heartbeat_status
        .into_iter()
        .chain([notice_status])
        .find(|status| !taken(*status) && *status != 429)
        .map(|status| refusal_hint(status).to_string());
    report.heartbeat_status = heartbeat_status;
    report.notice_status = Some(notice_status);
    Ok(report)
}

/// What the collector's refusal most likely means.
fn refusal_hint(status: u16) -> &'static str {
    match status {
        401 => "the token is unknown or revoked on the collector; check `token_env` and daemon.env",
        403 => "the token is not a `forward` token of this vault; check `vault`",
        404 => {
            "the collector does not serve this vault on that endpoint; check `endpoint` and `vault`"
        }
        409 => "the token's person is not in the collector vault's `[notifications.people]`",
        413 | 400 => {
            "the collector refused the request body; are both devices on releases with forwarding?"
        }
        _ => "the collector or its proxy refused the request; see its logs",
    }
}

/// How long a device token may go without a heartbeat before doctor says
/// so (design §6.2).
const SILENT_TOKEN_MS: i64 = 2 * 24 * 60 * 60 * 1_000;
/// How long doctor reports an abandoned delivery.
const ABANDONED_REPORT_MS: i64 = 14 * 24 * 60 * 60 * 1_000;

/// What `vulcan doctor` reports about forwarding, as `config` issues. On a
/// device that forwards: a token variable that neither the environment nor
/// `daemon.env` sets (`forward-token-unset`). On any device: deliveries the
/// alert ledger gave up on (`notify-abandoned-deliveries`). On the
/// collector, for the vault `vault_id`: a device token that has not sent a
/// heartbeat two days after it was made (`forward-device-silent`, which is
/// also what a device on an older release that ignores
/// `[notifications.forward]` looks like), a token whose person the vault
/// does not declare (`forward-unknown-person`), and a device reported
/// stale (`forward-device-stale`).
#[must_use]
pub fn forward_doctor_issues(
    config: &DaemonConfig,
    config_directory: Option<&Path>,
    state_root: &Path,
    vault_id: Option<&str>,
    notifications: &vulcan_core::config::NotificationsConfig,
    now_ms: i64,
) -> Vec<vulcan_core::DoctorDiagnosticIssue> {
    let mut issues = Vec::new();
    if let Some(forward) = &config.notifications.forward {
        let in_file = config_directory
            .and_then(|directory| crate::environment::daemon_environment_names(directory).ok())
            .is_some_and(|names| names.contains(&forward.token_env));
        if std::env::var_os(&forward.token_env).is_none() && !in_file {
            issues.push(issue(
                "forward-token-unset",
                "daemon.toml",
                format!(
                    "`[notifications.forward]` names `{}`, which neither the environment nor \
                     daemon.env sets, so nothing reaches the collector; put the device token \
                     there and run `vulcan notify forward test`",
                    forward.token_env
                ),
            ));
        }
    }
    let telegram = crate::alert_delivery::telegram_alert_sink(config);
    if let Ok(status) =
        crate::alert_delivery::alert_delivery_status(&config.notifications, telegram, state_root)
    {
        // Only recent ones: the ledger keeps abandoned records until it
        // fills, and a fixed problem should stop warning.
        let since = u64::try_from(now_ms - ABANDONED_REPORT_MS).unwrap_or_default();
        let recent = status
            .abandoned_deliveries
            .iter()
            .filter(|delivery| delivery.next_attempt_unix_ms >= since)
            .collect::<Vec<_>>();
        if !recent.is_empty() {
            let mut sinks = recent
                .iter()
                .map(|delivery| delivery.sink.as_str())
                .collect::<Vec<_>>();
            sinks.sort_unstable();
            sinks.dedup();
            issues.push(issue(
                "notify-abandoned-deliveries",
                "daemon.toml",
                format!(
                    "{} sync notice deliveries were given up on (a configuration error or a \
                     week of retries) for {}; `vulcan daemon alert-status` lists them",
                    recent.len(),
                    sinks.join(", ")
                ),
            ));
        }
    }
    if let Some(vault_id) = vault_id {
        collector_issues(
            config,
            state_root,
            vault_id,
            notifications,
            now_ms,
            &mut issues,
        );
    }
    issues
}

/// The collector's findings about the device tokens of `vault_id`.
fn collector_issues(
    config: &DaemonConfig,
    state_root: &Path,
    vault_id: &str,
    notifications: &vulcan_core::config::NotificationsConfig,
    now_ms: i64,
    issues: &mut Vec<vulcan_core::DoctorDiagnosticIssue>,
) {
    let Some(registration) = config
        .vaults
        .iter()
        .find(|registration| registration.id.as_str() == vault_id)
    else {
        return;
    };
    let tokens = crate::api_tokens::ApiTokenStore::at(state_root)
        .list()
        .unwrap_or_default();
    let outbox = Outbox::open_existing(state_root).ok().flatten();
    let devices = outbox
        .as_ref()
        .and_then(|outbox| load_devices(outbox).ok())
        .unwrap_or_default();
    for token in tokens
        .iter()
        .filter(|token| token.registration_id == registration.registration_id)
    {
        let Some(forward) = &token.forward else {
            continue;
        };
        if !notifications.people.contains_key(&forward.person) {
            issues.push(issue(
                "forward-unknown-person",
                ".vulcan/config.toml",
                format!(
                    "the forward token of device `{}` is for `{}`, who is not in \
                     `[notifications.people]`, so its notices are refused",
                    forward.device, forward.person
                ),
            ));
        }
        let created = i64::try_from(token.created_unix_ms).unwrap_or(i64::MAX);
        let heard_since = devices
            .iter()
            .any(|(device, state)| device == &forward.device && state.last_heard_ms >= created);
        if !heard_since && now_ms - created > SILENT_TOKEN_MS {
            issues.push(issue(
                "forward-device-silent",
                ".vulcan/config.toml",
                format!(
                    "device `{}` has a forward token made {} ago but has sent no heartbeat \
                     since; check its `[notifications.forward]` and release, and run `vulcan \
                     notify forward test` there",
                    forward.device,
                    vulcan_app::notify::devices::human_duration(now_ms - created)
                ),
            ));
        }
    }
    for (device, state) in &devices {
        if state.vault != vault_id {
            continue;
        }
        let stale = outbox
            .as_ref()
            .and_then(|outbox| load_stale(outbox, device).ok().flatten());
        if let Some(stale) = stale {
            issues.push(issue(
                "forward-device-stale",
                ".vulcan/config.toml",
                format!(
                    "device `{device}` has not reported since {} ago (reported stale {} ago); \
                     `vulcan notify devices` shows every device",
                    vulcan_app::notify::devices::human_duration(now_ms - state.last_heard_ms),
                    vulcan_app::notify::devices::human_duration(now_ms - stale.since_ms)
                ),
            ));
        }
    }
}

fn issue(code: &str, path: &str, message: String) -> vulcan_core::DoctorDiagnosticIssue {
    vulcan_core::DoctorDiagnosticIssue {
        document_path: Some(path.to_string()),
        message,
        code: Some(code.to_string()),
        ..Default::default()
    }
}

/// What `vulcan notify devices` shows (design §6.2): this device's own
/// checkouts and every device that forwards to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DevicesReport {
    pub this_device: ThisDevice,
    /// Forwarding devices by name: those heard from, and those holding a
    /// `forward` token that never sent a heartbeat.
    pub devices: Vec<DeviceReport>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ThisDevice {
    pub device: String,
    pub daemon_version: String,
    pub checkouts: Vec<HeartbeatCheckout>,
    /// Why this device's checkouts could not be read (no heartbeat is sent
    /// then either).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkouts_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeviceReport {
    pub device: String,
    /// The collector vault its token or last heartbeat names.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vault: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
    /// When its last heartbeat was received, on this device's clock;
    /// absent when it was never heard.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_heard_unix_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daemon_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heartbeat_minutes: Option<u32>,
    pub checkouts: Vec<HeartbeatCheckout>,
    /// Reported stale, and not heard since.
    pub stale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stale_since_unix_ms: Option<i64>,
    /// Its staleness limit from the collector's `[notifications.devices]`;
    /// absent when staleness is off for it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stale_after_ms: Option<i64>,
    /// Whether a live `forward` token names it.
    pub token: bool,
    /// When its token was made, for one never heard.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_created_unix_ms: Option<u64>,
}

/// Builds the devices report from the outbox, the token store and the
/// registry under `state_root`, reading files only.
pub fn devices_report(
    config: &DaemonConfig,
    state_root: &Path,
    daemon_version: &str,
) -> Result<DevicesReport, String> {
    let checkouts = local_checkouts(config, state_root);
    let this_device = ThisDevice {
        device: vulcan_app::hub::local_device_name(),
        daemon_version: daemon_version.to_string(),
        checkouts_error: checkouts.as_ref().err().cloned(),
        checkouts: checkouts.unwrap_or_default(),
    };
    let mut devices = BTreeMap::<String, DeviceReport>::new();
    if let Some(outbox) = Outbox::open_existing(state_root).map_err(|error| error.to_string())? {
        for (device, state) in load_devices(&outbox).map_err(|error| error.to_string())? {
            let stale = load_stale(&outbox, &device).map_err(|error| error.to_string())?;
            devices.insert(
                device.clone(),
                DeviceReport {
                    device,
                    vault: Some(state.vault),
                    person: Some(state.person),
                    last_heard_unix_ms: Some(state.last_heard_ms),
                    daemon_version: Some(state.daemon_version),
                    heartbeat_minutes: Some(state.heartbeat_minutes),
                    checkouts: state.checkouts,
                    stale: stale.is_some(),
                    stale_since_unix_ms: stale.map(|stale| stale.since_ms),
                    stale_after_ms: None,
                    token: false,
                    token_created_unix_ms: None,
                },
            );
        }
    }
    let tokens = crate::api_tokens::ApiTokenStore::at(state_root)
        .list()
        .map_err(|error| error.to_string())?;
    for token in tokens {
        let Some(forward) = token.forward else {
            continue;
        };
        let vault = config
            .vaults
            .iter()
            .find(|registration| registration.registration_id == token.registration_id)
            .map_or(token.wiki_id, |registration| registration.id.to_string());
        let report = devices
            .entry(forward.device.clone())
            .or_insert_with(|| DeviceReport {
                device: forward.device.clone(),
                vault: Some(vault),
                person: Some(forward.person.clone()),
                last_heard_unix_ms: None,
                daemon_version: None,
                heartbeat_minutes: None,
                checkouts: Vec::new(),
                stale: false,
                stale_since_unix_ms: None,
                stale_after_ms: None,
                token: false,
                token_created_unix_ms: None,
            });
        report.token = true;
        report.token_created_unix_ms = Some(token.created_unix_ms);
    }
    let mut notifications = BTreeMap::new();
    for report in devices.values_mut() {
        let Some(vault) = report.vault.clone() else {
            continue;
        };
        let config = notifications.entry(vault.clone()).or_insert_with(|| {
            config
                .vaults
                .iter()
                .find(|registration| registration.id.as_str() == vault)
                .map_or_else(Default::default, |registration| {
                    vulcan_core::load_vault_config(&vulcan_core::VaultPaths::new(
                        &registration.path,
                    ))
                    .config
                    .notifications
                })
        });
        report.stale_after_ms = config.stale_after_ms(&report.device);
    }
    Ok(DevicesReport {
        this_device,
        devices: devices.into_values().collect(),
    })
}

/// Forgets a forwarding device's state on this device (`vulcan notify
/// devices forget`). `Ok(false)` when nothing was known of it.
pub fn forget_device(state_root: &Path, device: &str, dry_run: bool) -> Result<bool, String> {
    let Some(outbox) = Outbox::open_existing(state_root).map_err(|error| error.to_string())? else {
        return Ok(false);
    };
    if dry_run {
        return Ok(load_devices(&outbox)
            .map_err(|error| error.to_string())?
            .iter()
            .any(|(name, _)| name == device)
            || load_stale(&outbox, device)
                .map_err(|error| error.to_string())?
                .is_some());
    }
    vulcan_app::notify::devices::forget_device(&outbox, device).map_err(|error| error.to_string())
}

/// One checkout's state: `needs-you` over `failing` over `paused` over
/// `ok`.
fn checkout(
    wiki: &str,
    paused: bool,
    problems: &[&Problem],
    jobs: &[&SupervisedSyncJob],
) -> HeartbeatCheckout {
    let finished = |job: &&&SupervisedSyncJob| {
        !matches!(job.job.state, SyncJobState::Queued | SyncJobState::Running)
    };
    let latest = jobs
        .iter()
        .filter(finished)
        .max_by_key(|job| job_time_ms(job));
    let last_success_unix_seconds = jobs
        .iter()
        .filter(|job| job.job.state == SyncJobState::Succeeded)
        .filter_map(|job| job_time_ms(job))
        .max()
        .map(|ms| ms / 1000);
    let state = if problems
        .iter()
        .any(|problem| problem.class == ProblemClass::NeedsYou)
    {
        CheckoutState::NeedsYou
    } else if latest.is_some_and(|job| job.job.state == SyncJobState::Failed)
        || problems
            .iter()
            .any(|problem| problem.class == ProblemClass::Persisting && problem.notified.is_some())
    {
        CheckoutState::Failing
    } else if paused || latest.is_some_and(|job| crate::alerts::held_back(&job.job)) {
        CheckoutState::Paused
    } else {
        CheckoutState::Ok
    };
    // Each notified problem under its own key (its reminders and fix use
    // it) and under its opening's (a group member's is the group's).
    let mut open_problems = problems
        .iter()
        .filter(|problem| problem.notified.is_some())
        .flat_map(|problem| {
            std::iter::once(problem.id.clone()).chain(crate::problems::notified_key(problem))
        })
        .collect::<Vec<_>>();
    open_problems.sort();
    open_problems.dedup();
    HeartbeatCheckout {
        wiki: wiki.to_string(),
        state,
        last_success_unix_seconds,
        open_problems,
    }
}

/// When a job was made: its id is a ULID.
fn job_time_ms(job: &SupervisedSyncJob) -> Option<u64> {
    ulid::Ulid::from_string(&job.job.id)
        .ok()
        .map(|id| id.timestamp_ms())
}

#[cfg(test)]
mod tests {
    use super::*;
    use vulcan_sync::{SyncJob, SyncJobTrigger};

    fn job(state: SyncJobState, at_ms: u64) -> SupervisedSyncJob {
        SupervisedSyncJob {
            job: SyncJob {
                version: 1,
                id: ulid::Ulid::from_parts(at_ms, 1).to_string(),
                wiki_id: Some("grimoire".to_string()),
                backend: "git".to_string(),
                vault: "/vault".into(),
                trigger: SyncJobTrigger::Poll,
                state,
                status: None,
                error: None,
            },
            triggers: vec![SyncJobTrigger::Poll],
            watch: None,
        }
    }

    fn problem(class: ProblemClass, notified: Option<&str>) -> Problem {
        serde_json::from_value(serde_json::json!({
            "id": "01MB0000000000000000000000",
            "wiki_id": "grimoire",
            "cause": "failure:network",
            "class": class.as_str(),
            "opened_unix_ms": 0,
            "last_failed_unix_ms": 0,
            "failing_cycles": 1,
            "notified": notified,
            "latest_job_id": "job",
            "state": "failed",
        }))
        .unwrap()
    }

    #[test]
    fn a_checkouts_state_follows_its_problems_jobs_and_pause() {
        let succeeded = job(SyncJobState::Succeeded, 1_000_000);
        let failed = job(SyncJobState::Failed, 2_000_000);
        let ok = checkout("grimoire", false, &[], &[&succeeded]);
        assert_eq!(ok.state, CheckoutState::Ok);
        assert_eq!(ok.last_success_unix_seconds, Some(1_000));
        assert_eq!(
            checkout("grimoire", false, &[], &[&succeeded, &failed]).state,
            CheckoutState::Failing
        );
        assert_eq!(
            checkout("grimoire", true, &[], &[&succeeded]).state,
            CheckoutState::Paused
        );
        let quiet = problem(ProblemClass::Persisting, None);
        assert_eq!(
            checkout("grimoire", false, &[&quiet], &[&succeeded]).state,
            CheckoutState::Ok,
            "a persisting problem counts once it notified"
        );
        let told = problem(ProblemClass::Persisting, Some("01PROB:opened"));
        let failing = checkout("grimoire", true, &[&told], &[&succeeded]);
        assert_eq!(failing.state, CheckoutState::Failing);
        assert_eq!(
            failing.open_problems,
            ["01MB0000000000000000000000", "01PROB"],
            "its own key and its opening's"
        );
        let needs = problem(ProblemClass::NeedsYou, Some("01NEED:opened"));
        assert_eq!(
            checkout("grimoire", false, &[&needs, &told], &[&failed]).state,
            CheckoutState::NeedsYou
        );
    }

    #[test]
    fn group_members_report_their_own_keys_and_the_groups_once() {
        let first = problem(ProblemClass::Persisting, Some("01GROUP:opened"));
        let second = Problem {
            id: "01MB0000000000000000000001".to_string(),
            cause: "failure:repository".to_string(),
            ..first.clone()
        };
        let checkout = checkout("grimoire", false, &[&first, &second], &[]);
        assert_eq!(
            checkout.open_problems,
            [
                "01GROUP",
                "01MB0000000000000000000000",
                "01MB0000000000000000000001"
            ]
        );
        assert_eq!(checkout.last_success_unix_seconds, None);
    }

    #[test]
    fn a_device_with_a_token_but_no_heartbeat_shows_as_never_heard() {
        let temporary = tempfile::tempdir().unwrap();
        crate::api_tokens::ApiTokenStore::at(temporary.path())
            .create_forward(
                ulid::Ulid::new(),
                "grimoire",
                None,
                crate::api_tokens::ForwardTokenSettings {
                    device: "normandy".to_string(),
                    person: "eric".to_string(),
                    may_alert: true,
                },
                false,
                false,
            )
            .unwrap();
        let report = devices_report(&DaemonConfig::default(), temporary.path(), "0.7.2").unwrap();
        assert_eq!(report.this_device.daemon_version, "0.7.2");
        assert!(report.this_device.checkouts.is_empty());
        let normandy = &report.devices[0];
        assert_eq!(normandy.device, "normandy");
        assert!(normandy.token && normandy.last_heard_unix_ms.is_none());
        assert_eq!(normandy.vault.as_deref(), Some("grimoire"));
        assert!(!normandy.stale);
        assert_eq!(
            normandy.stale_after_ms,
            Some(vulcan_core::config::DEFAULT_STALE_AFTER_MS)
        );
        assert!(!forget_device(temporary.path(), "normandy", false).unwrap());
    }

    #[test]
    fn heartbeats_are_due_at_start_every_interval_and_after_a_resume() {
        let mut timer = HeartbeatTimer::new(15);
        let mono = Instant::now();
        let wall = SystemTime::now();
        assert!(timer.due(mono, wall), "at start");
        timer.sent(mono);
        let minute = Duration::from_secs(60);
        assert!(!timer.due(mono + 5 * minute, wall + 5 * minute));
        assert!(timer.due(mono + 15 * minute, wall + 15 * minute));
        timer.sent(mono + 15 * minute);
        // The machine slept for two hours: the wall clock moved, the
        // monotonic one barely.
        assert!(timer.due(
            mono + 16 * minute,
            wall + 16 * minute + Duration::from_hours(2)
        ));
        timer.sent(mono + 16 * minute);
        // A small clock adjustment is no resume.
        assert!(!timer.due(
            mono + 17 * minute,
            wall + 17 * minute + Duration::from_hours(2) + 10 * minute
        ));
    }

    /// Answers each request with the next status, returning what came in.
    fn collector(statuses: Vec<u16>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for status in statuses {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut bytes = Vec::new();
                let mut buffer = [0_u8; 8192];
                loop {
                    let read = stream.read(&mut buffer).unwrap();
                    bytes.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&bytes).to_string();
                    let Some(end) = text.find("\r\n\r\n") else {
                        continue;
                    };
                    let length = text[..end]
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length: ")
                                .and_then(|value| value.parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if bytes.len() >= end + 4 + length {
                        break;
                    }
                }
                write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Length: 2\r\nContent-Type: application/json\r\n\r\n{{}}"
                )
                .unwrap();
                requests.push(String::from_utf8_lossy(&bytes).to_string());
            }
            requests
        });
        (format!("http://{address}"), handle)
    }

    fn forward_config(endpoint: String, token_env: &str) -> DaemonForwardConfig {
        DaemonForwardConfig {
            endpoint,
            vault: "grimoire".to_string(),
            token_env: token_env.to_string(),
            heartbeat_minutes: 15,
        }
    }

    #[test]
    fn forward_test_sends_a_heartbeat_and_a_test_notice() {
        let temporary = tempfile::tempdir().unwrap();
        let token_env = "VULCAN_TEST_FORWARD_TOKEN_OK";
        std::env::set_var(token_env, "vat_test");
        let (endpoint, collector) = collector(vec![200, 200]);
        let forward = forward_config(endpoint, token_env);
        let dry = forward_test(&forward, &DaemonConfig::default(), temporary.path(), true).unwrap();
        assert!(dry.dry_run && dry.heartbeat_status.is_none());
        let report =
            forward_test(&forward, &DaemonConfig::default(), temporary.path(), false).unwrap();
        assert!(report.ok, "{report:?}");
        let requests = collector.join().unwrap();
        assert!(
            requests[0].starts_with("POST /notify/grimoire "),
            "{}",
            requests[0]
        );
        assert!(requests[0].contains("\"type\":\"heartbeat\""));
        assert!(requests[0]
            .to_ascii_lowercase()
            .contains("authorization: bearer vat_test"));
        assert!(requests[1].contains("sync_forward_test"));
        assert!(requests[1]
            .to_ascii_lowercase()
            .contains("idempotency-key: vulcan-sync-notice-test-"));
    }

    #[test]
    fn forward_test_explains_a_refusal() {
        let temporary = tempfile::tempdir().unwrap();
        let token_env = "VULCAN_TEST_FORWARD_TOKEN_REFUSED";
        std::env::set_var(token_env, "vat_revoked");
        let (endpoint, collector) = collector(vec![429, 401]);
        let report = forward_test(
            &forward_config(endpoint, token_env),
            &DaemonConfig::default(),
            temporary.path(),
            false,
        )
        .unwrap();
        collector.join().unwrap();
        assert!(!report.ok);
        assert_eq!(report.heartbeat_status, Some(429));
        assert!(report.hint.unwrap().contains("revoked"));
        let missing = forward_test(
            &forward_config(
                "http://127.0.0.1:9".to_string(),
                "VULCAN_TEST_FORWARD_UNSET",
            ),
            &DaemonConfig::default(),
            temporary.path(),
            false,
        )
        .unwrap_err();
        assert!(missing.contains("daemon.env"), "{missing}");
    }

    #[test]
    fn doctor_reports_silent_devices_unknown_people_and_unset_tokens() {
        use crate::registry::{AddWikiRequest, WikiId, WikiRegistry};
        let temporary = tempfile::tempdir().unwrap();
        let vault = temporary.path().join("grimoire");
        std::fs::create_dir_all(&vault).unwrap();
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        registry
            .add(
                &AddWikiRequest {
                    source: None,
                    profile: None,
                    id: WikiId::parse("grimoire").unwrap(),
                    path: vault,
                    groups: vec![],
                    git_dir: None,
                    permissions_profile: None,
                    sync_backend: Some("none".to_string()),
                    platform_profile: None,
                },
                false,
            )
            .unwrap();
        let mut config = registry.load().unwrap();
        let registration = config.vaults[0].registration_id;
        let state_root = temporary.path().join("state");
        let store = crate::api_tokens::ApiTokenStore::at(&state_root);
        for (device, person) in [("mako", "eric"), ("normandy", "nobody")] {
            store
                .create_forward(
                    registration,
                    "grimoire",
                    None,
                    crate::api_tokens::ForwardTokenSettings {
                        device: device.to_string(),
                        person: person.to_string(),
                        may_alert: true,
                    },
                    false,
                    false,
                )
                .unwrap();
        }
        let notifications: vulcan_core::config::NotificationsConfig =
            toml::from_str("[people.eric]\n").unwrap();
        let codes = |config: &DaemonConfig, now: i64| {
            forward_doctor_issues(
                config,
                Some(temporary.path()),
                &state_root,
                Some("grimoire"),
                &notifications,
                now,
            )
            .into_iter()
            .filter_map(|issue| issue.code)
            .collect::<Vec<_>>()
        };
        let now = vulcan_core::current_utc_timestamp_ms();
        assert_eq!(codes(&config, now), ["forward-unknown-person"]);
        let later = now + 3 * 24 * 60 * 60 * 1_000;
        assert_eq!(
            codes(&config, later),
            [
                "forward-device-silent",
                "forward-unknown-person",
                "forward-device-silent"
            ]
        );
        config.notifications.forward = Some(forward_config(
            "https://collector.example.test".to_string(),
            "VULCAN_TEST_FORWARD_DOCTOR_UNSET",
        ));
        assert!(codes(&config, now).contains(&"forward-token-unset".to_string()));
        std::fs::write(
            temporary.path().join("daemon.env"),
            "VULCAN_TEST_FORWARD_DOCTOR_UNSET=vat_x\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                temporary.path().join("daemon.env"),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
        }
        assert!(!codes(&config, now).contains(&"forward-token-unset".to_string()));
    }

    #[test]
    fn forward_test_sends_no_heartbeat_when_heartbeats_are_off() {
        let temporary = tempfile::tempdir().unwrap();
        let token_env = "VULCAN_TEST_FORWARD_TOKEN_OFF";
        std::env::set_var(token_env, "vat_test");
        let (endpoint, collector) = collector(vec![200]);
        let mut forward = forward_config(endpoint, token_env);
        forward.heartbeat_minutes = 0;
        let report =
            forward_test(&forward, &DaemonConfig::default(), temporary.path(), false).unwrap();
        assert!(report.ok, "{report:?}");
        assert!(report.heartbeat.is_none() && report.heartbeat_status.is_none());
        let requests = collector.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].contains("sync_forward_test"));
    }

    #[test]
    fn an_unreadable_sync_state_sends_no_heartbeat() {
        let temporary = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temporary.path().join("daemon")).unwrap();
        std::fs::write(temporary.path().join("daemon/problems.json"), "{not json").unwrap();
        assert!(local_checkouts(&DaemonConfig::default(), temporary.path()).is_err());
        let token_env = "VULCAN_TEST_FORWARD_TOKEN_UNREADABLE";
        std::env::set_var(token_env, "vat_test");
        // Nothing listens there: a request would be a transport error.
        let forward = forward_config("http://127.0.0.1:9".to_string(), token_env);
        let client = reqwest::blocking::Client::new();
        assert!(matches!(
            send_heartbeat(
                &forward,
                &client,
                &DaemonConfig::default(),
                temporary.path()
            ),
            HeartbeatSend::Skipped(_)
        ));
        let report = devices_report(&DaemonConfig::default(), temporary.path(), "0.7.2").unwrap();
        assert!(report.this_device.checkouts_error.is_some());
    }

    #[test]
    fn a_heartbeat_that_reached_nobody_is_retried_at_the_next_wake() {
        let temporary = tempfile::tempdir().unwrap();
        let token_env = "VULCAN_TEST_FORWARD_TOKEN_RETRY";
        std::env::set_var(token_env, "vat_test");
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let registry = crate::registry::WikiRegistry::at(temporary.path().join("daemon.toml"));
        // Refused connection: not marked sent, so due again at once.
        let mut heartbeats = (
            forward_config("http://127.0.0.1:9".to_string(), token_env),
            HeartbeatTimer::new(15),
        );
        crate::alert_delivery::send_due_heartbeat_for_tests(
            &mut heartbeats,
            &client,
            &registry,
            temporary.path(),
        );
        assert!(heartbeats.1.due(Instant::now(), SystemTime::now()));
        // The first attempt in a row that reached nobody was logged; the
        // next are not, until one gets through.
        assert!(!heartbeats.1.unreachable());
        heartbeats.1.sent(Instant::now());
        assert!(heartbeats.1.unreachable());
        // A refusal by the collector is done: the next one is an interval
        // later.
        let (endpoint, collector) = collector(vec![401]);
        let mut heartbeats = (forward_config(endpoint, token_env), HeartbeatTimer::new(15));
        crate::alert_delivery::send_due_heartbeat_for_tests(
            &mut heartbeats,
            &client,
            &registry,
            temporary.path(),
        );
        collector.join().unwrap();
        assert!(!heartbeats.1.due(Instant::now(), SystemTime::now()));
    }
}
