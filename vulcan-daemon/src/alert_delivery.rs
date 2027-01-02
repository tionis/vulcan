//! Durable, best-effort delivery of daemon attention events.

use crate::alerts::{deliver_desktop, SyncAlert};
use crate::problems::{NoticeKind, PendingNotice, ProblemTracker, SEEDED_SUFFIX};
use crate::registry::{
    DaemonCommandNotificationConfig, DaemonConfig, DaemonNotificationConfig,
    DaemonTelegramBotConfig, DaemonWebhookFormat, DaemonWebhookNotificationConfig,
    NetworkNotificationMode, NotificationEvent, WikiId, WikiRegistry,
};
use crate::shutdown::ShutdownSignal;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::fs;
use std::io::Write;

/// The event JSON webhooks and command adapters receive: the alert plus the
/// readable title and body that desktop and ntfy alerts show, so a receiver
/// can forward it without knowing every reason code.
#[derive(Serialize)]
struct RemoteAlertPayload<'a> {
    #[serde(flatten)]
    alert: &'a SyncAlert,
    title: String,
    body: String,
}

impl<'a> RemoteAlertPayload<'a> {
    fn new(alert: &'a SyncAlert) -> Self {
        Self {
            alert,
            title: alert.desktop_title(),
            body: alert.desktop_body(),
        }
    }
}

/// A live integration route run that finished, as webhooks and command
/// adapters subscribed to route events receive it. It carries the route's
/// history record (counts and an already sanitized message), never remote
/// content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteRunEvent {
    pub version: u32,
    /// `integration_route_completed` or `integration_route_failed`.
    pub event: String,
    pub wiki_id: String,
    pub route: String,
    pub operation_id: String,
    /// `completed`, `failed`, or `interrupted`.
    pub outcome: String,
    /// What started the run: `cli`, `timer`, `schedule`, `rest`, or `webhook`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    pub started_unix_seconds: u64,
    pub completed_unix_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counts: Option<vulcan_app::integrations::RouteRunCounts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl RouteRunEvent {
    /// The event for a finished live run, or `None` for dry runs and runs
    /// still going.
    #[must_use]
    pub fn from_record(
        wiki_id: &str,
        route: &str,
        record: &vulcan_app::integrations::RouteRunRecord,
    ) -> Option<Self> {
        let completed = record.completed_unix_seconds?;
        if record.dry_run || record.outcome == "running" {
            return None;
        }
        let kind = if record.outcome == "completed" {
            NotificationEvent::IntegrationRouteCompleted
        } else {
            NotificationEvent::IntegrationRouteFailed
        };
        Some(Self {
            version: 1,
            event: kind.as_str().to_string(),
            wiki_id: wiki_id.to_string(),
            route: route.to_string(),
            operation_id: record.operation_id.clone(),
            outcome: record.outcome.clone(),
            origin: record.origin.clone(),
            started_unix_seconds: record.started_unix_seconds,
            completed_unix_seconds: completed,
            counts: record.counts,
            message: record.message.clone(),
        })
    }

    fn kind(&self) -> NotificationEvent {
        if self.event == NotificationEvent::IntegrationRouteCompleted.as_str() {
            NotificationEvent::IntegrationRouteCompleted
        } else {
            NotificationEvent::IntegrationRouteFailed
        }
    }

    fn title(&self) -> String {
        if self.kind() == NotificationEvent::IntegrationRouteCompleted {
            format!("Vulcan route {} completed", self.route)
        } else {
            format!("Vulcan route {} failed", self.route)
        }
    }

    pub(crate) fn body(&self) -> String {
        let via = self
            .origin
            .as_deref()
            .map_or_else(String::new, |origin| format!(" (started by {origin})"));
        let counts = self.counts.map_or_else(String::new, |counts| {
            format!(
                ": {} pulled, {} published, {} conflicts",
                counts.pull_changes, counts.publish_changes, counts.conflicts
            )
        });
        let mut body = format!(
            "Route `{}` in wiki `{}` {}{via}{counts}.",
            self.route, self.wiki_id, self.outcome
        );
        if let Some(message) = &self.message {
            body.push(' ');
            body.push_str(message);
        }
        if self.kind() == NotificationEvent::IntegrationRouteFailed {
            body.push_str(" Run `vulcan integration status ");
            body.push_str(&self.route);
            body.push_str("` for details.");
        }
        body
    }
}

#[derive(Serialize)]
struct RemoteRoutePayload<'a> {
    #[serde(flatten)]
    event: &'a RouteRunEvent,
    title: String,
    body: String,
}

/// One event the ledger delivers. The variant names are the record fields
/// that hold them, so version 1 ledgers (sync alerts only, under `alert`)
/// still load.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum DeliveryEvent {
    #[serde(rename = "alert")]
    Sync(SyncAlert),
    #[serde(rename = "route")]
    Route(RouteRunEvent),
}

impl DeliveryEvent {
    /// The ledger key: the notice id (or, in records older daemons kept,
    /// the sync job), or the route run's operation.
    fn key(&self) -> String {
        match self {
            Self::Sync(alert) => alert
                .notice
                .notice_id
                .clone()
                .unwrap_or_else(|| alert.job_id.clone()),
            Self::Route(event) => format!("route-{}", event.operation_id),
        }
    }

    fn notice_id(&self) -> Option<String> {
        match self {
            Self::Sync(alert) => alert.notice.notice_id.clone(),
            Self::Route(_) => None,
        }
    }

    /// The latest job of a sync notice, or the key of a route run.
    fn job_id(&self) -> String {
        match self {
            Self::Sync(alert) => alert.job_id.clone(),
            Self::Route(_) => self.key(),
        }
    }

    fn wiki_id(&self) -> &str {
        match self {
            Self::Sync(alert) => &alert.wiki_id,
            Self::Route(event) => &event.wiki_id,
        }
    }

    /// Every wiki the event names; a combined network notice names several.
    fn wikis(&self) -> Vec<&str> {
        match self {
            Self::Sync(alert) => alert.wikis(),
            Self::Route(event) => vec![event.wiki_id.as_str()],
        }
    }

    fn name(&self) -> &str {
        match self {
            Self::Sync(alert) => &alert.event,
            Self::Route(event) => &event.event,
        }
    }

    fn title(&self) -> String {
        match self {
            Self::Sync(alert) => alert.desktop_title(),
            Self::Route(event) => event.title(),
        }
    }

    fn body(&self) -> String {
        match self {
            Self::Sync(alert) => alert.desktop_body(),
            Self::Route(event) => event.body(),
        }
    }

    fn urgent(&self) -> bool {
        match self {
            Self::Sync(alert) => alert.severity == crate::alerts::AlertSeverity::Error,
            Self::Route(event) => event.kind() == NotificationEvent::IntegrationRouteFailed,
        }
    }

    fn payload(&self) -> Result<Vec<u8>, serde_json::Error> {
        match self {
            Self::Sync(alert) => serde_json::to_vec(&RemoteAlertPayload::new(alert)),
            Self::Route(event) => serde_json::to_vec(&RemoteRoutePayload {
                event,
                title: event.title(),
                body: event.body(),
            }),
        }
    }
}
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vulcan_core::{
    resolve_device_permission_profile, PermissionGuard, ProfilePermissionGuard, VaultPaths,
};

/// Version 2 adds route-run events and per-wiki route cursors; version 1
/// ledgers still load.
const LEDGER_VERSION: u32 = 2;
const LEDGER_FILE: &str = "alert-delivery.json";
/// Sync notices, keyed by notice id. Route events and the sync records
/// older daemons wrote stay in [`LEDGER_FILE`], which an older binary
/// after a rollback still reads.
const NOTICES_FILE: &str = "notices.json";
const MAX_LEDGER_BYTES: u64 = 1024 * 1024;
const MAX_RECORDS: usize = 512;
const MAX_TARGETS_PER_RECORD: usize = 17;
/// How many wikis one grouped notice may name as settled.
const MAX_SETTLED_WIKIS: usize = 512;
const RETRY_BASE_MS: u64 = 30_000;
const RETRY_MAX_MS: u64 = 3_600_000;
/// How long a target keeps being retried before the ledger gives up on it.
const ABANDON_AFTER_MS: u64 = 7 * 24 * 3_600_000;
/// The longest `Retry-After` honoured; a later one waits this long.
const MAX_RETRY_AFTER_MS: u64 = RETRY_MAX_MS;
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(10);
const WORKER_POLL: Duration = Duration::from_secs(30);
/// How often best-effort desktop delivery, which holds no queue end that
/// disconnects at shutdown, checks the stop signal.
const STOP_POLL: Duration = Duration::from_millis(250);

#[derive(Debug)]
pub enum AlertDeliveryError {
    InvalidState(String),
    Io(std::io::Error),
    Json(serde_json::Error),
}

impl Display for AlertDeliveryError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidState(detail) => formatter.write_str(detail),
            Self::Io(error) => Display::fmt(error, formatter),
            Self::Json(error) => Display::fmt(error, formatter),
        }
    }
}

impl Error for AlertDeliveryError {}

impl From<std::io::Error> for AlertDeliveryError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for AlertDeliveryError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

/// The problems the sync executors and the delivery worker share.
pub type SharedProblems = Arc<Mutex<ProblemTracker>>;

#[derive(Debug, Clone)]
pub struct AlertDeliverySender {
    sender: mpsc::SyncSender<SyncAlert>,
    /// The notices ledger; `None` for best-effort desktop delivery.
    ledger: Option<Arc<Mutex<DeliveryLedger>>>,
    sink_ids: Vec<String>,
}

impl AlertDeliverySender {
    /// Records one notice for the sync sinks (a fixed notice only for the
    /// sinks that received the opening) before waking delivery. `Ok(true)`
    /// once it is recorded, which is when its problem may count as
    /// notified.
    pub fn record_notice(&self, notice: &PendingNotice) -> Result<bool, AlertDeliveryError> {
        record_notice_in(
            self.ledger.as_ref(),
            &self.sink_ids,
            Some(&self.sender),
            notice,
        )
    }
}

/// Logs `notices` and records each for delivery, marking a problem notified
/// only once its notice is in the ledger (ledger first, then
/// `problems.json`).
pub fn record_notices(
    tracker: &mut ProblemTracker,
    notices: Vec<PendingNotice>,
    sender: Option<&AlertDeliverySender>,
    now_ms: u64,
) {
    for notice in notices {
        eprintln!("{}", notice.alert.log_line());
        let Some(sender) = sender else {
            continue;
        };
        // Recorded, or no sink wants it (none takes sync events, or none
        // received the opening a fixed notice follows): either way it is
        // given, and not logged again.
        match sender.record_notice(&notice) {
            Ok(_) => tracker.commit(&notice, now_ms),
            Err(error) => eprintln!(
                "level=warning event=notification_delivery_failed sink=dispatcher reason=enqueue_error; {error}"
            ),
        }
    }
    protect_openings(sender.and_then(|sender| sender.ledger.as_ref()), tracker);
}

fn protect_openings(ledger: Option<&Arc<Mutex<DeliveryLedger>>>, tracker: &ProblemTracker) {
    if let Some(Ok(mut ledger)) = ledger.map(|ledger| ledger.lock()) {
        ledger.protected = tracker.protected_ids();
    }
}

fn record_notice_in(
    ledger: Option<&Arc<Mutex<DeliveryLedger>>>,
    sink_ids: &[String],
    queue: Option<&mpsc::SyncSender<SyncAlert>>,
    notice: &PendingNotice,
) -> Result<bool, AlertDeliveryError> {
    if sink_ids.is_empty() {
        return Ok(false);
    }
    let recorded = match ledger {
        Some(ledger) => ledger
            .lock()
            .map_err(|_| {
                AlertDeliveryError::InvalidState(
                    "alert delivery ledger lock is poisoned".to_string(),
                )
            })?
            .record_notice(notice, sink_ids)?,
        None => true,
    };
    if !recorded {
        return Ok(false);
    }
    if let Some(queue) = queue {
        if let Err(error) = queue.try_send(notice.alert.clone()) {
            // The ledger worker polls anyway; only best-effort desktop
            // delivery depends on the queue.
            if ledger.is_none() {
                let reason = match error {
                    mpsc::TrySendError::Full(_) => "alert delivery queue is full",
                    mpsc::TrySendError::Disconnected(_) => "alert delivery worker is unavailable",
                };
                return Err(AlertDeliveryError::InvalidState(reason.to_string()));
            }
        }
    }
    Ok(true)
}

#[derive(Debug)]
pub struct AlertDeliveryWorker {
    handle: thread::JoinHandle<()>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AlertDeliveryStatus {
    pub version: u32,
    pub desktop: bool,
    pub network_mode: NetworkNotificationMode,
    pub network_failure_count: u32,
    pub network_failure_minutes: u32,
    /// How long a self-healing sync problem lasts before it notifies.
    pub transient_minutes: u32,
    /// Whether notified problems still open are reminded daily.
    pub reminders: bool,
    pub configured_sinks: Vec<AlertSinkStatus>,
    pub retained_events: usize,
    pub pending_deliveries: Vec<PendingAlertDelivery>,
    /// Deliveries given up after a configuration error or a week of
    /// retries; `next_attempt_unix_ms` is when the last retry would have
    /// been.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub abandoned_deliveries: Vec<PendingAlertDelivery>,
    /// The newest retained events, newest first, with each sink's outcome.
    pub recent_events: Vec<RecentAlertEvent>,
}

/// How many retained events `daemon alert-status` lists.
pub const RECENT_ALERT_EVENTS: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecentAlertEvent {
    pub key: String,
    /// For a sync notice: its id, and the latest job's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    pub wiki_id: String,
    pub event: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorded_unix_ms: Option<u64>,
    pub title: String,
    pub body: String,
    pub targets: Vec<RecentAlertTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecentAlertTarget {
    pub sink: String,
    pub delivered: bool,
    /// Given up: never retried.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub abandoned: bool,
    pub attempts: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AlertSinkStatus {
    pub name: String,
    pub kind: &'static str,
    pub events: Vec<NotificationEvent>,
    /// Whether deliveries carry a `Vulcan-Signature` header.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub signed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PendingAlertDelivery {
    /// The notice id of a sync notice; absent for route events and records
    /// older daemons kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice_id: Option<String>,
    /// The latest job of a sync notice, or the route run's ledger key.
    pub job_id: String,
    pub wiki_id: String,
    pub event: String,
    pub sink: String,
    pub attempts: u32,
    pub next_attempt_unix_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<String>,
}

pub fn alert_delivery_status(
    config: &DaemonNotificationConfig,
    telegram: Option<&DaemonTelegramBotConfig>,
    state_root: &Path,
) -> Result<AlertDeliveryStatus, AlertDeliveryError> {
    let sinks = configured_sinks(config, telegram, state_root);
    let legacy = DeliveryLedger::load(state_root.join("daemon").join(LEDGER_FILE))?;
    let notices = DeliveryLedger::load_notices(state_root.join("daemon").join(NOTICES_FILE))?;
    let records = legacy
        .state
        .records
        .iter()
        .chain(&notices.state.records)
        .collect::<Vec<_>>();
    let undelivered = |abandoned: bool| {
        records
            .iter()
            .flat_map(|record| {
                record
                    .targets
                    .iter()
                    .filter(move |target| !target.delivered && target.abandoned == abandoned)
                    .map(move |target| PendingAlertDelivery {
                        notice_id: record.event.notice_id(),
                        job_id: record.event.job_id(),
                        wiki_id: record.event.wiki_id().to_string(),
                        event: record.event.name().to_string(),
                        sink: target.sink_id.clone(),
                        attempts: target.attempts,
                        next_attempt_unix_ms: target.next_attempt_unix_ms,
                        last_failure: target.last_failure.clone(),
                    })
            })
            .collect::<Vec<_>>()
    };
    let pending_deliveries = undelivered(false);
    let abandoned_deliveries = undelivered(true);
    let mut recent = records.clone();
    // Newest first; records older ledgers kept without a time sort last,
    // in file order.
    recent.reverse();
    recent.sort_by_key(|record| std::cmp::Reverse(record.recorded_unix_ms.unwrap_or_default()));
    Ok(AlertDeliveryStatus {
        version: LEDGER_VERSION,
        desktop: config.desktop,
        network_mode: config.network_mode,
        network_failure_count: config.network_failure_count,
        network_failure_minutes: config.network_failure_minutes,
        transient_minutes: config.transient_minutes,
        reminders: config.reminders,
        configured_sinks: sinks.iter().filter_map(DeliverySink::status).collect(),
        retained_events: records.len(),
        pending_deliveries,
        abandoned_deliveries,
        recent_events: recent
            .into_iter()
            .take(RECENT_ALERT_EVENTS)
            .map(|record| RecentAlertEvent {
                key: record.event.key(),
                notice_id: record.event.notice_id(),
                job_id: matches!(record.event, DeliveryEvent::Sync(_))
                    .then(|| record.event.job_id()),
                wiki_id: record.event.wiki_id().to_string(),
                event: record.event.name().to_string(),
                recorded_unix_ms: record.recorded_unix_ms,
                title: record.event.title(),
                body: record.event.body(),
                targets: record
                    .targets
                    .iter()
                    .map(|target| RecentAlertTarget {
                        sink: target.sink_id.clone(),
                        delivered: target.delivered,
                        abandoned: target.abandoned,
                        attempts: target.attempts,
                        last_failure: target.last_failure.clone(),
                    })
                    .collect(),
            })
            .collect(),
    })
}

impl AlertDeliveryWorker {
    pub fn join(self) -> thread::Result<()> {
        self.handle.join()
    }
}

/// Keeps new desktop alerts working when the durable ledger cannot be opened.
/// The startup error remains visible in logs and status so durable delivery can
/// be repaired; this fallback deliberately cannot acknowledge retained work.
#[must_use]
pub fn spawn_best_effort_desktop_delivery(
    tracker: SharedProblems,
    registry: WikiRegistry,
    stop: Arc<ShutdownSignal>,
) -> (AlertDeliverySender, AlertDeliveryWorker) {
    let (sender, receiver) = mpsc::sync_channel(32);
    let sink_ids = vec!["desktop".to_string()];
    let worker_sinks = sink_ids.clone();
    let handle = thread::spawn(move || {
        let mut last_tick = std::time::Instant::now();
        loop {
            let alert = match receiver.recv_timeout(STOP_POLL) {
                Ok(alert) => Some(alert),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            if stop.is_cancelled() {
                break;
            }
            if let Some(alert) = alert {
                if let Err(error) = deliver_desktop(&alert) {
                    log_delivery_failure("desktop", delivery_io_reason(&error), 1);
                }
            }
            if last_tick.elapsed() >= WORKER_POLL {
                last_tick = std::time::Instant::now();
                tick(&tracker, None, &worker_sinks, &registry);
            }
        }
    });
    (
        AlertDeliverySender {
            sender,
            ledger: None,
            sink_ids,
        },
        AlertDeliveryWorker { handle },
    )
}

/// Creates the delivery boundary. Openings recorded in `problems.json` in
/// the last ten minutes that the notices ledger lacks are recorded again
/// before the worker starts, closing the crash window between the ledger
/// write and `notified`.
pub fn spawn_alert_delivery(
    config: &DaemonNotificationConfig,
    telegram: Option<&DaemonTelegramBotConfig>,
    state_root: &Path,
    registry: WikiRegistry,
    tracker: SharedProblems,
    stop: Arc<ShutdownSignal>,
) -> Result<Option<(AlertDeliverySender, AlertDeliveryWorker)>, AlertDeliveryError> {
    let sinks = configured_sinks(config, telegram, state_root);
    if sinks.is_empty() {
        return Ok(None);
    }
    let all_sink_ids = sinks.iter().map(DeliverySink::id).collect::<Vec<_>>();
    let sink_ids = sink_ids_for(&sinks, NotificationEvent::Sync);
    let mut legacy = DeliveryLedger::load(state_root.join("daemon").join(LEDGER_FILE))?;
    legacy.retire_missing_sinks(&all_sink_ids)?;
    let mut notices = DeliveryLedger::load_notices(state_root.join("daemon").join(NOTICES_FILE))?;
    notices.retire_missing_sinks(&all_sink_ids)?;
    if config.network_mode == NetworkNotificationMode::Ignore {
        legacy.retire_ignored_network()?;
        notices.retire_ignored_network()?;
    }
    {
        let tracker = tracker.lock().map_err(|_| {
            AlertDeliveryError::InvalidState("sync problem state is poisoned".to_string())
        })?;
        reenqueue_unrecorded_openings(&tracker, &mut notices, &sink_ids)?;
    }
    let legacy = Some(Arc::new(Mutex::new(legacy)));
    let notices = Some(Arc::new(Mutex::new(notices)));
    let (sender, receiver) = mpsc::sync_channel(32);
    let worker_legacy = legacy.clone();
    let worker_notices = notices.clone();
    let due_sink_ids = sink_ids.clone();
    // Heartbeats ride on the delivery worker's wake-ups (every 30 seconds
    // at most) but bypass the ledger.
    let mut heartbeats = config
        .forward
        .clone()
        .filter(|forward| forward.heartbeat_minutes > 0)
        .map(|forward| {
            let timer = crate::forward::HeartbeatTimer::new(forward.heartbeat_minutes);
            (forward, timer)
        });
    let heartbeat_root = state_root.to_path_buf();
    let handle = thread::spawn(move || {
        let client = reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(DELIVERY_TIMEOUT)
            .timeout(DELIVERY_TIMEOUT)
            .build();
        collect_route_events(worker_legacy.as_ref(), &sinks, &registry);
        for ledger in [&worker_legacy, &worker_notices] {
            process_pending(
                ledger.as_ref(),
                &sinks,
                &registry,
                client.as_ref().ok(),
                &stop,
            );
        }
        send_due_heartbeat(
            heartbeats.as_mut(),
            client.as_ref().ok(),
            &registry,
            &heartbeat_root,
        );
        loop {
            if matches!(
                receiver.recv_timeout(WORKER_POLL),
                Err(mpsc::RecvTimeoutError::Disconnected)
            ) {
                break;
            }
            tick(&tracker, worker_notices.as_ref(), &due_sink_ids, &registry);
            collect_route_events(worker_legacy.as_ref(), &sinks, &registry);
            for ledger in [&worker_legacy, &worker_notices] {
                process_pending(
                    ledger.as_ref(),
                    &sinks,
                    &registry,
                    client.as_ref().ok(),
                    &stop,
                );
            }
            send_due_heartbeat(
                heartbeats.as_mut(),
                client.as_ref().ok(),
                &registry,
                &heartbeat_root,
            );
        }
    });
    Ok(Some((
        AlertDeliverySender {
            sender,
            ledger: notices,
            sink_ids,
        },
        AlertDeliveryWorker { handle },
    )))
}

/// Sends a heartbeat to the collector when one is due.
fn send_due_heartbeat(
    heartbeats: Option<&mut (
        crate::registry::DaemonForwardConfig,
        crate::forward::HeartbeatTimer,
    )>,
    client: Option<&reqwest::blocking::Client>,
    registry: &WikiRegistry,
    state_root: &Path,
) {
    let (Some((forward, timer)), Some(client)) = (heartbeats, client) else {
        return;
    };
    let mono = Instant::now();
    if !timer.due(mono, SystemTime::now()) {
        return;
    }
    let outcome = match registry.load() {
        Ok(config) => crate::forward::send_heartbeat(forward, client, &config, state_root),
        Err(error) => crate::forward::HeartbeatSend::Skipped(error.to_string()),
    };
    // A heartbeat that reached nobody (the network not yet up after a
    // resume) is tried again at the next wake; any other is done, and the
    // next is an interval later.
    if let crate::forward::HeartbeatSend::Transport(error) = outcome {
        if timer.unreachable() {
            eprintln!(
                "level=warning event=notify_heartbeat_failed reason=transport; {error}; trying at every wake until it gets through, logged once"
            );
        }
    } else {
        timer.sent(mono);
    }
}

/// [`send_due_heartbeat`] for the forward module's tests.
#[cfg(test)]
pub(crate) fn send_due_heartbeat_for_tests(
    heartbeats: &mut (
        crate::registry::DaemonForwardConfig,
        crate::forward::HeartbeatTimer,
    ),
    client: &reqwest::blocking::Client,
    registry: &WikiRegistry,
    state_root: &Path,
) {
    send_due_heartbeat(Some(heartbeats), Some(client), registry, state_root);
}

/// Records the notices whose time came without a job (network durations,
/// expired problems, the network group batch), after dropping the problems
/// of wikis no longer registered.
fn tick(
    tracker: &SharedProblems,
    ledger: Option<&Arc<Mutex<DeliveryLedger>>>,
    sink_ids: &[String],
    registry: &WikiRegistry,
) {
    let now = unix_time_ms().unwrap_or_default();
    let Ok(mut tracker) = tracker.lock() else {
        log_delivery_failure("dispatcher", "problems_lock_poisoned", 1);
        return;
    };
    if let Ok(config) = registry.load() {
        let registered = config
            .vaults
            .iter()
            .map(|registration| registration.id.to_string())
            .collect();
        tracker.prune(&registered);
        tracker.set_paused(
            config
                .vaults
                .iter()
                .filter(|registration| registration.sync_paused)
                .map(|registration| registration.id.to_string())
                .collect(),
        );
    }
    release_due(&mut tracker, ledger, sink_ids, now);
}

/// Records the notices `tracker` has due at `now`. One no sink takes is
/// logged once and counts as given.
fn release_due(
    tracker: &mut ProblemTracker,
    ledger: Option<&Arc<Mutex<DeliveryLedger>>>,
    sink_ids: &[String],
    now: u64,
) {
    for notice in tracker.due(now) {
        eprintln!("{}", notice.alert.log_line());
        let recorded = if ledger.is_some() {
            record_notice_in(ledger, sink_ids, None, &notice)
        } else {
            // Best-effort desktop delivery has no ledger to wait in.
            deliver_desktop(&notice.alert)
                .map(|()| true)
                .map_err(AlertDeliveryError::Io)
        };
        match recorded {
            Ok(true) => tracker.commit(&notice, now),
            // No sink takes it: logged once and counted as given. The desktop
            // fallback only ever answers `Ok(true)`.
            Ok(false) if ledger.is_some() => tracker.commit(&notice, now),
            Ok(false) => {}
            Err(_) => log_delivery_failure("dispatcher", "ledger_write", 1),
        }
    }
    protect_openings(ledger, tracker);
}

/// Records again the openings `problems.json` holds as notified in the last
/// ten minutes that the ledger lacks: a crash between the two writes.
fn reenqueue_unrecorded_openings(
    tracker: &ProblemTracker,
    ledger: &mut DeliveryLedger,
    sink_ids: &[String],
) -> Result<(), AlertDeliveryError> {
    let now = unix_time_ms()?;
    let recorded = ledger
        .state
        .records
        .iter()
        .map(|record| record.event.key())
        .collect::<BTreeSet<_>>();
    for notice in tracker.unrecorded_openings(now, |id| recorded.contains(id)) {
        ledger.record_notice(&notice, sink_ids)?;
    }
    ledger.protected = tracker.protected_ids();
    Ok(())
}

#[derive(Debug, Clone)]
enum DeliverySink {
    Desktop,
    Webhook(DaemonWebhookNotificationConfig),
    Command(DaemonCommandNotificationConfig),
    /// Chat bot users with `alerts = true`, resolved again at delivery so
    /// allowlist changes apply.
    Telegram(DaemonTelegramBotConfig),
    /// The notification pipeline's outbox under this state root
    /// (`docs/design/notifications.md`): sync notices and route results
    /// become records for the people who route them.
    Notify(PathBuf),
    /// `[notifications.forward]`: sync notices go to a collector's ingress
    /// (`docs/design/central-sync-notifications.md` §4), under the reserved
    /// id `forward`. Its destination is device configuration, not vault
    /// content, so no vault's permission profile gates it.
    Forward(DaemonWebhookNotificationConfig),
}

/// The Telegram bot configuration when some bot user receives alerts.
#[must_use]
pub fn telegram_alert_sink(config: &DaemonConfig) -> Option<&DaemonTelegramBotConfig> {
    config
        .bot
        .telegram
        .as_ref()
        .filter(|telegram| telegram.users.iter().any(|user| user.alerts))
}

impl DeliverySink {
    fn id(&self) -> String {
        match self {
            Self::Desktop => "desktop".to_string(),
            Self::Webhook(config) => format!("webhook:{}", config.name),
            Self::Command(config) => format!("command:{}", config.name),
            Self::Telegram(_) => "telegram".to_string(),
            Self::Notify(_) => "notify".to_string(),
            Self::Forward(_) => "forward".to_string(),
        }
    }

    /// What status shows of the sink, without endpoints or programs; the
    /// desktop is shown on its own.
    fn status(&self) -> Option<AlertSinkStatus> {
        match self {
            Self::Desktop => None,
            Self::Webhook(config) => Some(AlertSinkStatus {
                name: config.name.clone(),
                kind: match config.format {
                    DaemonWebhookFormat::Json => "webhook",
                    DaemonWebhookFormat::Ntfy => "ntfy",
                },
                events: config.events.clone(),
                signed: config.secret_env.is_some(),
            }),
            Self::Command(config) => Some(AlertSinkStatus {
                name: config.name.clone(),
                kind: "command",
                events: config.events.clone(),
                signed: false,
            }),
            Self::Telegram(_) => Some(AlertSinkStatus {
                name: "telegram".to_string(),
                kind: "telegram",
                events: vec![NotificationEvent::Sync],
                signed: false,
            }),
            Self::Forward(_) => Some(AlertSinkStatus {
                name: "forward".to_string(),
                kind: "forward",
                events: vec![NotificationEvent::Sync],
                signed: false,
            }),
            Self::Notify(_) => Some(AlertSinkStatus {
                name: "notify".to_string(),
                kind: "notify",
                events: vec![
                    NotificationEvent::Sync,
                    NotificationEvent::IntegrationRouteCompleted,
                    NotificationEvent::IntegrationRouteFailed,
                ],
                signed: false,
            }),
        }
    }

    fn name(&self) -> &str {
        match self {
            Self::Desktop => "desktop",
            Self::Webhook(config) => &config.name,
            Self::Command(config) => &config.name,
            Self::Telegram(_) => "telegram",
            Self::Notify(_) => "notify",
            Self::Forward(_) => "forward",
        }
    }

    /// Desktop and Telegram show sync alerts only; webhooks and commands
    /// receive the events they list; the outbox takes sync notices and
    /// route results, and its people's routes decide what is sent.
    fn accepts(&self, event: NotificationEvent) -> bool {
        match self {
            Self::Notify(_) => matches!(
                event,
                NotificationEvent::Sync
                    | NotificationEvent::IntegrationRouteCompleted
                    | NotificationEvent::IntegrationRouteFailed
            ),
            Self::Desktop | Self::Telegram(_) | Self::Forward(_) => {
                event == NotificationEvent::Sync
            }
            Self::Webhook(config) => config.events.contains(&event),
            Self::Command(config) => config.events.contains(&event),
        }
    }
}

fn sink_ids_for(sinks: &[DeliverySink], event: NotificationEvent) -> Vec<String> {
    sinks
        .iter()
        .filter(|sink| sink.accepts(event))
        .map(DeliverySink::id)
        .collect()
}

/// Records, for the sinks that want them, the live route runs every
/// registered wiki finished since its cursor, whatever started them (the
/// CLI, a timer, a daemon schedule, REST, or a webhook). A wiki seen for the
/// first time starts its cursor now instead of replaying old history.
fn collect_route_events(
    ledger: Option<&Arc<Mutex<DeliveryLedger>>>,
    sinks: &[DeliverySink],
    registry: &WikiRegistry,
) {
    let Some(ledger) = ledger else {
        return;
    };
    let completed = sink_ids_for(sinks, NotificationEvent::IntegrationRouteCompleted);
    let failed = sink_ids_for(sinks, NotificationEvent::IntegrationRouteFailed);
    if completed.is_empty() && failed.is_empty() {
        return;
    }
    let Ok(config) = registry.poll() else {
        return;
    };
    let now = unix_time_ms().unwrap_or_default() / 1000;
    for registration in &config.vaults {
        let paths = VaultPaths::new(&registration.path);
        let events = finished_route_runs(&paths, registration.id.as_str());
        let Ok(mut ledger) = ledger.lock() else {
            log_delivery_failure("ledger", "lock_poisoned", 1);
            return;
        };
        if let Err(error) =
            ledger.record_route_events(registration.id.as_str(), events, now, |event| {
                if event.kind() == NotificationEvent::IntegrationRouteCompleted {
                    &completed
                } else {
                    &failed
                }
            })
        {
            eprintln!(
                "level=warning event=notification_delivery_failed sink=ledger reason=route_events; {error}"
            );
        }
    }
}

/// The finished live runs in every configured route's history.
fn finished_route_runs(paths: &VaultPaths, wiki_id: &str) -> Vec<RouteRunEvent> {
    let loaded = vulcan_core::load_vault_config(paths);
    loaded
        .config
        .integrations
        .routes
        .keys()
        .filter_map(|route| {
            vulcan_app::integrations::load_route_runtime_state(paths, route)
                .ok()
                .flatten()
                .map(|state| (route, state))
        })
        .flat_map(|(route, state)| {
            state
                .history
                .iter()
                .filter_map(|record| RouteRunEvent::from_record(wiki_id, route, record))
                .collect::<Vec<_>>()
        })
        .collect()
}

fn configured_sinks(
    config: &DaemonNotificationConfig,
    telegram: Option<&DaemonTelegramBotConfig>,
    state_root: &Path,
) -> Vec<DeliverySink> {
    config
        .desktop
        .then_some(DeliverySink::Desktop)
        .into_iter()
        .chain(
            config
                .webhooks
                .iter()
                .cloned()
                .map(DeliverySink::Webhook)
                .chain(config.commands.iter().cloned().map(DeliverySink::Command)),
        )
        .chain(telegram.cloned().map(DeliverySink::Telegram))
        .chain(
            config
                .has_channel()
                .then(|| DeliverySink::Notify(state_root.to_path_buf())),
        )
        .chain(
            config
                .forward
                .as_ref()
                .map(|forward| DeliverySink::Forward(forward.webhook())),
        )
        .collect()
}

fn process_pending(
    ledger: Option<&Arc<Mutex<DeliveryLedger>>>,
    sinks: &[DeliverySink],
    registry: &WikiRegistry,
    client: Option<&reqwest::blocking::Client>,
    stop: &ShutdownSignal,
) {
    let Some(ledger) = ledger else {
        return;
    };
    let now = unix_time_ms().unwrap_or_default();
    let pending = if let Ok(ledger) = ledger.lock() {
        ledger.pending(now)
    } else {
        log_delivery_failure("ledger", "lock_poisoned", 1);
        return;
    };
    for (job_id, sink_id, event) in pending {
        if stop.is_cancelled() {
            return;
        }
        let Some(sink) = sinks.iter().find(|sink| sink.id() == sink_id) else {
            continue;
        };
        let result =
            // A combined notice goes out only where every wiki it names may
            // send it.
            event
                .wikis()
                .into_iter()
                .try_for_each(|wiki| authorize_sink(registry, wiki, sink))
                .map_err(DeliveryFailure::from)
                .and_then(|()| match (sink, &event) {
                (DeliverySink::Telegram(fallback), DeliveryEvent::Sync(alert)) => {
                    Ok(deliver_telegram(registry, fallback, alert)?)
                }
                (DeliverySink::Notify(state_root), DeliveryEvent::Sync(alert)) => {
                    Ok(crate::notify_worker::produce_sync(state_root, registry, alert)?)
                }
                (DeliverySink::Notify(state_root), DeliveryEvent::Route(event)) => {
                    Ok(crate::notify_worker::produce_route(state_root, registry, event)?)
                }
                _ => deliver_sink(sink, &event, client),
            });
        let update =
            ledger
                .lock()
                .map_err(|_| "lock_poisoned")
                .and_then(|mut ledger| match result {
                    Ok(()) => ledger
                        .mark_delivered(&job_id, &sink_id)
                        .map_err(|_| "ledger_write"),
                    Err(failure) => {
                        let (attempts, abandoned) = ledger
                            .mark_failed(&job_id, &sink_id, now, failure)
                            .map_err(|_| "ledger_write")?;
                        if abandoned {
                            log_delivery_abandoned(sink.name(), failure.reason, attempts);
                        } else if attempts == 1 || attempts.is_power_of_two() {
                            log_delivery_failure(sink.name(), failure.reason, attempts);
                        }
                        Ok(())
                    }
                });
        if let Err(reason) = update {
            log_delivery_failure("ledger", reason, 1);
        }
    }
}

fn authorize_sink(
    registry: &WikiRegistry,
    wiki_id: &str,
    sink: &DeliverySink,
) -> Result<(), &'static str> {
    // The forward sink's destination is the device's own configuration: no
    // vault profile, not even an unreadable one, may silence the device's
    // health reports.
    if matches!(sink, DeliverySink::Forward(_)) {
        return Ok(());
    }
    let config = registry.load().map_err(|_| "registry_unavailable")?;
    let registration = config
        .vaults
        .iter()
        .find(|registration| registration.id.as_str() == wiki_id)
        .ok_or("registration_unavailable")?;
    let paths = VaultPaths::new(&registration.path);
    let selection =
        resolve_device_permission_profile(&paths, registration.permissions_profile.as_deref())
            .map_err(|_| "permission_profile_invalid")?;
    let guard = ProfilePermissionGuard::new(&paths, selection);
    match sink {
        // Recipients are filtered by vault at delivery, like the bot's own
        // replies, which no network permission gates either.
        DeliverySink::Desktop
        | DeliverySink::Telegram(_)
        | DeliverySink::Notify(_)
        | DeliverySink::Forward(_) => Ok(()),
        DeliverySink::Webhook(config) => guard
            .check_network(&config.url)
            .map_err(|_| "network_permission_denied"),
        DeliverySink::Command(_) => guard
            .check_execute()
            .map_err(|_| "execute_permission_denied"),
    }
}

fn deliver_sink(
    sink: &DeliverySink,
    event: &DeliveryEvent,
    client: Option<&reqwest::blocking::Client>,
) -> Result<(), DeliveryFailure> {
    match (sink, event) {
        (DeliverySink::Desktop, DeliveryEvent::Sync(alert)) => {
            Ok(deliver_desktop(alert).map_err(|error| delivery_io_reason(&error))?)
        }
        (DeliverySink::Webhook(config), _)
        | (DeliverySink::Forward(config), DeliveryEvent::Sync(_)) => {
            deliver_webhook(config, event, client.ok_or("http_client_unavailable")?)
        }
        (DeliverySink::Command(config), _) => Ok(deliver_command(config, event)?),
        (DeliverySink::Telegram(_), DeliveryEvent::Sync(_)) => {
            Err("telegram_requires_registry".into())
        }
        (DeliverySink::Notify(_), _) => Err("notify_requires_registry".into()),
        (
            DeliverySink::Desktop | DeliverySink::Telegram(_) | DeliverySink::Forward(_),
            DeliveryEvent::Route(_),
        ) => Err("unsupported_event".into()),
    }
}

/// Send `alert` to every bot user with `alerts = true` who may use its wiki,
/// using the current allowlist.
pub(crate) fn deliver_telegram(
    registry: &WikiRegistry,
    fallback: &DaemonTelegramBotConfig,
    alert: &SyncAlert,
) -> Result<(), &'static str> {
    let current = registry
        .load()
        .map_err(|_| "registry_unavailable")?
        .bot
        .telegram;
    let telegram = current.as_ref().unwrap_or(fallback);
    // Each user hears only of the wikis they may use.
    let recipients = telegram
        .users
        .iter()
        .filter(|user| user.alerts)
        .filter_map(|user| {
            let visible = alert
                .wikis()
                .into_iter()
                .filter(|wiki| user.vaults.iter().any(|allowed| allowed.as_str() == *wiki))
                .collect::<Vec<_>>();
            alert
                .narrowed(&visible)
                .map(|narrowed| (user.telegram_id, narrowed))
        })
        .collect::<Vec<_>>();
    if recipients.is_empty() || current.is_none() {
        return Ok(());
    }
    let token =
        crate::telegram_bot::telegram_bot_token(telegram).ok_or("credential_unavailable")?;
    let client = crate::telegram_api::TelegramClient::new(telegram.api_base.as_deref(), token)
        .map_err(|_| "http_client_unavailable")?;
    let icon = if alert.severity == crate::alerts::AlertSeverity::Info {
        "✅"
    } else {
        "⚠️"
    };
    for (chat_id, alert) in recipients {
        let text = format!("{icon} {}\n{}", alert.desktop_title(), alert.desktop_body());
        match client.send_message(chat_id, &text, &[]) {
            // A user who blocked the bot must not hold back everyone else.
            Ok(_) | Err(crate::telegram_api::TelegramError::Api { code: 403, .. }) => {}
            Err(crate::telegram_api::TelegramError::Unauthorized) => {
                return Err("credential_rejected")
            }
            Err(_) => return Err("transport_error"),
        }
    }
    Ok(())
}

fn deliver_webhook(
    config: &DaemonWebhookNotificationConfig,
    event: &DeliveryEvent,
    client: &reqwest::blocking::Client,
) -> Result<(), DeliveryFailure> {
    let idempotency = match event {
        DeliveryEvent::Sync(alert) => alert.notice.notice_id.as_ref().map_or_else(
            || format!("vulcan-sync-alert-{}", alert.job_id),
            |id| format!("vulcan-sync-notice-{id}"),
        ),
        DeliveryEvent::Route(route) => format!("vulcan-route-run-{}", route.operation_id),
    };
    let mut request = client
        .post(&config.url)
        .header("User-Agent", "vulcan-daemon/1")
        .header("Idempotency-Key", idempotency);
    if let Some(name) = &config.token_env {
        let token = std::env::var(name).map_err(|_| "credential_unavailable")?;
        request = request.bearer_auth(token);
    }
    let body = match config.format {
        DaemonWebhookFormat::Json => {
            request = request.header("Content-Type", "application/json");
            event.payload().map_err(|_| "serialization_error")?
        }
        DaemonWebhookFormat::Ntfy => {
            let tags = match event {
                DeliveryEvent::Route(route)
                    if route.kind() == NotificationEvent::IntegrationRouteCompleted =>
                {
                    "white_check_mark,vulcan"
                }
                DeliveryEvent::Sync(alert)
                    if alert.severity == crate::alerts::AlertSeverity::Info =>
                {
                    "white_check_mark,vulcan"
                }
                _ => "warning,vulcan",
            };
            request = request
                .header("Title", event.title())
                // ntfy sequence ids allow letters, digits, `-` and `_`.
                .header(
                    "X-Sequence-ID",
                    format!("vulcan-{}", event.key().replace(':', "_")),
                )
                .header("Priority", if event.urgent() { "high" } else { "default" })
                .header("Tags", tags);
            event.body().into_bytes()
        }
    };
    if let Some(name) = &config.secret_env {
        let secret = std::env::var(name).map_err(|_| "credential_unavailable")?;
        let now = unix_time_ms().map_err(|_| "clock_error")?;
        request = request.header(
            "Vulcan-Signature",
            crate::rest_integrations::sign_webhook(secret.as_bytes(), &body, now),
        );
    }
    request = request.body(body);
    let response = request.send().map_err(|_| "transport_error")?;
    if response.status().is_success() {
        Ok(())
    } else {
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok());
        Err(http_failure(response.status().as_u16(), retry_after))
    }
}

fn deliver_command(
    config: &DaemonCommandNotificationConfig,
    event: &DeliveryEvent,
) -> Result<(), &'static str> {
    let payload = event.payload().map_err(|_| "serialization_error")?;
    let mut child = Command::new(&config.program)
        .args(&config.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "command_spawn")?;
    child
        .stdin
        .take()
        .ok_or("command_stdin")?
        .write_all(&payload)
        .map_err(|_| "command_stdin")?;
    wait_for_child(&mut child).map_err(|error| delivery_io_reason(&error))
}

fn wait_for_child(child: &mut std::process::Child) -> std::io::Result<()> {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(std::io::Error::other("notification adapter failed"))
            };
        }
        if started.elapsed() >= DELIVERY_TIMEOUT {
            child.kill()?;
            let _ = child.wait();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "notification adapter timed out",
            ));
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn delivery_io_reason(error: &std::io::Error) -> &'static str {
    match error.kind() {
        std::io::ErrorKind::NotFound => "helper_not_found",
        std::io::ErrorKind::PermissionDenied => "helper_permission_denied",
        std::io::ErrorKind::TimedOut => "helper_timeout",
        _ => "helper_error",
    }
}

fn log_delivery_failure(sink: &str, reason: &str, attempts: u32) {
    eprintln!(
        "level=warning event=notification_delivery_failed sink={sink} reason={reason} attempts={attempts}"
    );
}

fn log_delivery_abandoned(sink: &str, reason: &str, attempts: u32) {
    eprintln!(
        "level=warning event=notification_delivery_abandoned sink={sink} reason={reason} attempts={attempts}; it is no longer retried"
    );
}

/// What to do after a failed delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RetryPolicy {
    /// Retry with the ledger's backoff.
    Backoff,
    /// Retry no sooner than this many milliseconds from now (a
    /// `Retry-After`), and never sooner than the backoff.
    After(u64),
    /// A configuration error: retrying cannot help, so the target is
    /// abandoned at once.
    Never,
}

/// A failed delivery: a reason code for logs and status, and whether to
/// retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DeliveryFailure {
    reason: &'static str,
    retry: RetryPolicy,
}

impl From<&'static str> for DeliveryFailure {
    fn from(reason: &'static str) -> Self {
        Self {
            reason,
            retry: RetryPolicy::Backoff,
        }
    }
}

/// The failure for a non-2xx webhook response. 5xx, 408 (timeout), 425
/// (too early) and 429 (honouring `Retry-After`) are retried with the
/// backoff. Every other 4xx is a configuration error (a bad token, an
/// unknown person, a mistyped URL) and abandons the target at once, so it
/// shows in `alert-status` right away. 1xx and unfollowed 3xx keep the
/// backoff until the week's limit abandons them.
fn http_failure(status: u16, retry_after: Option<&str>) -> DeliveryFailure {
    let retry = match status {
        429 => retry_after
            .and_then(parse_retry_after_ms)
            .map_or(RetryPolicy::Backoff, RetryPolicy::After),
        408 | 425 => RetryPolicy::Backoff,
        400..=499 => RetryPolicy::Never,
        _ => RetryPolicy::Backoff,
    };
    let reason = match status {
        400 => "http_bad_request",
        401 => "http_unauthorized",
        403 => "http_forbidden",
        404 => "http_not_found",
        408 => "http_timeout",
        409 => "http_conflict",
        425 => "http_too_early",
        429 => "http_rate_limited",
        402..=499 => "http_client_error",
        500..=599 => "http_server_error",
        _ => "http_status",
    };
    DeliveryFailure { reason, retry }
}

/// A `Retry-After` value in milliseconds from now: delay seconds or an HTTP
/// date, capped at [`MAX_RETRY_AFTER_MS`].
fn parse_retry_after_ms(value: &str) -> Option<u64> {
    let value = value.trim();
    let delay_ms = if let Ok(seconds) = value.parse::<u64>() {
        seconds.saturating_mul(1000)
    } else {
        // An HTTP date is an RFC 2822 date in GMT.
        let at = jiff::fmt::rfc2822::parse(value).ok()?.timestamp();
        let delay = at.as_millisecond() - jiff::Timestamp::now().as_millisecond();
        u64::try_from(delay).unwrap_or(0)
    };
    Some(delay_ms.min(MAX_RETRY_AFTER_MS))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DeliveryLedgerState {
    version: u32,
    records: Vec<DeliveryRecord>,
    /// Per wiki, the completion time (Unix seconds) of the newest route run
    /// already considered; earlier runs are never delivered.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    route_cursors: BTreeMap<String, u64>,
}

impl Default for DeliveryLedgerState {
    fn default() -> Self {
        Self {
            version: LEDGER_VERSION,
            records: Vec::new(),
            route_cursors: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DeliveryRecord {
    #[serde(flatten)]
    event: DeliveryEvent,
    targets: Vec<DeliveryTarget>,
    /// When the event was queued; absent in records older ledgers kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recorded_unix_ms: Option<u64>,
    /// For a notice that speaks for several wikis, those whose problem a
    /// later notice already settled; once it covers them all, the notice
    /// is no longer owed to a sink that has not received it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    settled_wikis: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DeliveryTarget {
    sink_id: String,
    delivered: bool,
    attempts: u32,
    next_attempt_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_failure: Option<String>,
    /// When the first failed attempt was; retries end
    /// [`ABANDON_AFTER_MS`] later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    first_failure_unix_ms: Option<u64>,
    /// Given up after a configuration error or a week of retries: never
    /// sent again, counted as done for trimming, and not owed a fixed
    /// notice.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    abandoned: bool,
}

impl DeliveryTarget {
    fn new(sink_id: String) -> Self {
        Self {
            sink_id,
            delivered: false,
            attempts: 0,
            next_attempt_unix_ms: 0,
            last_failure: None,
            first_failure_unix_ms: None,
            abandoned: false,
        }
    }

    /// Delivered or abandoned: nothing more will be tried.
    fn done(&self) -> bool {
        self.delivered || self.abandoned
    }
}

#[derive(Debug)]
struct DeliveryLedger {
    path: PathBuf,
    state: DeliveryLedgerState,
    /// Notice ids never trimmed: the openings of problems still open.
    protected: BTreeSet<String>,
}

impl DeliveryLedger {
    fn load(path: PathBuf) -> Result<Self, AlertDeliveryError> {
        let state = match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_file() {
                    return Err(AlertDeliveryError::InvalidState(format!(
                        "alert delivery ledger `{}` must be a regular file",
                        path.display()
                    )));
                }
                if metadata.len() > MAX_LEDGER_BYTES {
                    return Err(AlertDeliveryError::InvalidState(format!(
                        "alert delivery ledger `{}` exceeds the byte limit",
                        path.display()
                    )));
                }
                let bytes = fs::read(&path)?;
                let mut state: DeliveryLedgerState = serde_json::from_slice(&bytes)?;
                if !(1..=LEDGER_VERSION).contains(&state.version)
                    || state.records.len() > MAX_RECORDS
                    || state.route_cursors.len() > MAX_RECORDS
                {
                    return Err(AlertDeliveryError::InvalidState(format!(
                        "alert delivery ledger `{}` has an unsupported version or record count",
                        path.display()
                    )));
                }
                let dropped = drop_invalid_records(&mut state);
                if dropped > 0 {
                    eprintln!(
                        "level=warning event=alert_ledger_records_dropped path={} count={dropped}; they failed validation",
                        path.display()
                    );
                }
                state.version = LEDGER_VERSION;
                state
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                DeliveryLedgerState::default()
            }
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            path,
            state,
            protected: BTreeSet::new(),
        })
    }

    /// Loads the notices ledger, keyed by notice id; the format is the
    /// same as [`LEDGER_FILE`]'s.
    fn load_notices(path: PathBuf) -> Result<Self, AlertDeliveryError> {
        Self::load(path)
    }

    /// Records a sync notice. An opening goes to every sink in `sink_ids`.
    /// A reminder goes there too, after retiring, on those sinks, what its
    /// problems still owe them (the opening, older reminders). A fixed
    /// notice first retires, per sink, what its problems still owe that
    /// sink, then goes only to the sinks that received the opening, or to
    /// every sink when the opening predates this ledger (seeded or
    /// recorded by an older daemon). A notice that speaks for several
    /// wikis is retired only once all of them are settled. `Ok(false)`
    /// when no sink is left to receive it.
    fn record_notice(
        &mut self,
        notice: &PendingNotice,
        sink_ids: &[String],
    ) -> Result<bool, AlertDeliveryError> {
        if notice.kind == NoticeKind::Opened {
            self.record(DeliveryEvent::Sync(notice.alert.clone()), sink_ids)?;
            return Ok(true);
        }
        let previous = self.state.clone();
        let (reached, everywhere) = self.settle_owed(notice, sink_ids);
        self.save_or_restore(previous)?;
        if matches!(notice.kind, NoticeKind::Reminder(_)) {
            self.record(DeliveryEvent::Sync(notice.alert.clone()), sink_ids)?;
            return Ok(true);
        }
        let targets = sink_ids
            .iter()
            .filter(|sink| everywhere || reached.contains(*sink))
            .cloned()
            .collect::<Vec<_>>();
        if targets.is_empty() {
            return Ok(false);
        }
        self.record(DeliveryEvent::Sync(notice.alert.clone()), &targets)?;
        Ok(true)
    }

    /// Retires what the problems of a reminder or a fixed notice still owe
    /// (on `sink_ids` for a reminder, everywhere for a fixed notice), and
    /// returns the sinks that received their openings and whether one
    /// opening is unknown here, so a fixed notice goes everywhere.
    fn settle_owed(
        &mut self,
        notice: &PendingNotice,
        sink_ids: &[String],
    ) -> (BTreeSet<String>, bool) {
        let fixed = notice.kind == NoticeKind::Fixed;
        let settled = notice
            .members
            .iter()
            .map(|member| member.wiki_id.clone())
            .collect::<Vec<_>>();
        let mut reached = BTreeSet::new();
        let mut everywhere = false;
        for member in &notice.members {
            let prefix = format!("{}:", member.problem_id);
            let opening = member.opening.as_deref();
            let mut found = false;
            for record in &mut self.state.records {
                let key = record.event.key();
                let own = key.starts_with(&prefix) && !key.ends_with(":fixed");
                let is_opening = Some(key.as_str()) == opening;
                if !own && !is_opening {
                    continue;
                }
                found |= is_opening;
                // A sink told of the problem by its opening or a reminder is
                // owed the fixed notice.
                reached.extend(
                    record
                        .targets
                        .iter()
                        .filter(|target| target.delivered)
                        .map(|target| target.sink_id.clone()),
                );
                let DeliveryEvent::Sync(alert) = &record.event else {
                    continue;
                };
                let wikis = alert.wikis();
                if wikis.len() > 1 {
                    for wiki in &settled {
                        if wikis.contains(&wiki.as_str()) && !record.settled_wikis.contains(wiki) {
                            record.settled_wikis.push(wiki.clone());
                        }
                    }
                    if !wikis
                        .iter()
                        .all(|wiki| record.settled_wikis.iter().any(|done| done == wiki))
                    {
                        continue;
                    }
                }
                record.targets.retain(|target| {
                    target.delivered || !(fixed || sink_ids.contains(&target.sink_id))
                });
            }
            if !found || opening.is_none_or(|id| id.ends_with(SEEDED_SUFFIX)) {
                everywhere = true;
            }
        }
        (reached, everywhere)
    }

    /// Records the finished runs of `wiki_id` newer than its cursor for
    /// the sinks `targets` names, then moves the cursor to the newest. A
    /// wiki without a cursor starts one at `now` and records nothing.
    fn record_route_events<'a>(
        &mut self,
        wiki_id: &str,
        events: Vec<RouteRunEvent>,
        now: u64,
        targets: impl Fn(&RouteRunEvent) -> &'a Vec<String>,
    ) -> Result<(), AlertDeliveryError> {
        let Some(&cursor) = self.state.route_cursors.get(wiki_id) else {
            let previous = self.state.clone();
            self.state.route_cursors.insert(wiki_id.to_string(), now);
            return self.save_or_restore(previous);
        };
        let mut newest = cursor;
        let mut fresh = events
            .into_iter()
            .filter(|event| event.completed_unix_seconds >= cursor)
            .collect::<Vec<_>>();
        fresh.sort_by_key(|event| event.completed_unix_seconds);
        for event in fresh {
            newest = newest.max(event.completed_unix_seconds);
            let key = format!("route-{}", event.operation_id);
            // A run completing in the cursor's own second may already be
            // recorded (or delivered and trimmed is negligible at 512).
            if self
                .state
                .records
                .iter()
                .any(|record| record.event.key() == key)
            {
                continue;
            }
            let sinks = targets(&event);
            if !sinks.is_empty() {
                self.record(DeliveryEvent::Route(event), sinks)?;
            }
        }
        if newest != cursor {
            let previous = self.state.clone();
            self.state.route_cursors.insert(wiki_id.to_string(), newest);
            self.save_or_restore(previous)?;
        }
        Ok(())
    }

    fn record(
        &mut self,
        event: DeliveryEvent,
        sink_ids: &[String],
    ) -> Result<(), AlertDeliveryError> {
        let key = event.key();
        if let Some(index) = self
            .state
            .records
            .iter()
            .position(|record| record.event.key() == key)
        {
            let previous = self.state.clone();
            let record = &mut self.state.records[index];
            let existing = record
                .targets
                .iter()
                .map(|target| target.sink_id.as_str())
                .collect::<BTreeSet<_>>();
            let additions = sink_ids
                .iter()
                .filter(|sink_id| !existing.contains(sink_id.as_str()))
                .cloned()
                .collect::<Vec<_>>();
            if additions.is_empty() {
                return Ok(());
            }
            record
                .targets
                .extend(additions.into_iter().map(DeliveryTarget::new));
            return self.save_or_restore(previous);
        }
        let previous = self.state.clone();
        trim_completed_records(&mut self.state.records, &self.protected);
        if self.state.records.len() >= MAX_RECORDS {
            self.state = previous;
            return Err(AlertDeliveryError::InvalidState(
                "alert delivery ledger is full of pending records".to_string(),
            ));
        }
        self.state.records.push(DeliveryRecord {
            settled_wikis: Vec::new(),
            event,
            recorded_unix_ms: unix_time_ms().ok(),
            targets: sink_ids.iter().cloned().map(DeliveryTarget::new).collect(),
        });
        self.save_or_restore(previous)
    }

    fn pending(&self, now: u64) -> Vec<(String, String, DeliveryEvent)> {
        self.state
            .records
            .iter()
            .flat_map(|record| {
                record
                    .targets
                    .iter()
                    .filter(move |target| !target.done() && target.next_attempt_unix_ms <= now)
                    .map(move |target| {
                        (
                            record.event.key(),
                            target.sink_id.clone(),
                            record.event.clone(),
                        )
                    })
            })
            .collect()
    }

    fn mark_delivered(&mut self, job_id: &str, sink_id: &str) -> Result<(), AlertDeliveryError> {
        let previous = self.state.clone();
        let target = self.target_mut(job_id, sink_id)?;
        target.delivered = true;
        self.save_or_restore(previous)
    }

    /// Records a failed attempt and schedules the next, or abandons the
    /// target after a configuration error or [`ABANDON_AFTER_MS`] of
    /// retries. Returns the attempts so far and whether it was abandoned.
    fn mark_failed(
        &mut self,
        job_id: &str,
        sink_id: &str,
        now: u64,
        failure: DeliveryFailure,
    ) -> Result<(u32, bool), AlertDeliveryError> {
        let previous = self.state.clone();
        let target = self.target_mut(job_id, sink_id)?;
        target.attempts = target.attempts.saturating_add(1);
        let first = *target.first_failure_unix_ms.get_or_insert(now);
        let backoff = retry_delay_ms(target.attempts);
        let delay = match failure.retry {
            RetryPolicy::Backoff | RetryPolicy::Never => backoff,
            RetryPolicy::After(after) => after.max(backoff),
        };
        target.next_attempt_unix_ms = now.saturating_add(delay);
        target.last_failure = Some(failure.reason.to_string());
        target.abandoned =
            failure.retry == RetryPolicy::Never || now.saturating_sub(first) >= ABANDON_AFTER_MS;
        let outcome = (target.attempts, target.abandoned);
        self.save_or_restore(previous)?;
        Ok(outcome)
    }

    fn target_mut(
        &mut self,
        job_id: &str,
        sink_id: &str,
    ) -> Result<&mut DeliveryTarget, AlertDeliveryError> {
        self.state
            .records
            .iter_mut()
            .find(|record| record.event.key() == job_id)
            .and_then(|record| {
                record
                    .targets
                    .iter_mut()
                    .find(|target| target.sink_id == sink_id)
            })
            .ok_or_else(|| {
                AlertDeliveryError::InvalidState(
                    "alert delivery target disappeared during dispatch".to_string(),
                )
            })
    }

    fn retire_missing_sinks(&mut self, sink_ids: &[String]) -> Result<(), AlertDeliveryError> {
        let previous = self.state.clone();
        let configured = sink_ids.iter().collect::<BTreeSet<_>>();
        let mut changed = false;
        for record in &mut self.state.records {
            let before = record.targets.len();
            record
                .targets
                .retain(|target| configured.contains(&target.sink_id));
            changed |= record.targets.len() != before;
        }
        if changed {
            self.save_or_restore(previous)?;
        }
        Ok(())
    }

    /// Drops undelivered network failure notices, their reminders among
    /// them, when `network_mode` is `ignore`.
    fn retire_ignored_network(&mut self) -> Result<(), AlertDeliveryError> {
        let previous = self.state.clone();
        let mut changed = false;
        for record in &mut self.state.records {
            if matches!(&record.event, DeliveryEvent::Sync(alert)
                if alert.event != crate::alerts::SYNC_RECOVERED
                    && (alert.category == Some(vulcan_sync::SyncErrorCategory::Network)
                        || alert.notice.cause.as_deref() == Some("network")))
            {
                let before = record.targets.len();
                record.targets.retain(|target| target.delivered);
                changed |= record.targets.len() != before;
            }
        }
        if changed {
            self.save_or_restore(previous)?;
        }
        Ok(())
    }

    fn save(&self) -> Result<(), AlertDeliveryError> {
        let bytes = serde_json::to_vec_pretty(&self.state)?;
        if bytes.len() as u64 > MAX_LEDGER_BYTES {
            return Err(AlertDeliveryError::InvalidState(
                "alert delivery ledger exceeds the byte limit".to_string(),
            ));
        }
        vulcan_core::durable::replace(&self.path, &bytes, vulcan_core::durable::Durability::Full)?;
        Ok(())
    }

    fn save_or_restore(&mut self, previous: DeliveryLedgerState) -> Result<(), AlertDeliveryError> {
        if let Err(error) = self.save() {
            self.state = previous;
            Err(error)
        } else {
            Ok(())
        }
    }
}

/// Drops the records and route cursors that fail validation (and the later
/// of two records with one key), so one bad record never makes the whole
/// ledger unloadable; returns how many were dropped.
fn drop_invalid_records(state: &mut DeliveryLedgerState) -> usize {
    let before = state.records.len() + state.route_cursors.len();
    state
        .route_cursors
        .retain(|wiki, _| WikiId::parse(wiki.clone()).is_ok());
    let mut keys = BTreeSet::new();
    state
        .records
        .retain(|record| valid_record(record) && keys.insert(record.event.key()));
    before - state.records.len() - state.route_cursors.len()
}

fn valid_record(record: &DeliveryRecord) -> bool {
    if record.targets.len() > MAX_TARGETS_PER_RECORD
        || !valid_targets(record)
        || record.settled_wikis.len() > MAX_SETTLED_WIKIS
        || record
            .settled_wikis
            .iter()
            .any(|wiki| WikiId::parse(wiki.clone()).is_err())
    {
        return false;
    }
    let alert = match &record.event {
        DeliveryEvent::Sync(alert) => alert,
        DeliveryEvent::Route(event) => return valid_route_event(event),
    };
    let valid_job = !alert.job_id.is_empty()
        && alert.job_id.len() <= 128
        && alert
            .job_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    let valid_id = |id: &String| {
        !id.is_empty()
            && id.len() <= 64
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b':' || byte == b'-')
    };
    let valid_notice =
        alert.notice.notice_id.as_ref().is_none_or(valid_id)
            && alert.notice.closes.as_ref().is_none_or(|closes| {
                closes.len() <= MAX_SETTLED_WIKIS && closes.iter().all(valid_id)
            });
    let valid_event = matches!(
        (alert.event.as_str(), alert.state, alert.severity),
        (
            "sync_failed",
            vulcan_sync::SyncJobState::Failed,
            crate::alerts::AlertSeverity::Error
        ) | (
            "sync_conflicted",
            vulcan_sync::SyncJobState::Conflicted,
            crate::alerts::AlertSeverity::Warning
        ) | (
            "sync_paused",
            vulcan_sync::SyncJobState::Paused,
            crate::alerts::AlertSeverity::Warning
        )
    ) || (
        // Reason alerts accompany a job in any finished state.
        matches!(
            alert.event.as_str(),
            "sync_branch_paused"
                | "sync_mirror_behind"
                | "sync_device_identity_shared"
                | "sync_branch_deferred"
        ) && alert.severity == crate::alerts::AlertSeverity::Warning
    ) || (
        // Problem notices carry the severity of their class, in any
        // finished state.
        alert.notice.notice_id.is_some()
            && (matches!(
                alert.event.as_str(),
                "sync_failed"
                    | "sync_conflicted"
                    | "sync_paused"
                    | "sync_branch_paused"
                    | "sync_mirror_behind"
                    | "sync_device_identity_shared"
                    | "sync_branch_deferred"
            ) || alert.event == crate::alerts::SYNC_REMINDER)
            && alert.severity != crate::alerts::AlertSeverity::Info
    ) || (alert.event == crate::alerts::SYNC_RECOVERED
        && alert.state == vulcan_sync::SyncJobState::Succeeded
        && alert.severity == crate::alerts::AlertSeverity::Info);
    let valid_wiki =
        alert.wiki_id == "<unregistered>" || WikiId::parse(alert.wiki_id.clone()).is_ok();
    alert.version == 1 && valid_job && valid_notice && valid_event && valid_wiki
}

fn valid_route_event(event: &RouteRunEvent) -> bool {
    let identifier = |text: &str| {
        !text.is_empty()
            && text.len() <= 96
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    };
    let kind_matches = match event.event.as_str() {
        "integration_route_completed" => event.outcome == "completed",
        "integration_route_failed" => matches!(event.outcome.as_str(), "failed" | "interrupted"),
        _ => false,
    };
    event.version == 1
        && kind_matches
        && WikiId::parse(event.wiki_id.clone()).is_ok()
        && identifier(&event.route)
        && identifier(&event.operation_id)
        && event.origin.as_deref().is_none_or(identifier)
        && event
            .message
            .as_ref()
            .is_none_or(|message| message.len() <= 4096)
}

fn valid_targets(record: &DeliveryRecord) -> bool {
    let mut targets = BTreeSet::new();
    record.targets.iter().all(|target| {
        !target.sink_id.is_empty()
            && target.sink_id.len() <= 96
            && target
                .sink_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'-' | b'_'))
            && target.last_failure.as_ref().is_none_or(|reason| {
                !reason.is_empty()
                    && reason.len() <= 64
                    && reason
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
            })
            && targets.insert(&target.sink_id)
    })
}

fn trim_completed_records(records: &mut Vec<DeliveryRecord>, protected: &BTreeSet<String>) {
    while records.len() >= MAX_RECORDS {
        let Some(index) = records.iter().position(|record| {
            record.targets.iter().all(DeliveryTarget::done)
                && !protected.contains(&record.event.key())
        }) else {
            break;
        };
        records.remove(index);
    }
}

fn retry_delay_ms(attempts: u32) -> u64 {
    let exponent = attempts.saturating_sub(1).min(7);
    RETRY_BASE_MS
        .saturating_mul(1_u64 << exponent)
        .min(RETRY_MAX_MS)
}

fn unix_time_ms() -> Result<u64, AlertDeliveryError> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| AlertDeliveryError::InvalidState(error.to_string()))?;
    u64::try_from(duration.as_millis()).map_err(|_| {
        AlertDeliveryError::InvalidState("system time exceeds supported range".to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::AlertSeverity;
    use tempfile::tempdir;
    use vulcan_sync::{SyncErrorCategory, SyncJobState};

    fn alert(job_id: &str) -> SyncAlert {
        SyncAlert {
            version: 1,
            event: "sync_failed".to_string(),
            severity: AlertSeverity::Error,
            job_id: job_id.to_string(),
            wiki_id: "alpha".to_string(),
            state: SyncJobState::Failed,
            category: Some(SyncErrorCategory::Network),
            retryable: true,
            reason: None,
            branch_pause: None,
            detail: None,
            wikis: Vec::new(),
            notice: crate::alerts::SyncNoticeFields::default(),
        }
    }

    fn sync(job_id: &str) -> DeliveryEvent {
        DeliveryEvent::Sync(alert(job_id))
    }

    fn capture_webhook_request(format: DaemonWebhookFormat) -> String {
        capture_webhook(format, None, &sync("job-1"))
    }

    fn capture_webhook(
        format: DaemonWebhookFormat,
        secret_env: Option<&str>,
        event: &DeliveryEvent,
    ) -> String {
        use std::io::Read;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let receiver = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            stream
                .set_read_timeout(Some(vulcan_test_support::patient(Duration::from_secs(5))))
                .expect("read timeout");
            let mut bytes = Vec::new();
            let mut buffer = [0_u8; 4096];
            loop {
                let read = stream.read(&mut buffer).expect("request");
                bytes.extend_from_slice(&buffer[..read]);
                let text = String::from_utf8_lossy(&bytes);
                let Some(header_end) = text.find("\r\n\r\n") else {
                    continue;
                };
                let content_length = text[..header_end]
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length: ")
                            .and_then(|value| value.parse::<usize>().ok())
                    })
                    .expect("content length");
                if bytes.len() >= header_end + 4 + content_length {
                    break;
                }
            }
            stream
                .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
                .expect("response");
            String::from_utf8(bytes).expect("request UTF-8")
        });
        let client = reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .expect("client");
        deliver_webhook(
            &DaemonWebhookNotificationConfig {
                name: "test".to_string(),
                url: format!("http://{address}/alert"),
                format,
                token_env: None,
                secret_env: secret_env.map(str::to_string),
                events: vec![NotificationEvent::Sync],
                hub_human: None,
            },
            event,
            &client,
        )
        .expect("deliver webhook");
        receiver.join().expect("receiver")
    }

    #[test]
    fn durable_ledger_retries_with_backoff_and_survives_reload() {
        let temporary = tempdir().expect("temporary directory");
        let path = temporary.path().join("alerts.json");
        let sinks = vec!["webhook:primary".to_string()];
        let mut ledger = DeliveryLedger::load(path.clone()).expect("ledger");
        ledger.record(sync("job-1"), &sinks).expect("record");
        assert_eq!(ledger.pending(100).len(), 1);
        assert_eq!(
            ledger
                .mark_failed("job-1", "webhook:primary", 100, "transport_error".into())
                .expect("mark failed"),
            (1, false)
        );
        assert!(ledger.pending(30_099).is_empty());
        assert_eq!(ledger.pending(30_100).len(), 1);
        assert_eq!(
            ledger.state.records[0].targets[0].last_failure.as_deref(),
            Some("transport_error")
        );

        let mut reloaded = DeliveryLedger::load(path).expect("reload");
        assert_eq!(reloaded.pending(30_100).len(), 1);
        reloaded
            .mark_delivered("job-1", "webhook:primary")
            .expect("delivered");
        assert!(reloaded.pending(u64::MAX).is_empty());
    }

    /// Delivers one event to a listener that answers `response`, returning
    /// the outcome.
    fn webhook_answering(response: &'static str) -> Result<(), DeliveryFailure> {
        use std::io::Read;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let receiver = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            stream
                .set_read_timeout(Some(vulcan_test_support::patient(Duration::from_secs(5))))
                .expect("read timeout");
            let mut bytes = Vec::new();
            let mut buffer = [0_u8; 4096];
            while !String::from_utf8_lossy(&bytes).contains("\r\n\r\n") {
                let read = stream.read(&mut buffer).expect("request");
                bytes.extend_from_slice(&buffer[..read]);
            }
            stream.write_all(response.as_bytes()).expect("response");
        });
        let client = reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .expect("client");
        let outcome = deliver_webhook(
            &DaemonWebhookNotificationConfig {
                name: "test".to_string(),
                url: format!("http://{address}/alert"),
                format: DaemonWebhookFormat::Json,
                token_env: None,
                secret_env: None,
                events: vec![NotificationEvent::Sync],
                hub_human: None,
            },
            &sync("job-1"),
            &client,
        );
        receiver.join().expect("receiver");
        outcome
    }

    #[test]
    fn webhook_responses_are_classed_for_retrying() {
        let unauthorized =
            webhook_answering("HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n")
                .expect_err("401 fails");
        assert_eq!(unauthorized.reason, "http_unauthorized");
        assert_eq!(unauthorized.retry, RetryPolicy::Never);
        let conflict = webhook_answering("HTTP/1.1 409 Conflict\r\nContent-Length: 0\r\n\r\n")
            .expect_err("409 fails");
        assert_eq!(conflict.retry, RetryPolicy::Never);
        let limited = webhook_answering(
            "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 120\r\nContent-Length: 0\r\n\r\n",
        )
        .expect_err("429 fails");
        assert_eq!(limited.reason, "http_rate_limited");
        assert_eq!(limited.retry, RetryPolicy::After(120_000));
        let server = webhook_answering("HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\n\r\n")
            .expect_err("503 fails");
        assert_eq!(server.reason, "http_server_error");
        assert_eq!(server.retry, RetryPolicy::Backoff);
    }

    #[test]
    fn every_status_class_has_its_retry_rule() {
        use RetryPolicy::{Backoff, Never};
        for (status, reason, retry) in [
            (100, "http_status", Backoff),
            (301, "http_status", Backoff),
            (304, "http_status", Backoff),
            (400, "http_bad_request", Never),
            (401, "http_unauthorized", Never),
            (403, "http_forbidden", Never),
            (404, "http_not_found", Never),
            (405, "http_client_error", Never),
            (408, "http_timeout", Backoff),
            (409, "http_conflict", Never),
            (410, "http_client_error", Never),
            (413, "http_client_error", Never),
            (422, "http_client_error", Never),
            (425, "http_too_early", Backoff),
            (429, "http_rate_limited", Backoff),
            (451, "http_client_error", Never),
            (500, "http_server_error", Backoff),
            (502, "http_server_error", Backoff),
            (503, "http_server_error", Backoff),
            (599, "http_server_error", Backoff),
        ] {
            let failure = http_failure(status, None);
            assert_eq!((failure.reason, failure.retry), (reason, retry), "{status}");
        }
        assert_eq!(
            http_failure(429, Some("30")).retry,
            RetryPolicy::After(30_000)
        );
    }

    #[test]
    fn retry_after_accepts_seconds_and_http_dates_within_the_cap() {
        assert_eq!(parse_retry_after_ms("7"), Some(7_000));
        assert_eq!(parse_retry_after_ms("999999"), Some(MAX_RETRY_AFTER_MS));
        assert_eq!(
            parse_retry_after_ms("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(0),
            "a past date retries at once"
        );
        let future = jiff::Timestamp::now()
            .checked_add(jiff::SignedDuration::from_secs(600))
            .expect("future");
        let date = jiff::fmt::rfc2822::DateTimePrinter::new()
            .timestamp_to_rfc9110_string(&future)
            .expect("date");
        let delay = parse_retry_after_ms(&date).expect("parsed");
        assert!((590_000..=600_000).contains(&delay), "{delay}");
        assert_eq!(parse_retry_after_ms("soon"), None);
        assert_eq!(
            http_failure(429, Some("soon")).retry,
            RetryPolicy::Backoff,
            "an unreadable Retry-After falls back to the backoff"
        );
    }

    #[test]
    fn rate_limits_wait_at_least_the_retry_after() {
        let temporary = tempdir().expect("temporary directory");
        let sinks = vec!["forward".to_string()];
        let mut ledger = DeliveryLedger::load(temporary.path().join("a.json")).expect("ledger");
        ledger.record(sync("job-1"), &sinks).expect("record");
        let limited = http_failure(429, Some("600"));
        ledger
            .mark_failed("job-1", "forward", 1_000, limited)
            .expect("mark failed");
        assert!(ledger.pending(600_999).is_empty());
        assert_eq!(ledger.pending(601_000).len(), 1);
    }

    #[test]
    fn configuration_errors_and_a_week_of_retries_abandon_a_target() {
        let temporary = tempdir().expect("temporary directory");
        let path = temporary.path().join("a.json");
        let sinks = vec!["forward".to_string(), "desktop".to_string()];
        let mut ledger = DeliveryLedger::load(path.clone()).expect("ledger");
        ledger.record(sync("job-1"), &sinks).expect("record");
        assert_eq!(
            ledger
                .mark_failed("job-1", "forward", 100, http_failure(401, None))
                .expect("mark failed"),
            (1, true)
        );
        assert_eq!(
            ledger.pending(u64::MAX).len(),
            1,
            "only the desktop is still owed"
        );

        ledger.record(sync("job-2"), &sinks).expect("record");
        let day = 24 * 3_600_000;
        for now in [day, 3 * day, 7 * day] {
            let (_, abandoned) = ledger
                .mark_failed("job-2", "forward", now, "transport_error".into())
                .expect("mark failed");
            assert!(!abandoned, "retries go on within the week");
        }
        let (_, abandoned) = ledger
            .mark_failed("job-2", "forward", 8 * day, "transport_error".into())
            .expect("mark failed");
        assert!(abandoned);

        let reloaded = DeliveryLedger::load(path).expect("reload");
        assert!(reloaded
            .pending(u64::MAX)
            .iter()
            .all(|(_, sink, _)| sink == "desktop"));
    }

    #[test]
    fn doctor_reports_abandoned_deliveries_for_two_weeks() {
        let temporary = tempdir().expect("temporary directory");
        let state_root = temporary.path();
        std::fs::create_dir_all(state_root.join("daemon")).expect("daemon dir");
        let mut ledger =
            DeliveryLedger::load(state_root.join("daemon").join(NOTICES_FILE)).expect("ledger");
        ledger
            .record(sync("job-1"), &["forward".to_string()])
            .expect("record");
        let day = 24 * 3_600_000_u64;
        ledger
            .mark_failed("job-1", "forward", 100 * day, http_failure(401, None))
            .expect("abandon");
        let codes = |now_days: u64| {
            crate::forward::forward_doctor_issues(
                &DaemonConfig::default(),
                None,
                state_root,
                None,
                &vulcan_core::config::NotificationsConfig::default(),
                i64::try_from(now_days * day).expect("ms"),
            )
            .into_iter()
            .filter_map(|issue| issue.code)
            .collect::<Vec<_>>()
        };
        assert_eq!(codes(101), ["notify-abandoned-deliveries"]);
        assert!(codes(115).is_empty(), "no warning after two weeks");
    }

    #[test]
    fn a_full_ledger_of_abandoned_targets_accepts_new_records() {
        let temporary = tempdir().expect("temporary directory");
        let sinks = vec!["forward".to_string()];
        let mut ledger = DeliveryLedger::load(temporary.path().join("a.json")).expect("ledger");
        for index in 0..MAX_RECORDS {
            ledger.state.records.push(DeliveryRecord {
                event: sync(&format!("job-{index}")),
                targets: vec![DeliveryTarget {
                    attempts: 1,
                    last_failure: Some("http_conflict".to_string()),
                    abandoned: true,
                    ..DeliveryTarget::new("forward".to_string())
                }],
                recorded_unix_ms: None,
                settled_wikis: Vec::new(),
            });
        }
        ledger
            .record(sync("job-new"), &sinks)
            .expect("room is made");
        assert_eq!(ledger.state.records.len(), MAX_RECORDS);
        assert_eq!(
            ledger.state.records.last().map(|record| record.event.key()),
            Some("job-new".to_string())
        );
    }

    #[test]
    fn an_abandoned_sink_is_not_owed_the_fixed_notice() {
        let temporary = tempdir().expect("temporary directory");
        let (sender, _receiver) = notices_sender(
            &temporary.path().join(NOTICES_FILE),
            &["desktop", "forward"],
        );
        let mut problems = tracker();
        let job = failed_job("alpha", "job-1", SyncErrorCategory::Authentication, false);
        let notices = problems.observe_job(&job, None, false, None, 0);
        let opening = notices[0].id().to_string();
        record_notices(&mut problems, notices, Some(&sender), 0);
        ledger_of(&sender)
            .mark_delivered(&opening, "desktop")
            .expect("desktop got it");
        ledger_of(&sender)
            .mark_failed(&opening, "forward", 100, http_failure(409, None))
            .expect("forward refused it");
        let fixed =
            problems.observe_job(&succeeded_job("alpha", "job-2"), None, false, None, 60_000);
        let fixed_id = fixed[0].id().to_string();
        record_notices(&mut problems, fixed, Some(&sender), 60_000);
        let pending = ledger_of(&sender).pending(u64::MAX);
        assert_eq!(
            pending
                .iter()
                .map(|(key, sink, _)| (key.as_str(), sink.as_str()))
                .collect::<Vec<_>>(),
            [(fixed_id.as_str(), "desktop")]
        );
    }

    #[test]
    fn ledger_deduplicates_jobs_and_retires_removed_sinks() {
        let temporary = tempdir().expect("temporary directory");
        let mut ledger =
            DeliveryLedger::load(temporary.path().join("alerts.json")).expect("ledger");
        let sinks = vec!["webhook:first".to_string(), "command:second".to_string()];
        ledger.record(sync("job-1"), &sinks).expect("record");
        ledger.record(sync("job-1"), &sinks).expect("deduplicate");
        assert_eq!(ledger.state.records.len(), 1);
        ledger
            .record(
                sync("job-1"),
                &[
                    "webhook:first".to_string(),
                    "command:second".to_string(),
                    "desktop".to_string(),
                ],
            )
            .expect("add newly enabled desktop target");
        assert_eq!(ledger.state.records[0].targets.len(), 3);
        assert_eq!(ledger.pending(u64::MAX).len(), 3);
        ledger
            .retire_missing_sinks(&["webhook:first".to_string()])
            .expect("retire");
        assert_eq!(ledger.state.records[0].targets.len(), 1);
        assert_eq!(ledger.state.records[0].targets[0].sink_id, "webhook:first");

        let mut replacements = vec!["desktop".to_string()];
        replacements.extend((0..16).map(|index| format!("webhook:replacement-{index}")));
        ledger
            .retire_missing_sinks(&replacements)
            .expect("remove obsolete target identities");
        ledger
            .record(sync("job-1"), &replacements)
            .expect("add replacement targets within the active bound");
        assert_eq!(ledger.state.records[0].targets.len(), 17);
        DeliveryLedger::load(ledger.path.clone()).expect("rotated ledger remains valid");
    }

    #[test]
    fn malformed_ledgers_are_rejected_and_forged_records_dropped() {
        let temporary = tempdir().expect("temporary directory");
        let path = temporary.path().join("alerts.json");
        fs::write(&path, b"not json").expect("malformed ledger");
        assert!(matches!(
            DeliveryLedger::load(path.clone()),
            Err(AlertDeliveryError::Json(_))
        ));

        let mut state = DeliveryLedgerState::default();
        state.records.push(DeliveryRecord {
            event: DeliveryEvent::Sync(SyncAlert {
                event: "arbitrary_event".to_string(),
                ..alert("job-1")
            }),
            targets: Vec::new(),
            recorded_unix_ms: None,
            settled_wikis: Vec::new(),
        });
        state.records.push(DeliveryRecord {
            event: DeliveryEvent::Sync(alert("job-2")),
            targets: Vec::new(),
            recorded_unix_ms: None,
            settled_wikis: Vec::new(),
        });
        fs::write(&path, serde_json::to_vec(&state).expect("serialize")).expect("forged ledger");
        // The forged record is dropped; the valid one beside it survives.
        let loaded = DeliveryLedger::load(path).expect("the rest of the ledger loads");
        assert_eq!(loaded.state.records.len(), 1);
        assert_eq!(loaded.state.records[0].event.key(), "job-2");
    }

    #[cfg(unix)]
    #[test]
    fn failed_ledger_write_rolls_back_in_memory_state() {
        use std::os::unix::fs::symlink;

        let temporary = tempdir().expect("temporary directory");
        let path = temporary.path().join("alerts.json");
        let target = temporary.path().join("target.json");
        fs::write(&target, "untouched").expect("target");
        let mut ledger = DeliveryLedger::load(path.clone()).expect("ledger");
        symlink(&target, &path).expect("symlink");
        assert!(ledger
            .record(sync("job-1"), &["webhook:primary".to_string()])
            .is_err());
        assert!(ledger.state.records.is_empty());
        assert_eq!(fs::read_to_string(target).expect("target"), "untouched");
    }

    #[cfg(unix)]
    #[test]
    fn ignoring_network_alerts_retires_their_pending_delivery_on_every_sink() {
        let temporary = tempdir().expect("temporary directory");
        let path = temporary.path().join("alerts.json");
        let mut ledger = DeliveryLedger::load(path.clone()).expect("ledger");
        ledger
            .record(
                sync("job-1"),
                &["desktop".to_string(), "webhook:primary".to_string()],
            )
            .expect("record");
        let mut reminder = alert("job-2");
        reminder.event = crate::alerts::SYNC_REMINDER.to_string();
        reminder.severity = AlertSeverity::Warning;
        reminder.category = None;
        reminder.notice.notice_id = Some("01J00000000000000000000000:reminder-1".to_string());
        reminder.notice.cause = Some("network".to_string());
        ledger
            .record(DeliveryEvent::Sync(reminder), &["desktop".to_string()])
            .expect("record a reminder");
        ledger
            .retire_ignored_network()
            .expect("retire undelivered targets");
        let pending = DeliveryLedger::load(path)
            .expect("reload")
            .pending(u64::MAX);
        assert!(pending.is_empty(), "{pending:?}");
    }

    fn failed_job(
        wiki: &str,
        id: &str,
        category: SyncErrorCategory,
        retryable: bool,
    ) -> vulcan_sync::SyncJob {
        vulcan_sync::SyncJob {
            version: vulcan_sync::SYNC_CONTRACT_VERSION,
            id: id.to_string(),
            wiki_id: Some(wiki.to_string()),
            backend: "git".to_string(),
            vault: std::path::PathBuf::from("/vault"),
            trigger: vulcan_sync::SyncJobTrigger::Poll,
            state: SyncJobState::Failed,
            status: None,
            error: Some(vulcan_sync::SyncError::new(
                category,
                "it failed",
                retryable,
            )),
        }
    }

    fn succeeded_job(wiki: &str, id: &str) -> vulcan_sync::SyncJob {
        vulcan_sync::SyncJob {
            state: SyncJobState::Succeeded,
            error: None,
            ..failed_job(wiki, id, SyncErrorCategory::Network, true)
        }
    }

    fn notices_sender(
        path: &Path,
        sinks: &[&str],
    ) -> (AlertDeliverySender, mpsc::Receiver<SyncAlert>) {
        let (queue, receiver) = mpsc::sync_channel(8);
        (
            AlertDeliverySender {
                sender: queue,
                ledger: Some(Arc::new(Mutex::new(
                    DeliveryLedger::load_notices(path.to_path_buf()).expect("ledger"),
                ))),
                sink_ids: sinks.iter().map(ToString::to_string).collect(),
            },
            receiver,
        )
    }

    fn ledger_of(sender: &AlertDeliverySender) -> std::sync::MutexGuard<'_, DeliveryLedger> {
        sender
            .ledger
            .as_ref()
            .expect("ledger")
            .lock()
            .expect("ledger")
    }

    fn tracker() -> ProblemTracker {
        ProblemTracker::in_memory(crate::problems::NoticePolicy::default(), "enterprise")
    }

    #[test]
    fn a_notice_is_recorded_before_its_problem_counts_as_notified() {
        let temporary = tempdir().expect("temporary directory");
        let (sender, _receiver) = notices_sender(
            &temporary.path().join(NOTICES_FILE),
            &["desktop", "webhook:primary"],
        );
        let mut problems = tracker();
        let job = failed_job("alpha", "job-1", SyncErrorCategory::Authentication, false);
        let notices = problems.observe_job(&job, None, false, None, 0);
        assert_eq!(notices.len(), 1);
        let id = notices[0].id().to_string();
        record_notices(&mut problems, notices, Some(&sender), 0);
        assert_eq!(
            problems.problems()[0].notified.as_deref(),
            Some(id.as_str())
        );
        let pending = ledger_of(&sender).pending(u64::MAX);
        assert_eq!(pending.len(), 2, "every sync sink: {pending:?}");
        assert!(pending.iter().all(|(key, _, _)| key == &id));
        assert!(ledger_of(&sender).protected.contains(&id));
    }

    #[test]
    fn a_ledger_write_failure_leaves_the_problem_unnotified_to_try_again() {
        let temporary = tempdir().expect("temporary directory");
        let path = temporary.path().join(NOTICES_FILE);
        let (sender, _receiver) = notices_sender(&path, &["webhook:primary"]);
        // A directory cannot be replaced by the ledger's atomic file persist on any host.
        fs::create_dir(&path).expect("blocking directory");
        let mut problems = tracker();
        let job = failed_job("alpha", "job-1", SyncErrorCategory::Authentication, false);
        let notices = problems.observe_job(&job, None, false, None, 0);
        record_notices(&mut problems, notices, Some(&sender), 0);
        assert!(problems.problems()[0].notified.is_none());
        fs::remove_dir(&path).expect("unblock");
        let again = failed_job("alpha", "job-2", SyncErrorCategory::Authentication, false);
        let notices = problems.observe_job(&again, None, false, None, 1_000);
        assert_eq!(notices.len(), 1, "the next job tries again");
    }

    #[test]
    fn with_no_sink_taking_sync_events_a_notice_is_given_once() {
        let temporary = tempdir().expect("temporary directory");
        let (sender, _receiver) = notices_sender(&temporary.path().join(NOTICES_FILE), &[]);
        let mut problems = tracker();
        let job = failed_job("alpha", "job-1", SyncErrorCategory::Authentication, false);
        let notices = problems.observe_job(&job, None, false, None, 0);
        assert_eq!(notices.len(), 1);
        record_notices(&mut problems, notices, Some(&sender), 0);
        assert!(problems.problems()[0].notified.is_some());
        let again = failed_job("alpha", "job-2", SyncErrorCategory::Authentication, false);
        assert!(problems
            .observe_job(&again, None, false, None, 1_000)
            .is_empty());
    }

    #[test]
    fn a_fixed_notice_the_ledger_refused_is_offered_again() {
        let temporary = tempdir().expect("temporary directory");
        let path = temporary.path().join(NOTICES_FILE);
        let (sender, _receiver) = notices_sender(&path, &["webhook:primary"]);
        let mut problems = tracker();
        let job = failed_job("alpha", "job-1", SyncErrorCategory::Authentication, false);
        let notices = problems.observe_job(&job, None, false, None, 0);
        record_notices(&mut problems, notices, Some(&sender), 0);
        let opening = problems.problems()[0].notified.clone().expect("notified");
        ledger_of(&sender)
            .mark_delivered(&opening, "webhook:primary")
            .expect("delivered");
        // The ledger cannot be written when the problem is fixed.
        let saved = fs::read(&path).expect("ledger bytes");
        fs::remove_file(&path).expect("remove");
        fs::create_dir(&path).expect("blocking directory");
        let fixed =
            problems.observe_job(&succeeded_job("alpha", "job-2"), None, false, None, 1_000);
        assert_eq!(fixed.len(), 1);
        record_notices(&mut problems, fixed, Some(&sender), 1_000);
        assert!(problems.problems().is_empty());
        assert!(
            problems.protected_ids().contains(&opening),
            "the opening stays until the fixed notice is recorded"
        );
        fs::remove_dir(&path).expect("unblock");
        fs::write(&path, saved).expect("restore");
        assert!(problems
            .due(1_000 + crate::problems::FIXED_RETRY_MS - 1)
            .is_empty());
        let retried = problems.due(1_000 + crate::problems::FIXED_RETRY_MS);
        assert_eq!(retried.len(), 1);
        assert_eq!(retried[0].kind, NoticeKind::Fixed);
        record_notices(
            &mut problems,
            retried,
            Some(&sender),
            1_000 + crate::problems::FIXED_RETRY_MS,
        );
        assert!(problems.protected_ids().is_empty());
        assert!(problems
            .due(10 * crate::problems::FIXED_RETRY_MS)
            .is_empty());
        let pending = ledger_of(&sender).pending(u64::MAX);
        assert_eq!(pending.len(), 1, "{pending:?}");
        assert!(pending[0].0.ends_with(":fixed"));
    }

    #[test]
    fn a_problem_fixed_while_a_sink_was_down_retires_its_opening_there() {
        let temporary = tempdir().expect("temporary directory");
        let (sender, _receiver) = notices_sender(
            &temporary.path().join(NOTICES_FILE),
            &["desktop", "webhook:primary"],
        );
        let mut problems = tracker();
        let job = failed_job("alpha", "job-1", SyncErrorCategory::Authentication, false);
        let notices = problems.observe_job(&job, None, false, None, 0);
        let opening = notices[0].id().to_string();
        record_notices(&mut problems, notices, Some(&sender), 0);
        ledger_of(&sender)
            .mark_delivered(&opening, "desktop")
            .expect("desktop got it");
        let fixed =
            problems.observe_job(&succeeded_job("alpha", "job-2"), None, false, None, 60_000);
        assert_eq!(fixed.len(), 1);
        let fixed_id = fixed[0].id().to_string();
        record_notices(&mut problems, fixed, Some(&sender), 60_000);
        let pending = ledger_of(&sender).pending(u64::MAX);
        assert_eq!(
            pending
                .iter()
                .map(|(key, sink, _)| (key.as_str(), sink.as_str()))
                .collect::<Vec<_>>(),
            [(fixed_id.as_str(), "desktop")],
            "the webhook, down all along, hears neither"
        );
        assert!(ledger_of(&sender).protected.is_empty());
    }

    #[test]
    fn a_reminder_replaces_what_a_sink_has_not_received_yet() {
        let temporary = tempdir().expect("temporary directory");
        let (sender, _receiver) = notices_sender(
            &temporary.path().join(NOTICES_FILE),
            &["desktop", "webhook:primary"],
        );
        let mut problems = tracker();
        let job = failed_job("alpha", "job-1", SyncErrorCategory::Authentication, false);
        let notices = problems.observe_job(&job, None, false, None, 0);
        let opening = notices[0].id().to_string();
        record_notices(&mut problems, notices, Some(&sender), 0);
        ledger_of(&sender)
            .mark_delivered(&opening, "desktop")
            .expect("desktop got it");
        let day = crate::problems::REMINDER_INTERVAL_MS;
        let first = problems.due(day);
        record_notices(&mut problems, first, Some(&sender), day);
        let second = problems.due(2 * day);
        let second_id = second[0].id().to_string();
        record_notices(&mut problems, second, Some(&sender), 2 * day);
        let mut pending = ledger_of(&sender)
            .pending(u64::MAX)
            .into_iter()
            .map(|(key, sink, _)| (key, sink))
            .collect::<Vec<_>>();
        pending.sort();
        // The webhook's opening and both sinks' first reminder are retired:
        // only the newest reminder is owed where it was not received.
        assert_eq!(
            pending,
            [
                (second_id.clone(), "desktop".to_string()),
                (second_id, "webhook:primary".to_string()),
            ]
        );
    }

    #[test]
    fn a_fix_no_sink_is_owed_is_given_once_by_the_tick() {
        let temporary = tempdir().expect("temporary directory");
        let (sender, _receiver) =
            notices_sender(&temporary.path().join(NOTICES_FILE), &["webhook:primary"]);
        let ledger = sender.ledger.clone();
        let mut problems = ProblemTracker::in_memory(
            crate::problems::NoticePolicy {
                network_mode: crate::registry::NetworkNotificationMode::Immediate,
                ..crate::problems::NoticePolicy::default()
            },
            "enterprise",
        );
        problems.observe_job(
            &failed_job("alpha", "job-1", SyncErrorCategory::Network, true),
            None,
            false,
            None,
            0,
        );
        let window = crate::problems::NETWORK_GROUP_WINDOW_MS;
        // The webhook was offline: the opening is recorded, never delivered.
        release_due(&mut problems, ledger.as_ref(), &sender.sink_ids, window);
        problems.observe_job(
            &succeeded_job("alpha", "job-2"),
            None,
            false,
            None,
            2 * window,
        );
        release_due(&mut problems, ledger.as_ref(), &sender.sink_ids, 4 * window);
        assert!(
            ledger_of(&sender).pending(u64::MAX).is_empty(),
            "the webhook never heard of it, so it hears no fix"
        );
        let later = 4 * window + 60 * 60 * 1000;
        assert!(
            problems.due(later).is_empty(),
            "the fix is not offered again"
        );
    }

    #[test]
    fn a_sink_that_heard_only_a_reminder_still_hears_the_fix() {
        let temporary = tempdir().expect("temporary directory");
        let (sender, _receiver) = notices_sender(
            &temporary.path().join(NOTICES_FILE),
            &["desktop", "webhook:primary"],
        );
        let mut problems = tracker();
        let job = failed_job("alpha", "job-1", SyncErrorCategory::Authentication, false);
        let notices = problems.observe_job(&job, None, false, None, 0);
        let opening = notices[0].id().to_string();
        record_notices(&mut problems, notices, Some(&sender), 0);
        ledger_of(&sender)
            .mark_delivered(&opening, "desktop")
            .expect("desktop got it");
        // The webhook was down for the opening and back for the reminder.
        let day = crate::problems::REMINDER_INTERVAL_MS;
        let reminder = problems.due(day);
        let reminder_id = reminder[0].id().to_string();
        record_notices(&mut problems, reminder, Some(&sender), day);
        for sink in ["desktop", "webhook:primary"] {
            ledger_of(&sender)
                .mark_delivered(&reminder_id, sink)
                .expect("the reminder arrives");
        }
        let fixed =
            problems.observe_job(&succeeded_job("alpha", "job-2"), None, false, None, day + 1);
        let fixed_id = fixed[0].id().to_string();
        record_notices(&mut problems, fixed, Some(&sender), day + 1);
        let mut pending = ledger_of(&sender)
            .pending(u64::MAX)
            .into_iter()
            .map(|(key, sink, _)| (key, sink))
            .collect::<Vec<_>>();
        pending.sort();
        assert_eq!(
            pending,
            [
                (fixed_id.clone(), "desktop".to_string()),
                (fixed_id, "webhook:primary".to_string()),
            ]
        );
    }

    #[test]
    fn a_grouped_opening_stays_owed_until_every_wiki_it_names_is_fixed() {
        let temporary = tempdir().expect("temporary directory");
        let (sender, _receiver) =
            notices_sender(&temporary.path().join(NOTICES_FILE), &["webhook:primary"]);
        let mut problems = ProblemTracker::in_memory(
            crate::problems::NoticePolicy {
                network_mode: crate::registry::NetworkNotificationMode::Immediate,
                ..crate::problems::NoticePolicy::default()
            },
            "enterprise",
        );
        for wiki in ["alpha", "beta"] {
            problems.observe_job(
                &failed_job(wiki, "job-1", SyncErrorCategory::Network, true),
                None,
                false,
                None,
                0,
            );
        }
        let window = crate::problems::NETWORK_GROUP_WINDOW_MS;
        let opened = problems.due(window);
        assert_eq!(opened.len(), 1);
        let opening = opened[0].id().to_string();
        record_notices(&mut problems, opened, Some(&sender), window);
        let owed = |sender: &AlertDeliverySender| {
            ledger_of(sender)
                .pending(u64::MAX)
                .into_iter()
                .any(|(key, _, _)| key == opening)
        };
        problems.observe_job(
            &succeeded_job("alpha", "job-2"),
            None,
            false,
            None,
            2 * window,
        );
        let alpha_fixed = problems.due(4 * window);
        assert_eq!(alpha_fixed.len(), 1);
        record_notices(&mut problems, alpha_fixed, Some(&sender), 4 * window);
        assert!(owed(&sender), "beta is still broken");
        problems.observe_job(
            &succeeded_job("beta", "job-3"),
            None,
            false,
            None,
            5 * window,
        );
        let beta_fixed = problems.due(7 * window);
        record_notices(&mut problems, beta_fixed, Some(&sender), 7 * window);
        assert!(!owed(&sender), "both are fixed");
    }

    #[test]
    fn a_job_can_open_one_problem_and_fix_another_in_the_ledger() {
        use vulcan_sync::{GitMirrorConfigIssue, GitMirrorConfigProblem, GitRemote};

        let temporary = tempdir().expect("temporary directory");
        let (sender, _receiver) =
            notices_sender(&temporary.path().join(NOTICES_FILE), &["desktop"]);
        let mut problems = tracker();
        let crucible = GitRemote::parse("crucible").expect("remote");
        let missing = vulcan_app::sync::MirrorConfigCheck {
            configured: vec![crucible.clone()],
            issues: vec![GitMirrorConfigIssue {
                remote: crucible.clone(),
                problem: GitMirrorConfigProblem::MissingRemote,
            }],
        };
        problems.observe_job(
            &succeeded_job("alpha", "job-0"),
            None,
            false,
            Some(&missing),
            0,
        );
        let notices = problems.observe_job(
            &succeeded_job("alpha", "job-1"),
            None,
            false,
            Some(&missing),
            0,
        );
        let opening = notices[0].id().to_string();
        record_notices(&mut problems, notices, Some(&sender), 0);
        ledger_of(&sender)
            .mark_delivered(&opening, "desktop")
            .expect("delivered");
        let configured = vulcan_app::sync::MirrorConfigCheck {
            configured: vec![crucible],
            issues: Vec::new(),
        };
        let both = problems.observe_job(
            &failed_job("alpha", "job-2", SyncErrorCategory::Authentication, false),
            None,
            false,
            Some(&configured),
            1_000,
        );
        assert_eq!(both.len(), 2, "{both:?}");
        record_notices(&mut problems, both, Some(&sender), 1_000);
        let ledger = ledger_of(&sender);
        let keys = ledger
            .state
            .records
            .iter()
            .map(|record| record.event.key())
            .collect::<BTreeSet<_>>();
        assert_eq!(keys.len(), 3, "both notices of job-2 are kept: {keys:?}");
        assert_eq!(ledger.pending(u64::MAX).len(), 2);
        // The fixed notice, recorded on a failed job, still loads after a
        // restart.
        let reloaded = DeliveryLedger::load_notices(ledger.path.clone()).expect("reload");
        assert_eq!(reloaded.state.records.len(), 3);
    }

    #[test]
    fn an_opening_lost_between_the_ledger_and_problems_is_recorded_again_once() {
        let temporary = tempdir().expect("temporary directory");
        let mut problems = tracker();
        let job = failed_job("alpha", "job-1", SyncErrorCategory::Authentication, false);
        let notices = problems.observe_job(&job, None, false, None, unix_time_ms().expect("now"));
        // `notified` written, the ledger record lost.
        problems.commit(&notices[0], unix_time_ms().expect("now"));
        let mut ledger =
            DeliveryLedger::load_notices(temporary.path().join(NOTICES_FILE)).expect("ledger");
        let sinks = ["webhook:primary".to_string()];
        reenqueue_unrecorded_openings(&problems, &mut ledger, &sinks).expect("reenqueue");
        reenqueue_unrecorded_openings(&problems, &mut ledger, &sinks).expect("again");
        assert_eq!(ledger.state.records.len(), 1);
        assert_eq!(ledger.state.records[0].event.key(), notices[0].id());
    }

    #[test]
    fn notices_get_their_own_ledger_that_an_older_daemon_never_reads() {
        let temporary = tempdir().expect("temporary directory");
        let legacy_path = temporary.path().join(LEDGER_FILE);
        let mut legacy = DeliveryLedger::load(legacy_path.clone()).expect("legacy");
        legacy
            .record(sync("job-0"), &["desktop".to_string()])
            .expect("an old record");
        let before = fs::read(&legacy_path).expect("legacy bytes");
        let (sender, _receiver) =
            notices_sender(&temporary.path().join(NOTICES_FILE), &["desktop"]);
        let mut problems = tracker();
        let job = failed_job("alpha", "job-1", SyncErrorCategory::Authentication, false);
        let notices = problems.observe_job(&job, None, false, None, 0);
        record_notices(&mut problems, notices, Some(&sender), 0);
        assert_eq!(fs::read(&legacy_path).expect("legacy bytes"), before);
        let reloaded =
            DeliveryLedger::load_notices(temporary.path().join(NOTICES_FILE)).expect("reload");
        assert_eq!(reloaded.state.records.len(), 1);
        // A rolled-back daemon still loads and delivers the old ledger.
        assert_eq!(
            DeliveryLedger::load(legacy_path)
                .expect("old ledger")
                .pending(u64::MAX)
                .len(),
            1
        );
    }

    #[test]
    fn reminders_are_recorded_and_survive_a_ledger_reload() {
        let temporary = tempdir().expect("temporary directory");
        let path = temporary.path().join(NOTICES_FILE);
        let (sender, _receiver) = notices_sender(&path, &["desktop"]);
        let mut problems = tracker();
        let job = failed_job("alpha", "job-1", SyncErrorCategory::Authentication, false);
        let notices = problems.observe_job(&job, None, false, None, 0);
        record_notices(&mut problems, notices, Some(&sender), 0);
        let reminders = problems.due(crate::problems::REMINDER_INTERVAL_MS);
        assert_eq!(reminders.len(), 1);
        let id = reminders[0].id().to_string();
        record_notices(
            &mut problems,
            reminders,
            Some(&sender),
            crate::problems::REMINDER_INTERVAL_MS,
        );
        assert_eq!(problems.problems()[0].reminders, 1);
        let reloaded = DeliveryLedger::load_notices(path).expect("reload");
        assert!(reloaded
            .state
            .records
            .iter()
            .any(|record| record.event.key() == id && record.event.name() == "sync_reminder"));
    }

    #[test]
    fn webhook_idempotency_keys_are_per_notice() {
        let mut problems = tracker();
        let job = failed_job("alpha", "job-1", SyncErrorCategory::Authentication, false);
        let notice = problems.observe_job(&job, None, false, None, 0).remove(0);
        let request = capture_webhook(
            DaemonWebhookFormat::Json,
            None,
            &DeliveryEvent::Sync(notice.alert.clone()),
        );
        assert!(
            request.to_ascii_lowercase().contains(
                &format!("idempotency-key: vulcan-sync-notice-{}", notice.id())
                    .to_ascii_lowercase()
            ),
            "{request}"
        );
    }

    #[test]
    fn command_delivery_writes_only_the_structured_event_to_stdin() {
        let serialized = serde_json::to_string(&alert("job-1")).expect("serialize");
        assert!(serialized.contains("\"job_id\":\"job-1\""));
        assert!(!serialized.contains("message"));
        assert!(!serialized.contains("url"));
    }

    #[test]
    fn retry_backoff_is_bounded() {
        assert_eq!(retry_delay_ms(1), 30_000);
        assert_eq!(retry_delay_ms(2), 60_000);
        assert_eq!(retry_delay_ms(100), RETRY_MAX_MS);
    }

    #[test]
    fn delivery_reapplies_each_wikis_network_and_execute_permissions() {
        use crate::registry::{AddWikiRequest, WikiId};

        let temporary = tempdir().expect("temporary directory");
        let vault = temporary.path().join("vault");
        fs::create_dir_all(vault.join(".vulcan")).expect("vault config directory");
        fs::write(
            vault.join(".vulcan/config.local.toml"),
            "[permissions.profiles.locked]\nnetwork = \"deny\"\nexecute = \"deny\"\n",
        )
        .expect("permissions");
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        registry
            .add(
                &AddWikiRequest {
                    source: None,
                    profile: None,
                    id: WikiId::parse("alpha").expect("wiki ID"),
                    path: vault,
                    groups: Vec::new(),
                    git_dir: None,
                    permissions_profile: Some("locked".to_string()),
                    sync_backend: Some("git".to_string()),
                    platform_profile: None,
                },
                false,
            )
            .expect("registration");
        let webhook = DeliverySink::Webhook(DaemonWebhookNotificationConfig {
            name: "remote".to_string(),
            url: "https://example.test/alerts".to_string(),
            format: DaemonWebhookFormat::Json,
            token_env: None,
            secret_env: None,
            events: vec![NotificationEvent::Sync],
            hub_human: None,
        });
        let command = DeliverySink::Command(DaemonCommandNotificationConfig {
            name: "local".to_string(),
            program: PathBuf::from("/usr/bin/adapter"),
            args: Vec::new(),
            events: vec![NotificationEvent::Sync],
        });
        assert_eq!(
            authorize_sink(&registry, "alpha", &webhook),
            Err("network_permission_denied")
        );
        assert_eq!(
            authorize_sink(&registry, "alpha", &command),
            Err("execute_permission_denied")
        );
        // The forward sink is device configuration: a profile without
        // network access does not block it, nor does an unknown wiki.
        let forward = DeliverySink::Forward(
            crate::registry::DaemonForwardConfig {
                endpoint: "https://collector.example.test".to_string(),
                vault: "grimoire".to_string(),
                token_env: "VULCAN_FORWARD_TOKEN".to_string(),
                heartbeat_minutes: 15,
            }
            .webhook(),
        );
        assert_eq!(authorize_sink(&registry, "alpha", &forward), Ok(()));
        assert_eq!(authorize_sink(&registry, "gone", &forward), Ok(()));
    }

    #[test]
    fn every_sync_alert_kind_survives_a_ledger_reload() {
        let temporary = tempdir().expect("temporary directory");
        let path = temporary.path().join("daemon").join(LEDGER_FILE);
        let mut ledger = DeliveryLedger::load(path.clone()).expect("ledger");
        let mut alerts = vec![alert("job-failed")];
        for (index, event) in [
            "sync_branch_paused",
            "sync_mirror_behind",
            "sync_device_identity_shared",
            "sync_branch_deferred",
        ]
        .into_iter()
        .enumerate()
        {
            alerts.push(SyncAlert {
                event: event.to_string(),
                severity: crate::alerts::AlertSeverity::Warning,
                state: SyncJobState::Succeeded,
                category: None,
                retryable: false,
                ..alert(&format!("job-{index}"))
            });
        }
        alerts.push(SyncAlert {
            event: crate::alerts::SYNC_RECOVERED.to_string(),
            severity: crate::alerts::AlertSeverity::Info,
            state: SyncJobState::Succeeded,
            category: None,
            retryable: false,
            ..alert("job-recovered")
        });
        for alert in alerts {
            ledger
                .record(DeliveryEvent::Sync(alert), &["webhook:phone".to_string()])
                .expect("record");
        }
        DeliveryLedger::load(path).expect("a ledger holding every alert kind reloads");
    }

    #[test]
    fn an_email_channel_adds_the_notify_sink_for_sync_and_route_events() {
        let temporary = tempdir().expect("temporary directory");
        let mut config = DaemonNotificationConfig::default();
        assert!(configured_sinks(&config, None, temporary.path()).is_empty());
        config.email = Some(
            toml::from_str("host = \"mail.example.org\"\nfrom = \"vulcan@example.org\"\n")
                .expect("email config"),
        );
        let sinks = configured_sinks(&config, None, temporary.path());
        assert_eq!(
            sinks.iter().map(DeliverySink::id).collect::<Vec<_>>(),
            ["notify"]
        );
        for event in [
            NotificationEvent::Sync,
            NotificationEvent::IntegrationRouteCompleted,
            NotificationEvent::IntegrationRouteFailed,
        ] {
            assert_eq!(sink_ids_for(&sinks, event), ["notify"]);
        }
        assert!(sink_ids_for(&sinks, NotificationEvent::Hub).is_empty());
    }

    #[test]
    fn forwarding_adds_the_reserved_forward_sink_for_sync_events() {
        let temporary = tempdir().expect("temporary directory");
        let config = DaemonNotificationConfig {
            forward: Some(crate::registry::DaemonForwardConfig {
                endpoint: "https://collector.example.test".to_string(),
                vault: "grimoire".to_string(),
                token_env: "VULCAN_FORWARD_TOKEN".to_string(),
                heartbeat_minutes: 15,
            }),
            ..DaemonNotificationConfig::default()
        };
        let sinks = configured_sinks(&config, None, temporary.path());
        assert_eq!(
            sinks.iter().map(DeliverySink::id).collect::<Vec<_>>(),
            ["forward"]
        );
        assert_eq!(sink_ids_for(&sinks, NotificationEvent::Sync), ["forward"]);
        assert!(sink_ids_for(&sinks, NotificationEvent::IntegrationRouteFailed).is_empty());
        let status = sinks[0].status().expect("status");
        assert_eq!((status.name.as_str(), status.kind), ("forward", "forward"));
        assert!(
            !config.has_channel(),
            "forwarding runs no pipeline of its own"
        );
    }

    #[test]
    fn status_exposes_health_without_endpoint_or_program_details() {
        let temporary = tempdir().expect("temporary directory");
        let config = DaemonNotificationConfig {
            desktop: true,
            webhooks: vec![DaemonWebhookNotificationConfig {
                name: "phone".to_string(),
                url: "https://secret-endpoint.example.test/topic".to_string(),
                format: DaemonWebhookFormat::Ntfy,
                token_env: Some("SECRET_TOKEN".to_string()),
                secret_env: None,
                events: vec![NotificationEvent::Sync],
                hub_human: None,
            }],
            commands: Vec::new(),
            ..DaemonNotificationConfig::default()
        };
        let mut ledger = DeliveryLedger::load(temporary.path().join("daemon").join(LEDGER_FILE))
            .expect("ledger");
        ledger
            .record(sync("job-1"), &["webhook:phone".to_string()])
            .expect("record");
        let status = alert_delivery_status(&config, None, temporary.path()).expect("status");
        let json = serde_json::to_string(&status).expect("serialize");
        assert!(json.contains("phone"));
        assert!(json.contains("job-1"));
        assert_eq!(status.network_mode, NetworkNotificationMode::Duration);
        assert_eq!(status.network_failure_count, 3);
        assert_eq!(status.network_failure_minutes, 15);
        assert_eq!(status.transient_minutes, 15);
        assert!(status.reminders);
        assert!(!json.contains("secret-endpoint"));
        assert!(!json.contains("SECRET_TOKEN"));

        ledger
            .record(sync("job-2"), &["webhook:phone".to_string()])
            .expect("second record");
        let status = alert_delivery_status(&config, None, temporary.path()).expect("status");
        let keys = status
            .recent_events
            .iter()
            .map(|event| event.key.as_str())
            .collect::<Vec<_>>();
        assert_eq!(keys, ["job-2", "job-1"], "newest first");
        let newest = &status.recent_events[0];
        assert!(newest.recorded_unix_ms.is_some());
        assert_eq!(newest.title, "Vulcan sync failed");
        assert!(newest.body.contains("Wiki `alpha` sync failed (network)"));
        assert_eq!(newest.targets.len(), 1);
        assert_eq!(newest.targets[0].sink, "webhook:phone");
        assert!(!newest.targets[0].delivered);
    }

    #[cfg(unix)]
    #[test]
    fn command_adapter_receives_the_json_event_on_stdin() {
        use std::os::unix::fs::PermissionsExt;

        let temporary = tempdir().expect("temporary directory");
        let adapter = temporary.path().join("adapter");
        let output = temporary.path().join("received.json");
        fs::write(&adapter, "#!/bin/sh\ncat > \"$1\"\n").expect("adapter");
        fs::set_permissions(&adapter, fs::Permissions::from_mode(0o700)).expect("permissions");
        let config = DaemonCommandNotificationConfig {
            name: "capture".to_string(),
            program: adapter,
            args: vec![output.to_string_lossy().into_owned()],
            events: vec![NotificationEvent::Sync],
        };
        deliver_command(&config, &sync("job-1")).expect("deliver command");
        let received: SyncAlert =
            serde_json::from_slice(&fs::read(output).expect("output")).expect("event JSON");
        assert_eq!(received, alert("job-1"));
    }

    #[test]
    fn json_webhook_receives_idempotent_secret_minimal_event() {
        let request = capture_webhook_request(DaemonWebhookFormat::Json);
        assert!(request
            .to_ascii_lowercase()
            .contains("idempotency-key: vulcan-sync-alert-job-1"));
        assert!(request.contains("\"job_id\":\"job-1\""));
        assert!(
            request.contains("\"title\":\"Vulcan sync failed\""),
            "{request}"
        );
        assert!(request.contains("\"body\":\"Wiki `"), "{request}");
        assert!(!request.contains("message"));
    }

    #[test]
    fn ntfy_webhook_uses_native_title_priority_tags_and_bounded_body() {
        let request = capture_webhook_request(DaemonWebhookFormat::Ntfy);
        let lower = request.to_ascii_lowercase();
        assert!(lower.contains("title: vulcan sync failed"));
        assert!(lower.contains("priority: high"));
        assert!(lower.contains("tags: warning,vulcan"));
        assert!(lower.contains("x-sequence-id: vulcan-job-1"));
        assert!(request.contains("Wiki `alpha` sync failed (network)"));
        assert!(!request.contains("\"job_id\""));
    }

    fn route_event(outcome: &str) -> RouteRunEvent {
        RouteRunEvent::from_record(
            "alpha",
            "wiki-pull",
            &vulcan_app::integrations::RouteRunRecord {
                operation_id: "01JROUTE".to_string(),
                started_unix_seconds: 100,
                completed_unix_seconds: Some(110),
                dry_run: false,
                outcome: outcome.to_string(),
                message: (outcome != "completed").then(|| "Outline refused".to_string()),
                counts: Some(vulcan_app::integrations::RouteRunCounts {
                    pull_changes: 3,
                    publish_changes: 1,
                    conflicts: 0,
                }),
                origin: Some("webhook".to_string()),
            },
        )
        .expect("finished live run")
    }

    #[test]
    fn version_one_ledgers_still_load_and_upgrade_on_save() {
        let temporary = tempdir().expect("temporary directory");
        let path = temporary.path().join("alerts.json");
        let v1 = serde_json::json!({
            "version": 1,
            "records": [{
                "alert": serde_json::to_value(alert("job-1")).expect("alert"),
                "targets": [{
                    "sink_id": "webhook:primary",
                    "delivered": false,
                    "attempts": 0,
                    "next_attempt_unix_ms": 0
                }]
            }]
        });
        fs::write(&path, serde_json::to_vec(&v1).expect("v1")).expect("write");
        let mut ledger = DeliveryLedger::load(path.clone()).expect("v1 ledger loads");
        assert_eq!(ledger.state.records[0].event, sync("job-1"));
        ledger
            .mark_delivered("job-1", "webhook:primary")
            .expect("save");
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).expect("read")).expect("json");
        assert_eq!(saved["version"], 2);
        assert_eq!(saved["records"][0]["alert"]["job_id"], "job-1");
    }

    #[test]
    fn route_events_follow_the_cursor_and_reach_only_subscribed_sinks() {
        let temporary = tempdir().expect("temporary directory");
        let path = temporary.path().join("alerts.json");
        let mut ledger = DeliveryLedger::load(path.clone()).expect("ledger");
        let completed = vec!["webhook:n8n".to_string()];
        let failed = Vec::new();
        let targets = |event: &RouteRunEvent| {
            if event.kind() == NotificationEvent::IntegrationRouteCompleted {
                &completed
            } else {
                &failed
            }
        };
        let at = |id: &str, outcome: &str, completed_at: u64| RouteRunEvent {
            operation_id: id.to_string(),
            completed_unix_seconds: completed_at,
            ..route_event(outcome)
        };

        // First sight starts the cursor instead of replaying history.
        ledger
            .record_route_events("alpha", vec![at("OLD", "completed", 90)], 100, targets)
            .expect("first sight");
        assert!(ledger.state.records.is_empty());
        assert_eq!(ledger.state.route_cursors["alpha"], 100);

        let history = vec![
            at("OLD", "completed", 90),
            at("NEW", "completed", 120),
            at("BAD", "failed", 125),
        ];
        ledger
            .record_route_events("alpha", history.clone(), 130, targets)
            .expect("new runs");
        assert_eq!(ledger.state.records.len(), 1, "only the subscribed event");
        assert_eq!(ledger.state.records[0].event.key(), "route-NEW");
        assert_eq!(ledger.state.records[0].targets[0].sink_id, "webhook:n8n");
        assert_eq!(ledger.state.route_cursors["alpha"], 125);

        // Polling again records nothing twice, and the state survives reload.
        ledger
            .record_route_events("alpha", history, 140, targets)
            .expect("repeat");
        assert_eq!(ledger.state.records.len(), 1);
        let reloaded = DeliveryLedger::load(path).expect("reload");
        assert_eq!(reloaded.state.records, ledger.state.records);
        assert_eq!(reloaded.state.route_cursors["alpha"], 125);
    }

    #[test]
    fn route_history_yields_events_for_finished_live_runs_only() {
        let temporary = tempdir().expect("temporary directory");
        let vault = temporary.path().join("vault");
        fs::create_dir_all(vault.join(".vulcan")).expect("vault");
        fs::write(
            vault.join(".vulcan/config.toml"),
            "[publish.outline.profiles.wiki]\nbase_url = \"https://outline.invalid\"\ncollection_id = \"c1\"\ntoken_env = \"VULCAN_TEST_UNSET_NOTIFY_TOKEN\"\nquery = \"from notes\"\n\n[integrations.routes.wiki-pull]\nprofile = \"wiki\"\ndirection = \"pull\"\nauthority = \"remote\"\nlocal_root = \"Wiki\"\n",
        )
        .expect("config");
        let paths = VaultPaths::new(&vault);
        vulcan_app::integrations::begin_route_run_from(&paths, "wiki-pull", true, Some("cli"))
            .expect("dry run")
            .finish("completed", None)
            .expect("finish dry run");
        vulcan_app::integrations::begin_route_run_from(&paths, "wiki-pull", false, Some("timer"))
            .expect("live run")
            .finish("failed", Some("Outline refused".to_string()))
            .expect("finish live run");
        let _running =
            vulcan_app::integrations::begin_route_run_from(&paths, "wiki-pull", false, None)
                .expect("running run");

        let events = finished_route_runs(&paths, "alpha");
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].event, "integration_route_failed");
        assert_eq!(events[0].origin.as_deref(), Some("timer"));
        assert_eq!(events[0].message.as_deref(), Some("Outline refused"));
    }

    #[test]
    fn signed_route_webhook_carries_a_verifiable_signature_and_summary() {
        std::env::set_var("VULCAN_TEST_ROUTE_NOTIFY_SECRET", "hook-secret");
        let request = capture_webhook(
            DaemonWebhookFormat::Json,
            Some("VULCAN_TEST_ROUTE_NOTIFY_SECRET"),
            &DeliveryEvent::Route(route_event("completed")),
        );
        let (head, body) = request.split_once("\r\n\r\n").expect("request body");
        let lower = head.to_ascii_lowercase();
        assert!(lower.contains("idempotency-key: vulcan-route-run-01jroute"));
        assert!(lower.contains("content-type: application/json"));
        let signature = head
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .starts_with("vulcan-signature:")
                    .then(|| line.split_once(':').unwrap().1.trim().to_string())
            })
            .expect("signature header");
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("Vulcan-Signature", signature.parse().expect("header"));
        let now = unix_time_ms().expect("time") / 1000;
        assert_eq!(
            crate::rest_integrations::verify_webhook_signature(
                &headers,
                body.as_bytes(),
                b"hook-secret",
                now
            ),
            Ok(())
        );
        let payload: serde_json::Value = serde_json::from_str(body).expect("json");
        assert_eq!(payload["event"], "integration_route_completed");
        assert_eq!(payload["route"], "wiki-pull");
        assert_eq!(payload["counts"]["pull_changes"], 3);
        assert_eq!(payload["title"], "Vulcan route wiki-pull completed");
        assert_eq!(
            payload["body"],
            "Route `wiki-pull` in wiki `alpha` completed (started by webhook): 3 pulled, 1 published, 0 conflicts."
        );
    }

    #[test]
    fn failed_route_runs_go_out_urgent_through_ntfy() {
        let request = capture_webhook(
            DaemonWebhookFormat::Ntfy,
            None,
            &DeliveryEvent::Route(route_event("interrupted")),
        );
        let lower = request.to_ascii_lowercase();
        assert!(lower.contains("title: vulcan route wiki-pull failed"));
        assert!(lower.contains("priority: high"));
        assert!(lower.contains("x-sequence-id: vulcan-route-01jroute"));
        assert!(!lower.contains("vulcan-signature"));
        assert!(request.contains("Outline refused"));
        assert!(request.contains("vulcan integration status wiki-pull"));
    }

    #[test]
    fn only_sinks_listing_an_event_receive_it() {
        let webhook = |events: Vec<NotificationEvent>| {
            DeliverySink::Webhook(DaemonWebhookNotificationConfig {
                name: "hook".to_string(),
                url: "https://example.test/hook".to_string(),
                format: DaemonWebhookFormat::Json,
                token_env: None,
                secret_env: None,
                events,
                hub_human: None,
            })
        };
        let routes_only = webhook(vec![NotificationEvent::IntegrationRouteFailed]);
        assert!(!routes_only.accepts(NotificationEvent::Sync));
        assert!(routes_only.accepts(NotificationEvent::IntegrationRouteFailed));
        assert!(!routes_only.accepts(NotificationEvent::IntegrationRouteCompleted));
        assert!(webhook(vec![NotificationEvent::Sync]).accepts(NotificationEvent::Sync));
        assert!(!DeliverySink::Desktop.accepts(NotificationEvent::IntegrationRouteFailed));
        assert_eq!(
            sink_ids_for(
                &[DeliverySink::Desktop, routes_only],
                NotificationEvent::Sync
            ),
            ["desktop"]
        );
    }

    #[test]
    fn forged_route_records_are_dropped() {
        let temporary = tempdir().expect("temporary directory");
        let path = temporary.path().join("alerts.json");
        let mut state = DeliveryLedgerState::default();
        state.records.push(DeliveryRecord {
            event: DeliveryEvent::Route(RouteRunEvent {
                outcome: "failed".to_string(),
                ..route_event("completed")
            }),
            targets: Vec::new(),
            recorded_unix_ms: None,
            settled_wikis: Vec::new(),
        });
        fs::write(&path, serde_json::to_vec(&state).expect("serialize")).expect("forged");
        let loaded = DeliveryLedger::load(path).expect("the ledger loads without it");
        assert!(loaded.state.records.is_empty());
    }
}
