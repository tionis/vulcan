//! Central sync notifications, the device side
//! (`docs/design/central-sync-notifications.md`): what this device's
//! checkouts look like to a collector, for its heartbeats and for
//! `vulcan notify devices`.

use crate::problems::{Problem, ProblemClass};
use crate::registry::DaemonConfig;
use crate::supervisor::SupervisedSyncJob;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::Path;
use vulcan_app::notify::devices::{
    load_devices, load_stale, CheckoutState, HeartbeatCheckout, MAX_HEARTBEAT_CHECKOUTS,
};
use vulcan_app::notify::outbox::Outbox;
use vulcan_sync::SyncJobState;

/// Every checkout this device's daemon syncs, with its derived state
/// (design §6.1), from the registry, the retained jobs and the open
/// problems under `state_root`. Reads files only, so it works without a
/// running daemon.
#[must_use]
pub fn local_checkouts(config: &DaemonConfig, state_root: &Path) -> Vec<HeartbeatCheckout> {
    let problems = crate::problems::stored_problems(state_root).unwrap_or_default();
    let jobs = crate::supervisor::SyncSupervisor::inspect_at(state_root.join("daemon/jobs.json"))
        .and_then(|supervisor| supervisor.list())
        .unwrap_or_default();
    let mut by_wiki: BTreeMap<&str, Vec<&SupervisedSyncJob>> = BTreeMap::new();
    for job in &jobs {
        if let Some(wiki) = job.job.wiki_id.as_deref() {
            by_wiki.entry(wiki).or_default().push(job);
        }
    }
    config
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
        .collect()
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
    let this_device = ThisDevice {
        device: vulcan_app::hub::local_device_name(),
        daemon_version: daemon_version.to_string(),
        checkouts: local_checkouts(config, state_root),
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
    let mut open_problems = problems
        .iter()
        .filter_map(|problem| problem.notified.as_deref())
        .filter_map(|notice| {
            notice
                .rsplit_once(':')
                .map(|(problem, _)| problem.to_string())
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
        assert_eq!(failing.open_problems, ["01PROB"]);
        let needs = problem(ProblemClass::NeedsYou, Some("01NEED:opened"));
        assert_eq!(
            checkout("grimoire", false, &[&needs, &told], &[&failed]).state,
            CheckoutState::NeedsYou
        );
    }

    #[test]
    fn group_members_report_the_groups_key_once() {
        let first = problem(ProblemClass::Persisting, Some("01GROUP:opened"));
        let second = Problem {
            cause: "failure:repository".to_string(),
            ..first.clone()
        };
        let checkout = checkout("grimoire", false, &[&first, &second], &[]);
        assert_eq!(checkout.open_problems, ["01GROUP"]);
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
}
