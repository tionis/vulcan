//! Long-running synchronization daemon process lifecycle.

use crate::alert_delivery::SharedProblems;
use crate::alert_delivery::{
    spawn_alert_delivery, spawn_best_effort_desktop_delivery, AlertDeliverySender,
};
use crate::companion::{CompanionResolutionAgent, CompanionSemanticAgent};
use crate::conflict_worker::run_conflict_worker;
use crate::credentials::{CompanionCredential, CompanionCredentialStore, CredentialError};
use crate::daemon_host::{
    bind_companion_listener, companion_listener_service, start_daemon_host,
    DAEMON_SERVICE_REGISTRATION_LIMIT,
};
use crate::environment::{load_daemon_environment, DaemonEnvironmentError};
use crate::final_sync::run_final_sync_and_cancel;
use crate::host::{
    load_host_status, HostRuntimeError, RestartPolicy, ServiceDefinition, ServiceId,
    ServiceRegistration, ServiceScope, ServiceStatus,
};
use crate::http::CompanionHttpState;
use crate::mutation_scheduler::{MutationScheduler, MutationSchedulerConfig};
use crate::problems::{NoticePolicy, ProblemTracker};
#[cfg(feature = "web")]
use crate::registry::DaemonAgentConfig;
use crate::registry::{RegistryError, WikiRegistrationStatus, WikiRegistry};
use crate::runtime::{
    run_sync_trigger_runtime_with_stop, SyncTriggerRuntimeError, SyncTriggerRuntimeOptions,
};
use crate::scan_runtime::{load_scan_completion, scan_status_path, ScanCompletion};
use crate::service::DaemonServiceDiagnostic;
use crate::shutdown::ShutdownSignal;
use crate::status::{wiki_sync_status, DaemonWikiSyncStatus};
use crate::supervisor::{SupervisorError, SyncSupervisor};
use crate::sync::{
    execute_next_sync_job_with_state_store_and_engine, format_branch_diagnostic,
    format_sync_execution,
};
use crate::worker_gate::HostedWorkerGate;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use vulcan_app::device_identity::DeviceIdentityStore;
use vulcan_app::sync::GitSyncOptions;
use vulcan_app::sync_state::SyncStateStore;
use vulcan_core::Verbosity;
use vulcan_sync::{GitBranchSync, SyncErrorCategory, SyncJobState, SyncJobTrigger};

pub const DAEMON_RUNTIME_VERSION: u32 = 1;
const RUNTIME_FILE: &str = "runtime.json";
const LOCK_FILE: &str = "process.lock";
const HTTP_RESPONSE_LIMIT: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonRuntimeRecord {
    pub version: u32,
    pub pid: u32,
    pub bind: SocketAddr,
    pub started_unix_ms: u64,
    pub credential_id: String,
    /// The executable the daemon runs and its modification time at start,
    /// so `daemon plan` sees when an update replaced it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable_modified_unix_ms: Option<u64>,
    /// Digest of the configuration the daemon read at start that it does
    /// not pick up while running (`declarative::restart_digest`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_digest: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DaemonStatusReport {
    pub version: u32,
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capability_probe_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<DaemonRuntimeRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uptime_ms: Option<u64>,
    pub registered_wikis: Vec<WikiRegistrationStatus>,
    pub wiki_statuses: Vec<DaemonWikiOperationalStatus>,
    pub services: Vec<ServiceStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<DaemonServiceDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DaemonWikiOperationalStatus {
    pub wiki_id: String,
    pub path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync: Option<DaemonWikiSyncStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync_error: Option<String>,
    pub cache: ScanCompletion,
}

#[derive(Debug, Clone)]
pub struct DaemonProcessContext {
    pub registry: WikiRegistry,
    pub state_root: PathBuf,
    /// The installation's device identity. Sync state must name devices and
    /// authenticate Git transport with the same key as the direct CLI.
    pub device_identity: DeviceIdentityStore,
    /// Diagnostic level. At `Verbose` and above the daemon emits operational
    /// stderr lines (sync executions, notification wake-ups); set from the
    /// global `-v`/`-q` flags.
    pub verbosity: Verbosity,
}

impl DaemonProcessContext {
    pub fn user_default() -> Result<Self, DaemonProcessError> {
        let state_root = vulcan_core::vulcan_user_state_dir().ok_or_else(|| {
            DaemonProcessError::Configuration(
                "cannot determine the Vulcan user state directory; set XDG_STATE_HOME or HOME"
                    .to_string(),
            )
        })?;
        Ok(Self {
            registry: WikiRegistry::user_default()?,
            state_root,
            device_identity: DeviceIdentityStore::user_default()
                .map_err(|error| DaemonProcessError::Configuration(error.to_string()))?,
            verbosity: Verbosity::Normal,
        })
    }

    #[must_use]
    pub fn runtime_path(&self) -> PathBuf {
        self.state_root.join("daemon").join(RUNTIME_FILE)
    }

    fn lock_path(&self) -> PathBuf {
        self.state_root.join("daemon").join(LOCK_FILE)
    }

    fn host_status_path(&self) -> PathBuf {
        self.state_root.join("daemon").join("services.json")
    }

    /// Sync state under this context's state root, bound to the installation's
    /// device identity rather than one beside the state root.
    #[must_use]
    pub fn sync_state_store(&self) -> SyncStateStore {
        SyncStateStore::with_identity(
            self.state_root.join("sync/repositories"),
            self.device_identity.clone(),
        )
    }
}

#[derive(Debug)]
pub enum DaemonProcessError {
    AlreadyRunning,
    Configuration(String),
    Registry(RegistryError),
    Credential(CredentialError),
    Environment(DaemonEnvironmentError),
    Supervisor(SupervisorError),
    Runtime(SyncTriggerRuntimeError),
    Io(std::io::Error),
    Json(serde_json::Error),
    Host(HostRuntimeError),
    Worker(String),
}

impl Display for DaemonProcessError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AlreadyRunning => formatter.write_str("the Vulcan daemon is already running"),
            Self::Configuration(detail) | Self::Worker(detail) => formatter.write_str(detail),
            Self::Registry(error) => Display::fmt(error, formatter),
            Self::Credential(error) => Display::fmt(error, formatter),
            Self::Environment(error) => Display::fmt(error, formatter),
            Self::Supervisor(error) => Display::fmt(error, formatter),
            Self::Runtime(error) => Display::fmt(error, formatter),
            Self::Io(error) => Display::fmt(error, formatter),
            Self::Json(error) => Display::fmt(error, formatter),
            Self::Host(error) => Display::fmt(error, formatter),
        }
    }
}

impl Error for DaemonProcessError {}

impl From<RegistryError> for DaemonProcessError {
    fn from(error: RegistryError) -> Self {
        Self::Registry(error)
    }
}

impl From<CredentialError> for DaemonProcessError {
    fn from(error: CredentialError) -> Self {
        Self::Credential(error)
    }
}

impl From<DaemonEnvironmentError> for DaemonProcessError {
    fn from(error: DaemonEnvironmentError) -> Self {
        Self::Environment(error)
    }
}

impl From<SupervisorError> for DaemonProcessError {
    fn from(error: SupervisorError) -> Self {
        Self::Supervisor(error)
    }
}

impl From<std::io::Error> for DaemonProcessError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for DaemonProcessError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

impl From<HostRuntimeError> for DaemonProcessError {
    fn from(error: HostRuntimeError) -> Self {
        Self::Host(error)
    }
}

pub fn run_daemon_foreground(context: &DaemonProcessContext) -> Result<(), DaemonProcessError> {
    run_daemon_foreground_with_services(context, &|_, _, _| Ok(Vec::new()))
}

/// Starts the ordinary daemon graph with host-provided ingress services.
/// The host may add protocol adapters without making the daemon import their
/// presentation-layer types; all added services share normal readiness,
/// shutdown, and status supervision.
pub fn run_daemon_foreground_with_services<F>(
    context: &DaemonProcessContext,
    additional_services: &F,
) -> Result<(), DaemonProcessError>
where
    F: Fn(
        &DaemonProcessContext,
        &crate::registry::DaemonConfig,
        &Arc<MutationScheduler>,
    ) -> Result<Vec<ServiceRegistration>, String>,
{
    let config_directory = context.registry.path().parent().ok_or_else(|| {
        DaemonProcessError::Configuration(
            "daemon registry path has no configuration directory".to_string(),
        )
    })?;
    load_daemon_environment(config_directory)?;
    let config = context.registry.load()?;
    let agents = configured_agents(&config)?;
    agents.log_unavailable();
    log_vault_remotes(&config);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(run_daemon(context, config, agents, additional_services));
    // Dropping the runtime would wait for every blocking task, including a
    // request stuck behind a hung lock; leave those to end with the process.
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN_GRACE);
    result
}

/// How long the daemon's runtime waits for blocking tasks once it stops.
const RUNTIME_SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

/// Reports vault remotes that are not served or wait for an identity to be
/// accepted, which `vulcan daemon plan` also shows.
fn log_vault_remotes(config: &crate::registry::DaemonConfig) {
    use crate::vault_remotes::VaultRemoteState;
    for status in &config.vault_remotes {
        let note = status.note.as_deref().unwrap_or_default();
        match status.state {
            VaultRemoteState::Invalid | VaultRemoteState::VaultMissing => {
                eprintln!("MCP remote `{}` not started: {note}", status.id);
            }
            VaultRemoteState::Served | VaultRemoteState::Overridden => {}
        }
        if let Some(asked) = &status.pending_identity {
            eprintln!(
                "MCP remote `{}` keeps its accepted IndieAuth identity; the vault asks for {asked} (accept with `vulcan daemon apply --accept-remote {}`)",
                status.id, status.id
            );
        }
    }
}

/// The daemon's AI agent providers. An agent whose credential environment
/// variable is not set on this device is unavailable rather than fatal, so a
/// device without the key still synchronizes; the reason is kept so the
/// workers that need the agent report why they are disabled.
#[derive(Default)]
struct DaemonAgents {
    resolution: Option<Arc<CompanionResolutionAgent>>,
    semantic: Option<Arc<CompanionSemanticAgent>>,
    resolution_unavailable: Option<String>,
    semantic_unavailable: Option<String>,
}

impl DaemonAgents {
    fn log_unavailable(&self) {
        if let Some(reason) = &self.resolution_unavailable {
            eprintln!("resolution agent disabled: {reason}");
        }
        if let Some(reason) = &self.semantic_unavailable {
            eprintln!("semantic agent disabled: {reason}");
        }
    }
}

#[allow(clippy::too_many_lines)] // Assembles the one supervised daemon service graph.
async fn run_daemon<F>(
    context: &DaemonProcessContext,
    config: crate::registry::DaemonConfig,
    agents: DaemonAgents,
    additional_services: &F,
) -> Result<(), DaemonProcessError>
where
    F: Fn(
        &DaemonProcessContext,
        &crate::registry::DaemonConfig,
        &Arc<MutationScheduler>,
    ) -> Result<Vec<ServiceRegistration>, String>,
{
    let daemon_dir = context.state_root.join("daemon");
    fs::create_dir_all(&daemon_dir)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(context.lock_path())?;
    lock.try_lock_exclusive().map_err(|error| {
        if error.kind() == fs2::lock_contended_error().kind() {
            DaemonProcessError::AlreadyRunning
        } else {
            DaemonProcessError::Io(error)
        }
    })?;

    validate_worker_agents(&config, &agents)?;
    let requested_bind = configured_daemon_bind(&config.bind)?;
    let (listener, bind) = bind_companion_listener(requested_bind)
        .await
        .map_err(|error| {
            DaemonProcessError::Configuration(format!(
                "failed to bind daemon companion listener at {requested_bind}: {error}"
            ))
        })?;
    let credential = CompanionCredentialStore::at(&context.state_root).load_or_create(vec![
        "app://obsidian.md".to_string(),
        "capacitor://localhost".to_string(),
    ])?;
    let record = DaemonRuntimeRecord {
        version: DAEMON_RUNTIME_VERSION,
        pid: std::process::id(),
        bind,
        started_unix_ms: unix_time_ms()?,
        credential_id: credential.id.clone(),
        executable: std::env::current_exe().ok(),
        executable_modified_unix_ms: std::env::current_exe()
            .ok()
            .and_then(|path| crate::declarative::modified_unix_ms(&path)),
        config_digest: Some(crate::declarative::restart_digest(&config)),
    };
    let state_store = Arc::new(context.sync_state_store());
    let supervisor = Arc::new(SyncSupervisor::at(
        state_store.root().join("daemon/jobs.json"),
    )?);
    log_daemon_started(context, bind, config.vaults.len());
    let stop = Arc::new(ShutdownSignal::new(false));
    let ingress_stop = Arc::new(ShutdownSignal::new(false));
    // Publishing the runtime record is the daemon's readiness boundary. Keep
    // it behind required-service startup so every successful authenticated
    // probe observes the corresponding service-health snapshot.
    let routed_reads = crate::routed_reads::RoutedReadRegistry::default();
    let watcher_health = crate::watcher_health::WatcherHealthRegistry::default();
    let runtime = tokio::runtime::Handle::current();
    let scheduler = Arc::new(
        MutationScheduler::new(MutationSchedulerConfig::default())
            .expect("default daemon scheduler limits are valid"),
    );
    // Held until the daemon returns, so the supervisor and its ledger are
    // released with it.
    let _mcp_sync_host = vulcan_app::mcp_sync::install_sync_host(Box::new(
        crate::mcp_sync_host::RegistrySyncHost::in_daemon(
            context.registry.clone(),
            Arc::clone(&supervisor),
            (*state_store).clone(),
        ),
    ));
    let state = CompanionHttpState {
        registry: Arc::new(context.registry.clone()),
        supervisor: Arc::clone(&supervisor),
        state_store: Arc::clone(&state_store),
        credential: Arc::new(credential),
        shutdown: Some(Arc::clone(&stop)),
        ingress_shutdown: Some(Arc::clone(&ingress_stop)),
        routed_reads: Some(routed_reads.clone()),
        watcher_health: Some(watcher_health.clone()),
        api_tokens: Some(Arc::new(crate::api_tokens::ApiTokenStore::at(
            &context.state_root,
        ))),
        write_gate: Some(Arc::new(crate::worker_gate::HostedWorkerGate::new(
            Arc::clone(&scheduler),
            runtime.clone(),
            "http.rest",
        ))),
        idempotency: Some(Arc::new(crate::rest_idempotency::IdempotencyStore::at(
            &context.state_root,
        ))),
        route_triggers: Arc::default(),
        source_triggers: Arc::default(),
        live_sessions: Arc::default(),
        notify_state_root: Some(context.state_root.clone()),
    };
    let mut registrations = daemon_worker_registrations(
        context,
        &config,
        &supervisor,
        &state_store,
        &agents,
        &runtime,
        &scheduler,
        &routed_reads,
        &watcher_health,
        &state.source_triggers,
    )?;
    registrations.extend(
        additional_services(context, &config, &scheduler)
            .map_err(DaemonProcessError::Configuration)?,
    );
    registrations.push(companion_listener_service(
        listener,
        state.clone(),
        runtime,
        Arc::clone(&ingress_stop),
        vec![service_id("worker.sync-trigger")?],
    )?);
    ensure_daemon_service_budget(registrations.len())?;
    let mut host = start_daemon_host(
        registrations,
        Arc::clone(&stop),
        context.host_status_path(),
        scheduler,
    )?;
    if let Err(error) = write_runtime_record(&context.runtime_path(), &record) {
        let _ = host.shutdown();
        return Err(error);
    }
    let runtime_guard = RuntimeRecordGuard {
        path: context.runtime_path(),
        pid: record.pid,
    };
    let shutdown_stop = Arc::clone(&stop);
    let graceful = wait_for_daemon_shutdown(
        shutdown_stop,
        Arc::clone(&ingress_stop),
        context.runtime_path(),
        record.pid,
    )
    .await;
    // Live sessions send their last edits before the final sync commits.
    {
        let sessions = Arc::clone(&state.live_sessions);
        let _ = tokio::task::spawn_blocking(move || sessions.stop_all()).await;
    }
    if graceful {
        host.stop_services(&graceful_shutdown_services()?)?;
        run_final_sync_and_cancel(&state.registry, &state.supervisor, &stop).await;
    }
    let host_result = host.shutdown();
    drop(runtime_guard);
    host_result?;
    Ok(())
}

fn ensure_daemon_service_budget(service_count: usize) -> Result<(), DaemonProcessError> {
    if service_count > DAEMON_SERVICE_REGISTRATION_LIMIT {
        return Err(DaemonProcessError::Configuration(format!(
            "daemon service graph has {service_count} registrations, exceeding the readiness budget limit of {DAEMON_SERVICE_REGISTRATION_LIMIT}"
        )));
    }
    Ok(())
}

fn log_daemon_started(context: &DaemonProcessContext, bind: SocketAddr, wiki_count: usize) {
    if context.verbosity.is_verbose() {
        eprintln!("daemon started on {bind} with {wiki_count} registered wiki(s)");
    }
}

fn configured_daemon_bind(value: &str) -> Result<SocketAddr, DaemonProcessError> {
    let bind = value.parse::<SocketAddr>().map_err(|error| {
        DaemonProcessError::Configuration(format!("invalid daemon bind address `{value}`: {error}"))
    })?;
    if !bind.ip().is_loopback() {
        return Err(DaemonProcessError::Configuration(format!(
            "daemon bind address must be loopback, got {bind}"
        )));
    }
    Ok(bind)
}

#[allow(clippy::too_many_lines)] // Declaratively assembles the complete built-in service graph.
#[allow(clippy::too_many_arguments)]
fn daemon_worker_registrations(
    context: &DaemonProcessContext,
    config: &crate::registry::DaemonConfig,
    supervisor: &Arc<SyncSupervisor>,
    state_store: &Arc<SyncStateStore>,
    agents: &DaemonAgents,
    runtime: &tokio::runtime::Handle,
    scheduler: &Arc<MutationScheduler>,
    routed_reads: &crate::routed_reads::RoutedReadRegistry,
    watcher_health: &crate::watcher_health::WatcherHealthRegistry,
    source_triggers: &Arc<crate::source_watcher::SourceTriggers>,
) -> Result<Vec<ServiceRegistration>, DaemonProcessError> {
    validate_worker_agents(config, agents)?;
    let telegram_alerts = crate::alert_delivery::telegram_alert_sink(config).cloned();
    let alert_enabled = config.notifications.desktop
        || !config.notifications.webhooks.is_empty()
        || !config.notifications.commands.is_empty()
        || config.notifications.has_channel()
        || telegram_alerts.is_some();
    let alert_sender = Arc::new(Mutex::new(None::<AlertDeliverySender>));
    let problems = load_problems(config, &context.state_root, supervisor)?;
    let mut registrations = Vec::new();

    let alert_definition = worker_definition(
        "worker.alert-delivery",
        alert_enabled,
        false,
        &[],
        optional_worker_restart(),
    )?;
    let alert_config = config.notifications.clone();
    let alert_state_root = context.state_root.clone();
    let alert_registry = context.registry.clone();
    let alert_problems = Arc::clone(&problems);
    let alert_slot = Arc::clone(&alert_sender);
    // The notification pipeline's producers and sending run beside the
    // ledger in this service, on a device with a channel
    // (`docs/design/notifications.md`).
    let notify_enabled = crate::notify_worker::notify_worker_needed(config);
    // Presses on reminder buttons write to the vault under the per-vault
    // mutation permit, as the chat bot's do.
    let notify_gate = Arc::new(HostedWorkerGate::new(
        Arc::clone(scheduler),
        runtime.clone(),
        "worker.alert-delivery",
    ));
    registrations.push(ServiceRegistration::new(
        alert_definition,
        move |service| {
            let (sender, worker) = match spawn_alert_delivery(
                &alert_config,
                telegram_alerts.as_ref(),
                &alert_state_root,
                alert_registry.clone(),
                Arc::clone(&alert_problems),
                Arc::clone(service.stop()),
            ) {
                Ok(Some(delivery)) => delivery,
                Ok(None) => {
                    service.ready()?;
                    while !service.stop().wait_timeout(Duration::from_millis(50)) {}
                    return Ok(());
                }
                Err(error) if alert_config.desktop => {
                    eprintln!(
                        "level=warning event=notification_delivery_failed sink=ledger reason=startup_error; {error}"
                    );
                    spawn_best_effort_desktop_delivery(
                        Arc::clone(&alert_problems),
                        alert_registry.clone(),
                        Arc::clone(service.stop()),
                    )
                }
                Err(error) => return Err(error.to_string()),
            };
            *alert_slot
                .lock()
                .map_err(|_| "alert delivery sender lock is poisoned".to_string())? = Some(sender);
            let notify = if notify_enabled {
                let (registry, state_root, stop, gate) = (
                    alert_registry.clone(),
                    alert_state_root.clone(),
                    Arc::clone(service.stop()),
                    Arc::clone(&notify_gate),
                );
                Some(
                    std::thread::Builder::new()
                        .name("vulcan-notify".to_string())
                        .spawn(move || {
                            crate::notify_worker::run_notify_worker(
                                &registry,
                                &state_root,
                                Some(&gate),
                                &stop,
                            )
                        })
                        .map_err(|error| format!("notification worker: {error}"))?,
                )
            } else {
                None
            };
            service.ready()?;
            while !service.stop().wait_timeout(Duration::from_millis(50)) {}
            *alert_slot
                .lock()
                .map_err(|_| "alert delivery sender lock is poisoned".to_string())? = None;
            if let Some(notify) = notify {
                match notify.join() {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => eprintln!(
                        "level=warning event=notification_delivery_failed sink=notify; {error}"
                    ),
                    Err(_) => return Err("notification worker panicked".to_string()),
                }
            }
            worker
                .join()
                .map_err(|_| "alert delivery worker panicked".to_string())
        },
    ));

    let sync_dependencies = if alert_enabled {
        vec![service_id("worker.alert-delivery")?]
    } else {
        Vec::new()
    };
    let sync_definition = worker_definition(
        "worker.sync-executor",
        true,
        true,
        &sync_dependencies,
        RestartPolicy::Never,
    )?;
    let sync_registry = context.registry.clone();
    let sync_supervisor = Arc::clone(supervisor);
    let sync_state_store = Arc::clone(state_store);
    let sync_alert_sender = Arc::clone(&alert_sender);
    let verbosity = context.verbosity;
    let failure_log = vulcan_app::sync_failures::SyncFailureLog::in_state_root(&context.state_root);
    registrations.push(ServiceRegistration::new(sync_definition, move |service| {
        service.ready()?;
        let shared = SyncWorkerShared::new(Arc::clone(&problems), !alert_enabled);
        // Several executors, so one vault whose sync hangs (a Git process or
        // lock that never returns) holds up only itself: the supervisor never
        // runs two jobs of one vault at once.
        std::thread::scope(|threads| {
            let workers = (0..SYNC_EXECUTORS)
                .map(|index| {
                    let (registry, supervisor, state_store, shared) =
                        (&sync_registry, &sync_supervisor, &sync_state_store, &shared);
                    let (stop, alert_sender, failure_log) =
                        (service.stop(), &sync_alert_sender, &failure_log);
                    std::thread::Builder::new()
                        .name(format!("vulcan-sync-{index}"))
                        .spawn_scoped(threads, move || {
                            let result = run_job_worker(
                                registry,
                                supervisor,
                                state_store,
                                stop,
                                verbosity,
                                alert_sender,
                                failure_log,
                                shared,
                            );
                            if result.is_err() {
                                // One failed executor stops the others, as
                                // the single executor stopped the service.
                                stop.cancel();
                            }
                            result
                        })
                        .map_err(|error| error.to_string())
                })
                .collect::<Result<Vec<_>, _>>()?;
            let mut first_error = None;
            for worker in workers {
                let result = worker
                    .join()
                    .map_err(|_| "sync executor panicked".to_string())
                    .and_then(|result| result.map_err(|error| error.to_string()));
                if let Err(error) = result {
                    first_error.get_or_insert(error);
                }
            }
            first_error.map_or(Ok(()), Err)
        })
    }));

    let trigger_definition = worker_definition(
        "worker.sync-trigger",
        true,
        true,
        &[service_id("worker.sync-executor")?],
        RestartPolicy::Never,
    )?;
    let trigger_registry = context.registry.clone();
    let trigger_supervisor = Arc::clone(supervisor);
    let trigger_state_store = Arc::clone(state_store);
    let trigger_routed = routed_reads.clone();
    let trigger_health = watcher_health.clone();
    let auto_commit = crate::auto_commit_worker::AutoCommitContext {
        registry: Some(context.registry.clone()),
        gate: Some(Arc::new(HostedWorkerGate::new(
            Arc::clone(scheduler),
            runtime.clone(),
            "worker.auto-commit",
        ))),
        agent: agents.semantic.clone(),
        agent_unavailable: agents.semantic_unavailable.clone(),
        ..crate::auto_commit_worker::AutoCommitContext::default()
    };
    registrations.push(ServiceRegistration::new(
        trigger_definition,
        move |service| {
            service.ready()?;
            run_sync_trigger_runtime_with_stop(
                &trigger_registry,
                &trigger_supervisor,
                &trigger_state_store,
                &SyncTriggerRuntimeOptions::default(),
                service.stop(),
                &trigger_routed,
                &auto_commit,
                &trigger_health,
            )
            .map_err(|error| error.to_string())
        },
    ));

    let schedules_definition = worker_definition(
        "worker.schedules",
        true,
        false,
        &[],
        optional_worker_restart(),
    )?;
    let schedules_registry = context.registry.clone();
    let schedules_state_root = context.state_root.clone();
    let schedules_device = context.device_identity.device_id().ok().flatten();
    let schedules_gate = Arc::new(HostedWorkerGate::new(
        Arc::clone(scheduler),
        runtime.clone(),
        "worker.schedules",
    ));
    registrations.push(ServiceRegistration::new(
        schedules_definition,
        move |service| {
            service.ready()?;
            crate::scheduler::run_scheduler_service(
                &schedules_registry,
                &schedules_state_root,
                schedules_device.clone(),
                Some(&schedules_gate),
                service.stop(),
            )
        },
    ));

    let mut conflict_definition = worker_definition(
        "worker.conflict",
        config.conflict_worker.is_some() && agents.resolution.is_some(),
        false,
        &[service_id("worker.sync-executor")?],
        optional_worker_restart(),
    )?;
    if config.conflict_worker.is_some() {
        conflict_definition.disabled_reason = agents
            .resolution_unavailable
            .as_ref()
            .map(|reason| format!("resolution agent disabled: {reason}"));
    }
    let conflict_config = config.conflict_worker.clone();
    let conflict_registry = context.registry.clone();
    let conflict_supervisor = Arc::clone(supervisor);
    let conflict_state_root = context.state_root.clone();
    let conflict_gate =
        HostedWorkerGate::new(Arc::clone(scheduler), runtime.clone(), "worker.conflict");
    let resolution_agent = agents.resolution.clone();
    registrations.push(ServiceRegistration::new(
        conflict_definition,
        move |service| {
            let config = conflict_config
                .as_ref()
                .ok_or_else(|| "conflict worker is not configured".to_string())?;
            let agent = resolution_agent
                .as_deref()
                .ok_or_else(|| "conflict worker agent is unavailable".to_string())?;
            service.ready()?;
            run_conflict_worker(
                config,
                &conflict_registry,
                &conflict_supervisor,
                &conflict_state_root,
                agent,
                &conflict_gate,
                service.stop(),
            )
        },
    ));

    registrations.push(telegram_bot_registration(
        context,
        config,
        runtime,
        scheduler,
        routed_reads,
    )?);

    let hub_definition = worker_definition(
        "worker.hub-delivery",
        crate::hub_delivery::hub_delivery_needed(config),
        false,
        &[],
        optional_worker_restart(),
    )?;
    let hub_registry = context.registry.clone();
    let hub_state_root = context.state_root.clone();
    registrations.push(ServiceRegistration::new(hub_definition, move |service| {
        service.ready()?;
        crate::hub_delivery::run_hub_delivery(&hub_registry, &hub_state_root, service.stop())
    }));

    // Calendar and contact sources: adaptive polling and webhook triggers.
    // Idle without sources, so it is always registered; it refreshes only
    // this device's replicas.
    let sources_definition = worker_definition(
        "worker.source-watcher",
        true,
        false,
        &[],
        optional_worker_restart(),
    )?;
    let sources_registry = context.registry.clone();
    let watch_triggers = Arc::clone(source_triggers);
    let sources_health = watcher_health.clone();
    registrations.push(ServiceRegistration::new(
        sources_definition,
        move |service| {
            service.ready()?;
            crate::source_watcher::run_source_watcher(
                &sources_registry,
                &watch_triggers,
                &sources_health,
                crate::source_watcher::route_refresher(),
                service.stop(),
            )
        },
    ));

    // JMAP push for CalDAV and CardDAV sources: a wake-up signal for the
    // source watcher. Idle unless a route sets `push = "auto"` or `"jmap"`.
    let push_definition = worker_definition(
        "worker.jmap-push",
        true,
        false,
        &[service_id("worker.source-watcher")?],
        optional_worker_restart(),
    )?;
    let push_registry = context.registry.clone();
    let push_triggers = Arc::clone(source_triggers);
    let push_health = watcher_health.clone();
    let push_runtime = runtime.clone();
    registrations.push(ServiceRegistration::new(push_definition, move |service| {
        service.ready()?;
        crate::jmap_push::run_jmap_push(
            &push_registry,
            &push_triggers,
            &push_health,
            &push_runtime,
            service.stop(),
        )
    }));

    Ok(registrations)
}

/// The chat bot: enabled once `[bot.telegram]` is configured and its token
/// variable is set (`docs/specs/chat-bot.md`).
fn telegram_bot_registration(
    context: &DaemonProcessContext,
    config: &crate::registry::DaemonConfig,
    runtime: &tokio::runtime::Handle,
    scheduler: &Arc<MutationScheduler>,
    routed_reads: &crate::routed_reads::RoutedReadRegistry,
) -> Result<ServiceRegistration, DaemonProcessError> {
    let telegram = config.bot.telegram.clone();
    let routed_reads = routed_reads.clone();
    let token_set = telegram
        .as_ref()
        .and_then(crate::telegram_bot::telegram_bot_token)
        .is_some();
    let mut definition = worker_definition(
        "worker.telegram-bot",
        token_set,
        false,
        &[],
        optional_worker_restart(),
    )?;
    if let Some(telegram) = telegram.as_ref().filter(|_| !token_set) {
        definition.disabled_reason = Some(format!("{} is not set", telegram.token_env));
    }
    let registry = context.registry.clone();
    let state_root = context.state_root.clone();
    let gate = HostedWorkerGate::new(
        Arc::clone(scheduler),
        runtime.clone(),
        "worker.telegram-bot",
    );
    Ok(ServiceRegistration::new(definition, move |service| {
        let telegram = telegram
            .as_ref()
            .ok_or_else(|| "the Telegram bot is not configured".to_string())?;
        let token = crate::telegram_bot::telegram_bot_token(telegram)
            .ok_or_else(|| format!("{} is not set", telegram.token_env))?;
        service.ready()?;
        crate::telegram_bot::run_telegram_bot(
            telegram,
            token,
            &registry,
            &state_root,
            Some(&gate),
            Some(&routed_reads),
            service.stop(),
        )
    }))
}

fn service_id(value: &str) -> Result<ServiceId, DaemonProcessError> {
    ServiceId::parse(value)
        .map_err(HostRuntimeError::from)
        .map_err(DaemonProcessError::from)
}

fn worker_definition(
    id: &str,
    enabled: bool,
    required: bool,
    dependencies: &[ServiceId],
    restart: RestartPolicy,
) -> Result<ServiceDefinition, DaemonProcessError> {
    Ok(ServiceDefinition {
        id: service_id(id)?,
        service_kind: "worker".to_string(),
        scope: ServiceScope::Global,
        enabled,
        required,
        dependencies: dependencies.to_vec(),
        restart,
        disabled_reason: None,
    })
}

const fn optional_worker_restart() -> RestartPolicy {
    RestartPolicy::BoundedOnFailure {
        max_restarts: 3,
        initial_backoff_ms: 1_000,
        max_backoff_ms: 30_000,
    }
}

/// A worker configured without any agent is a configuration error. A worker
/// whose agent is configured but unavailable on this device is disabled
/// instead, with its reason reported in the service status.
fn validate_worker_agents(
    config: &crate::registry::DaemonConfig,
    agents: &DaemonAgents,
) -> Result<(), DaemonProcessError> {
    if config.conflict_worker.is_some()
        && agents.resolution.is_none()
        && agents.resolution_unavailable.is_none()
    {
        return Err(DaemonProcessError::Configuration(
            "the conflict worker requires a configured resolution agent".to_string(),
        ));
    }
    Ok(())
}

fn configured_agents(
    config: &crate::registry::DaemonConfig,
) -> Result<DaemonAgents, DaemonProcessError> {
    #[cfg(feature = "web")]
    {
        let mut agents = DaemonAgents::default();
        if let Some(agent) = &config.resolution_agent {
            match configured_api_key(agent)? {
                Ok(api_key) => {
                    agents.resolution = Some(Arc::new(
                        CompanionResolutionAgent::openai_compatible(
                            agent.base_url.clone(),
                            agent.model.clone(),
                            api_key,
                        )
                        .map_err(|error| DaemonProcessError::Configuration(error.to_string()))?,
                    ));
                }
                Err(reason) => agents.resolution_unavailable = Some(reason),
            }
        }
        if let Some(agent) = &config.semantic_agent {
            match configured_api_key(agent)? {
                Ok(api_key) => {
                    agents.semantic = Some(Arc::new(
                        CompanionSemanticAgent::openai_compatible(
                            agent.base_url.clone(),
                            agent.model.clone(),
                            api_key,
                        )
                        .map_err(|error| DaemonProcessError::Configuration(error.to_string()))?,
                    ));
                }
                Err(reason) => agents.semantic_unavailable = Some(reason),
            }
        }
        Ok(agents)
    }
    #[cfg(not(feature = "web"))]
    {
        if config.resolution_agent.is_some() || config.semantic_agent.is_some() {
            return Err(DaemonProcessError::Configuration(
                "daemon agent providers require Vulcan's `web` feature".to_string(),
            ));
        }
        Ok(DaemonAgents::default())
    }
}

/// Resolves an agent's credential. An unset variable makes the agent
/// unavailable (the inner `Err` carries the reason); a variable that is set
/// but unreadable is still a configuration error.
#[cfg(feature = "web")]
fn configured_api_key(
    agent: &DaemonAgentConfig,
) -> Result<Result<Option<String>, String>, DaemonProcessError> {
    let Some(name) = agent.api_key_env.as_deref() else {
        return Ok(Ok(None));
    };
    match std::env::var(name) {
        Ok(value) => Ok(Ok(Some(value))),
        Err(std::env::VarError::NotPresent) => Ok(Err(format!("{name} is not set"))),
        Err(error) => Err(DaemonProcessError::Configuration(format!(
            "daemon agent credential environment variable `{name}` is unavailable: {error}"
        ))),
    }
}

async fn wait_for_daemon_shutdown(
    stop: Arc<ShutdownSignal>,
    ingress_stop: Arc<ShutdownSignal>,
    runtime_path: PathBuf,
    pid: u32,
) -> bool {
    tokio::select! {
        () = stop.requested() => {
            ingress_stop.cancel();
            !stop.is_cancelled()
        }
        () = wait_for_termination_signal() => {
            let graceful = stop.begin_shutdown();
            ingress_stop.cancel();
            graceful
        }
        () = wait_until_orphaned(runtime_path, pid, ORPHAN_CHECK_INTERVAL) => {
            eprintln!(
                "daemon runtime record was removed or now names another process; this daemon is orphaned and stops"
            );
            ingress_stop.cancel();
            stop.cancel();
            // Its state is gone, so there is nothing to synchronize from.
            false
        }
    }
}

/// How often a running daemon checks that its runtime record still names it.
const ORPHAN_CHECK_INTERVAL: Duration = Duration::from_secs(30);

/// Resolves once the runtime record at `path` is gone or names a process
/// other than `pid`: the daemon's state directory was deleted (as a test's
/// temporary directory is) or another daemon took over. Read errors other
/// than absence are not proof, so they wait for the next check.
async fn wait_until_orphaned(path: PathBuf, pid: u32, interval: Duration) {
    loop {
        tokio::time::sleep(interval).await;
        let check = path.clone();
        let orphaned = tokio::task::spawn_blocking(move || match read_runtime_record(&check) {
            Ok(None) => true,
            Ok(Some(record)) => record.pid != pid,
            Err(_) => false,
        })
        .await
        .unwrap_or(false);
        if orphaned {
            return;
        }
    }
}

fn graceful_shutdown_services() -> Result<BTreeSet<ServiceId>, DaemonProcessError> {
    [
        "listener.companion",
        "worker.sync-trigger",
        "worker.conflict",
        "worker.telegram-bot",
        "worker.hub-delivery",
    ]
    .into_iter()
    .map(service_id)
    .collect()
}

#[cfg(unix)]
async fn wait_for_termination_signal() {
    use tokio::signal::unix::{signal, SignalKind};

    let mut terminate = signal(SignalKind::terminate()).expect("install SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate.recv() => {}
    }
}

#[cfg(windows)]
async fn wait_for_termination_signal() {
    let mut shutdown = tokio::signal::windows::ctrl_shutdown().expect("install shutdown handler");
    let mut close = tokio::signal::windows::ctrl_close().expect("install close handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = shutdown.recv() => {}
        _ = close.recv() => {}
    }
}

#[cfg(not(any(unix, windows)))]
async fn wait_for_termination_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

/// Sync jobs that run at once, each for a different vault.
const SYNC_EXECUTORS: usize = 3;

/// Loads `problems.json` (or seeds it from the retained jobs), dropping
/// the problems of wikis no longer registered.
fn load_problems(
    config: &crate::registry::DaemonConfig,
    state_root: &Path,
    supervisor: &SyncSupervisor,
) -> Result<SharedProblems, DaemonProcessError> {
    let retained = supervisor.list()?;
    let registered = config
        .vaults
        .iter()
        .map(|registration| registration.id.to_string())
        .collect();
    Ok(Arc::new(Mutex::new(ProblemTracker::load(
        state_root,
        NoticePolicy::from_config(&config.notifications),
        vulcan_app::hub::local_device_name(),
        &retained,
        Some(&registered),
        unix_now_ms(),
    ))))
}

fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

/// What the sync executors share, so problems and branch diagnostics stay
/// per vault whichever executor ran its last job.
struct SyncWorkerShared {
    problems: SharedProblems,
    /// With no sink configured, a notice is only logged, and counts as
    /// given so it is logged once.
    log_only: bool,
    branch_diagnostics: Mutex<BTreeMap<String, String>>,
}

impl SyncWorkerShared {
    fn new(problems: SharedProblems, log_only: bool) -> Self {
        Self {
            problems,
            log_only,
            branch_diagnostics: Mutex::new(BTreeMap::new()),
        }
    }

    /// Takes one finished job into the problems and records the notices it
    /// makes due.
    fn observe(
        &self,
        execution: &crate::sync::DaemonSyncExecution,
        alert_sender: &Mutex<Option<AlertDeliverySender>>,
    ) -> Result<(), DaemonProcessError> {
        let mirrors = vulcan_app::sync::check_mirror_config(&vulcan_core::VaultPaths::new(
            &execution.job.job.vault,
        ));
        let now = unix_now_ms();
        let mut problems = self.problems.lock().map_err(|_| {
            DaemonProcessError::Configuration("sync problem state is poisoned".into())
        })?;
        let notices = problems.observe(execution, mirrors.as_ref(), now);
        let sender = alert_sender.lock().ok().and_then(|sender| sender.clone());
        if self.log_only {
            // No delivery worker ticks, so release what is due here: network
            // notices, expiries, and reminders, each logged once.
            let mut notices = notices;
            notices.extend(problems.due(now));
            for notice in notices {
                eprintln!("{}", notice.alert.log_line());
                problems.commit(&notice, now);
            }
        } else {
            crate::alert_delivery::record_notices(&mut problems, notices, sender.as_ref(), now);
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)] // The executor's whole context, passed from one place.
fn run_job_worker(
    registry: &WikiRegistry,
    supervisor: &SyncSupervisor,
    state_store: &SyncStateStore,
    stop: &ShutdownSignal,
    verbosity: Verbosity,
    alert_sender: &Mutex<Option<AlertDeliverySender>>,
    failure_log: &vulcan_app::sync_failures::SyncFailureLog,
    shared: &SyncWorkerShared,
) -> Result<(), DaemonProcessError> {
    let engine = vulcan_sync::GitCliEngine::default();
    while !stop.is_cancelled() {
        match execute_next_sync_job_with_state_store_and_engine(
            supervisor,
            registry,
            &GitSyncOptions::default(),
            state_store,
            &engine,
        )? {
            Some(execution) => {
                if verbosity.is_verbose() {
                    eprintln!("{}", format_sync_execution(&execution));
                }
                if enqueue_busy_recovery(supervisor, &execution)? {
                    // The retried busy failure counts as a cycle, but cannot
                    // meet the time rule by itself.
                    shared.observe(&execution, alert_sender)?;
                    continue;
                }
                // Every job needing attention is logged with its error text,
                // including repeats that make no new notice.
                if crate::alerts::SyncAlert::from_execution(&execution).is_some() {
                    if let Err(error) =
                        failure_log.record(&crate::alerts::failure_record(&execution.job.job))
                    {
                        eprintln!(
                            "level=warning event=sync_failure_log_failed path={}; {error}",
                            failure_log.path().display()
                        );
                    }
                }
                shared.observe(&execution, alert_sender)?;
                if let Some(line) = next_branch_diagnostic(
                    execution.job.job.wiki_id.as_deref(),
                    execution
                        .report
                        .as_ref()
                        .and_then(|report| report.sync.branch.as_ref()),
                    &mut *shared.branch_diagnostics.lock().map_err(|_| {
                        DaemonProcessError::Configuration(
                            "sync branch diagnostics are poisoned".into(),
                        )
                    })?,
                ) {
                    eprintln!("{line}");
                }
                if let Some(warning) = execution.report.as_ref().and_then(|report| {
                    vulcan_app::sync::device_backup_warning(report.sync.device_backup.as_ref())
                }) {
                    eprintln!(
                        "level=warning event=device_backup_bridged wiki={}; {warning}",
                        execution
                            .job
                            .job
                            .wiki_id
                            .as_deref()
                            .unwrap_or("<unregistered>")
                    );
                }
            }
            None => supervisor.wait_for_work(stop)?,
        }
    }
    Ok(())
}

/// Gives one transient repository-lock failure an immediate supervised
/// recovery cycle. The first failure is not alerted because the recovery is
/// already durable; a second busy failure carries the `Recovery` trigger and
/// is surfaced normally instead of spinning forever.
fn enqueue_busy_recovery(
    supervisor: &SyncSupervisor,
    execution: &crate::sync::DaemonSyncExecution,
) -> Result<bool, SupervisorError> {
    let retryable_busy = execution.job.job.state == SyncJobState::Failed
        && execution
            .job
            .job
            .error
            .as_ref()
            .is_some_and(|error| error.retryable && error.category == SyncErrorCategory::Busy)
        && !execution.job.triggers.contains(&SyncJobTrigger::Recovery);
    if !retryable_busy {
        return Ok(false);
    }
    let Some(wiki_id) = execution.job.job.wiki_id.as_deref() else {
        return Ok(false);
    };
    supervisor.enqueue(wiki_id, &execution.job.job.vault, SyncJobTrigger::Recovery)?;
    Ok(true)
}

/// Returns a branch lane failure the first time it appears per wiki, so a
/// persistently failing pull strategy or push does not rely on --verbose to
/// be noticed, without repeating every cycle. Clears when the lane recovers.
fn next_branch_diagnostic(
    wiki_id: Option<&str>,
    branch: Option<&GitBranchSync>,
    last: &mut BTreeMap<String, String>,
) -> Option<String> {
    let wiki = wiki_id.unwrap_or("<unregistered>").to_string();
    let diagnostic = branch.and_then(|lane| format_branch_diagnostic(wiki_id, lane));
    if let Some(line) = diagnostic {
        if last.get(&wiki) == Some(&line) {
            return None;
        }
        last.insert(wiki, line.clone());
        return Some(line);
    }
    last.remove(&wiki);
    None
}

/// The runtime record of a daemon that answers an authenticated probe, or
/// `None`. Unlike [`daemon_status`] this does not read the registry, so it
/// never stores identities for new declarations (`daemon plan` is
/// read-only).
#[must_use]
pub fn running_daemon(context: &DaemonProcessContext) -> Option<DaemonRuntimeRecord> {
    let record = read_runtime_record(&context.runtime_path()).ok()??;
    authenticated_request(context, &record, "GET", "/capabilities")
        .ok()
        .map(|_| record)
}

pub fn daemon_status(
    context: &DaemonProcessContext,
) -> Result<DaemonStatusReport, DaemonProcessError> {
    let runtime = read_runtime_record(&context.runtime_path())?;
    let registered_wikis = context.registry.list(None)?;
    let state_store = context.sync_state_store();
    let services =
        load_host_status(&context.host_status_path())?.map_or_default(|report| report.services);
    let (running, capability_probe_error) = runtime.as_ref().map_or((false, None), |record| {
        match authenticated_request(context, record, "GET", "/capabilities") {
            Ok(_) => (true, None),
            Err(error) => (false, Some(error.to_string())),
        }
    });
    // Job progress lives only in the running daemon's memory, so ask it. The
    // on-disk ledger is read only when the daemon is down (no job can be
    // running then) or does not answer.
    let mut ledger = None;
    let wiki_statuses = registered_wikis
        .iter()
        .map(|wiki| {
            let live = runtime.as_ref().filter(|_| running).and_then(|record| {
                live_wiki_sync_status(context, record, wiki.registration.id.as_str()).ok()
            });
            let sync = match live {
                Some(status) => Ok(status),
                None => match &ledger {
                    Some(supervisor) => Ok(supervisor),
                    None => SyncSupervisor::inspect_at(state_store.root().join("daemon/jobs.json"))
                        .map(|supervisor| &*ledger.insert(supervisor)),
                }
                .map_err(|error| error.to_string())
                .and_then(|supervisor| {
                    wiki_sync_status(
                        &context.registry,
                        supervisor,
                        &state_store,
                        &wiki.registration.id,
                    )
                    .map_err(|error| error.to_string())
                }),
            };
            let (sync, sync_error) = match sync {
                Ok(status) => (Some(status), None),
                Err(error) => (None, Some(error)),
            };
            let cache = if wiki.registration.capabilities().markdown_index {
                load_scan_completion(&scan_status_path(
                    state_store.root(),
                    wiki.registration.registration_id,
                ))
                .map_or_else(ScanCompletion::inspection_error, |status| {
                    status.unwrap_or_else(ScanCompletion::unknown)
                })
            } else {
                ScanCompletion::disabled()
            };
            DaemonWikiOperationalStatus {
                wiki_id: wiki.registration.id.as_str().to_string(),
                path: wiki.registration.path.clone(),
                sync,
                sync_error,
                cache,
            }
        })
        .collect();
    Ok(DaemonStatusReport {
        version: DAEMON_RUNTIME_VERSION,
        running,
        capability_probe_error,
        uptime_ms: running.then(|| {
            runtime
                .as_ref()
                .and_then(|record| {
                    unix_time_ms()
                        .ok()
                        .map(|now| now.saturating_sub(record.started_unix_ms))
                })
                .unwrap_or_default()
        }),
        runtime,
        registered_wikis,
        wiki_statuses,
        services,
        service: None,
    })
}

pub fn request_daemon_shutdown(
    context: &DaemonProcessContext,
) -> Result<DaemonStatusReport, DaemonProcessError> {
    let record = read_runtime_record(&context.runtime_path())?.ok_or_else(|| {
        DaemonProcessError::Configuration("the Vulcan daemon is not running".to_string())
    })?;
    authenticated_request(context, &record, "POST", "/shutdown")?;
    wait_for_daemon_exit(&context.lock_path(), SHUTDOWN_WAIT)?;
    daemon_status(context)
}

/// How long `daemon stop` waits for the daemon to let go of its process lock.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(35);

/// Waits until no process holds the daemon's process lock, which the daemon
/// keeps until after it removed its runtime record, and the system releases
/// when the process exits. Returns whether that happened within `within`.
/// Polling the runtime record instead raced its removal: Windows refuses to
/// open a file whose deletion is pending, so `daemon stop` failed with
/// "Access is denied".
fn wait_for_daemon_exit(lock_path: &Path, within: Duration) -> Result<bool, DaemonProcessError> {
    let lock = match OpenOptions::new().read(true).write(true).open(lock_path) {
        Ok(lock) => lock,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error.into()),
    };
    let deadline = std::time::Instant::now() + within;
    loop {
        match lock.try_lock_exclusive() {
            Ok(()) => {
                let _ = fs2::FileExt::unlock(&lock);
                return Ok(true);
            }
            Err(error) if error.kind() == fs2::lock_contended_error().kind() => {}
            Err(error) => return Err(error.into()),
        }
        if std::time::Instant::now() >= deadline {
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// One wiki's sync status now: from the running daemon, which knows its
/// jobs' progress, else from the job ledger it left on disk.
pub(crate) fn wiki_sync_status_now(
    context: &DaemonProcessContext,
    wiki_id: &crate::registry::WikiId,
) -> Result<DaemonWikiSyncStatus, String> {
    if let Some(record) = read_runtime_record(&context.runtime_path()).ok().flatten() {
        if let Ok(status) = live_wiki_sync_status(context, &record, wiki_id.as_str()) {
            return Ok(status);
        }
    }
    let state_store = context.sync_state_store();
    let ledger = SyncSupervisor::inspect_at(state_store.root().join("daemon/jobs.json"))
        .map_err(|error| error.to_string())?;
    wiki_sync_status(&context.registry, &ledger, &state_store, wiki_id)
        .map_err(|error| error.to_string())
}

/// Reads one wiki's sync status, including live job progress, from the
/// running daemon.
/// The running daemon's `GET /health` report: each vault's watcher
/// components and cache state, which live only in its memory.
pub fn live_daemon_health(
    context: &DaemonProcessContext,
    record: &DaemonRuntimeRecord,
) -> Result<serde_json::Value, DaemonProcessError> {
    let body = authenticated_request(context, record, "GET", "/health")?;
    serde_json::from_slice(&body).map_err(|error| {
        DaemonProcessError::Configuration(format!(
            "daemon returned an invalid health report: {error}"
        ))
    })
}

fn live_wiki_sync_status(
    context: &DaemonProcessContext,
    record: &DaemonRuntimeRecord,
    wiki_id: &str,
) -> Result<DaemonWikiSyncStatus, DaemonProcessError> {
    let body = authenticated_request(context, record, "GET", &format!("/{wiki_id}/sync/status"))?;
    serde_json::from_slice(&body).map_err(|error| {
        DaemonProcessError::Configuration(format!(
            "daemon returned an invalid sync status: {error}"
        ))
    })
}

fn authenticated_request(
    context: &DaemonProcessContext,
    record: &DaemonRuntimeRecord,
    method: &str,
    path: &str,
) -> Result<Vec<u8>, DaemonProcessError> {
    let credential = CompanionCredentialStore::at(&context.state_root).load()?;
    if credential.id != record.credential_id {
        return Err(DaemonProcessError::Configuration(
            "daemon runtime credential identity does not match device state".to_string(),
        ));
    }
    send_http_request(record.bind, &credential, method, path)
}

/// Sends one authenticated request and returns the response body. The daemon
/// answers with `Content-Length` bodies; other framings are rejected.
fn send_http_request(
    bind: SocketAddr,
    credential: &CompanionCredential,
    method: &str,
    path: &str,
) -> Result<Vec<u8>, DaemonProcessError> {
    let mut stream = TcpStream::connect_timeout(&bind, Duration::from_millis(500))?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {bind}\r\nAuthorization: Bearer {}\r\nVulcan-Protocol-Version: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        credential.token
    )?;
    let mut response = Vec::new();
    stream
        .take((HTTP_RESPONSE_LIMIT + 1) as u64)
        .read_to_end(&mut response)?;
    if response.len() > HTTP_RESPONSE_LIMIT {
        return Err(DaemonProcessError::Configuration(
            "daemon HTTP response exceeded its byte limit".to_string(),
        ));
    }
    let status = response
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    if !status.starts_with(b"HTTP/1.1 2") {
        return Err(DaemonProcessError::Configuration(format!(
            "daemon HTTP request failed: {}",
            String::from_utf8_lossy(status).trim()
        )));
    }
    let header_end = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| {
            DaemonProcessError::Configuration("daemon HTTP response has no header end".to_string())
        })?;
    let headers = String::from_utf8_lossy(&response[..header_end]).to_ascii_lowercase();
    if headers.contains("transfer-encoding:") {
        return Err(DaemonProcessError::Configuration(
            "daemon HTTP response uses an unsupported transfer encoding".to_string(),
        ));
    }
    Ok(response[header_end + 4..].to_vec())
}

/// Responses to routed reads carry full note records.
const ROUTED_RESPONSE_LIMIT: usize = 256 * 1024 * 1024;
/// Covers the daemon's index barrier and the read itself.
const ROUTED_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Why a routed read was not answered by the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutedClientError {
    /// No daemon runtime record: the daemon is not running.
    NotRunning,
    /// The daemon does not have the vault registered.
    NotRegistered,
    /// The daemon cannot answer as direct execution would; run directly.
    Unavailable(String),
    /// The read fails as running it directly would.
    Failed(String),
    /// The request did not complete (connection, protocol, or timeout).
    Transport(String),
}

impl std::fmt::Display for RoutedClientError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRunning => formatter.write_str("the Vulcan daemon is not running"),
            Self::NotRegistered => {
                formatter.write_str("the vault is not registered with the Vulcan daemon")
            }
            Self::Unavailable(reason) => write!(formatter, "the daemon cannot answer: {reason}"),
            Self::Failed(message) => formatter.write_str(message),
            Self::Transport(error) => write!(formatter, "the daemon request failed: {error}"),
        }
    }
}

impl std::error::Error for RoutedClientError {}

/// Ask the running daemon to answer `query` for the vault at `vault_root`.
/// Costs one file check when no daemon runs.
pub fn request_routed_query(
    context: &DaemonProcessContext,
    vault_root: &Path,
    query: &crate::routed_reads::RoutedQuery,
) -> Result<vulcan_app::routed::wire::QueryReportWire, RoutedClientError> {
    request_routed(context, vault_root, "query", query)
}

/// Ask the running daemon to answer a DQL query for the vault at
/// `vault_root`. Costs one file check when no daemon runs.
pub fn request_routed_dql(
    context: &DaemonProcessContext,
    vault_root: &Path,
    dql: &crate::routed_reads::RoutedDql,
) -> Result<vulcan_core::dql::DqlQueryResult, RoutedClientError> {
    request_routed(context, vault_root, "dql", dql)
}

/// Ask the running daemon to answer `tasks query` for the vault at
/// `vault_root`. Costs one file check when no daemon runs.
pub fn request_routed_tasks_query(
    context: &DaemonProcessContext,
    vault_root: &Path,
    query: &crate::routed_reads::RoutedTasksQuery,
) -> Result<vulcan_core::tasks::TasksQueryResult, RoutedClientError> {
    request_routed(context, vault_root, "tasks-query", query)
}

/// Ask the running daemon for a whole-graph report for the vault at
/// `vault_root`. Costs one file check when no daemon runs.
pub fn request_routed_graph(
    context: &DaemonProcessContext,
    vault_root: &Path,
    graph: &crate::routed_reads::RoutedGraph,
) -> Result<vulcan_app::routed::graph::GraphAnswer, RoutedClientError> {
    request_routed(context, vault_root, "graph", graph)
}

/// Ask the running daemon to answer `ls` for the vault at `vault_root`.
/// Costs one file check when no daemon runs.
pub fn request_routed_ls(
    context: &DaemonProcessContext,
    vault_root: &Path,
    ls: &crate::routed_reads::RoutedLs,
) -> Result<vulcan_app::routed::ls::LsWire, RoutedClientError> {
    request_routed(context, vault_root, "ls", ls)
}

/// Ask the running daemon to answer a keyword `search` for the vault at
/// `vault_root`. Costs one file check when no daemon runs.
pub fn request_routed_note_read(
    context: &DaemonProcessContext,
    vault_root: &Path,
    read: &crate::routed_reads::RoutedNoteRead,
) -> Result<vulcan_app::routed::note::NoteReadAnswer, RoutedClientError> {
    request_routed(context, vault_root, "note", read)
}

pub fn request_routed_search(
    context: &DaemonProcessContext,
    vault_root: &Path,
    search: &crate::routed_reads::RoutedSearch,
) -> Result<vulcan_core::search::SearchReport, RoutedClientError> {
    request_routed(context, vault_root, "search", search)
}

/// The running daemon's record, the id it serves the vault at `vault_root`
/// under, and the companion credential to reach it with.
fn daemon_vault(
    context: &DaemonProcessContext,
    vault_root: &Path,
) -> Result<(DaemonRuntimeRecord, String, CompanionCredential), RoutedClientError> {
    let transport = |error: DaemonProcessError| RoutedClientError::Transport(error.to_string());
    let record = read_runtime_record(&context.runtime_path())
        .map_err(transport)?
        .ok_or(RoutedClientError::NotRunning)?;
    let canonical = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let vault = canonical(vault_root);
    let wiki_id = context
        .registry
        .list(None)
        .map_err(|error| RoutedClientError::Transport(error.to_string()))?
        .into_iter()
        .find(|status| canonical(&status.registration.path) == vault)
        .map(|status| status.registration.id.as_str().to_string())
        .ok_or(RoutedClientError::NotRegistered)?;
    let credential = CompanionCredentialStore::at(&context.state_root)
        .load()
        .map_err(|error| RoutedClientError::Transport(error.to_string()))?;
    if credential.id != record.credential_id {
        return Err(RoutedClientError::Transport(
            "daemon runtime credential identity does not match device state".to_string(),
        ));
    }
    Ok((record, wiki_id, credential))
}

/// Ask the running daemon to hold a live HedgeDoc session for the vault at
/// `vault_root` (`POST /{id}/integrations/hedgedoc/sessions`): `request` is
/// `{note, route?, profile?, duration_seconds?}`. Answers the started
/// session, or the daemon's refusal as `Failed`.
pub fn request_hedgedoc_share(
    context: &DaemonProcessContext,
    vault_root: &Path,
    request: &serde_json::Value,
) -> Result<serde_json::Value, RoutedClientError> {
    let (record, wiki_id, credential) = daemon_vault(context, vault_root)?;
    let body = serde_json::to_vec(request)
        .map_err(|error| RoutedClientError::Transport(error.to_string()))?;
    let (status, response) = send_http_json(
        record.bind,
        &credential,
        &format!("/{wiki_id}/integrations/hedgedoc/sessions"),
        &[],
        &body,
    )
    .map_err(|error| RoutedClientError::Transport(error.to_string()))?;
    let answer: serde_json::Value = serde_json::from_slice(&response)
        .map_err(|error| RoutedClientError::Transport(error.to_string()))?;
    if status == 201 {
        Ok(answer)
    } else {
        Err(RoutedClientError::Failed(
            answer["detail"]
                .as_str()
                .map_or_else(|| answer.to_string(), str::to_string),
        ))
    }
}

/// POST `request` to the daemon's `/{id}/ops/{operation}` for the vault at
/// `vault_root` and decode its answer.
fn request_routed<R, T>(
    context: &DaemonProcessContext,
    vault_root: &Path,
    operation: &str,
    request: &R,
) -> Result<T, RoutedClientError>
where
    R: serde::Serialize,
    T: serde::de::DeserializeOwned,
{
    let transport = |error: DaemonProcessError| RoutedClientError::Transport(error.to_string());
    let (record, wiki_id, credential) = daemon_vault(context, vault_root)?;
    let body = serde_json::to_vec(request)
        .map_err(|error| RoutedClientError::Transport(error.to_string()))?;
    let (status, response) = send_http_json(
        record.bind,
        &credential,
        &format!("/{wiki_id}/ops/{operation}"),
        &[],
        &body,
    )
    .map_err(transport)?;
    let decline = |response: &[u8]| {
        use crate::routed_reads::RoutedReadError;
        match serde_json::from_slice::<RoutedReadError>(response) {
            Ok(RoutedReadError::Unavailable(message) | RoutedReadError::Failed(message)) => message,
            Err(error) => error.to_string(),
        }
    };
    match status {
        200 => serde_json::from_slice(&response)
            .map_err(|error| RoutedClientError::Transport(error.to_string())),
        503 => Err(RoutedClientError::Unavailable(decline(&response))),
        422 => Err(RoutedClientError::Failed(decline(&response))),
        status => Err(RoutedClientError::Transport(format!(
            "unexpected status {status}: {}",
            String::from_utf8_lossy(&response)
        ))),
    }
}

/// Why the daemon did not queue a sync selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueuedSyncError {
    /// No daemon runtime record: the daemon is not running.
    NotRunning,
    /// The daemon refused the selection, such as an unknown wiki or an empty
    /// group; nothing was queued.
    Rejected(String),
    /// The request did not complete. The jobs may or may not be queued;
    /// repeating the request with the same idempotency key settles it.
    Transport(String),
}

impl std::fmt::Display for QueuedSyncError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRunning => formatter.write_str("the Vulcan daemon is not running"),
            Self::Rejected(detail) => write!(formatter, "the daemon refused the sync: {detail}"),
            Self::Transport(error) => write!(formatter, "the daemon request failed: {error}"),
        }
    }
}

impl std::error::Error for QueuedSyncError {}

/// Ask the running daemon to queue one retained sync job per wiki in
/// `selection`, grouped under one aggregate job, and return without waiting
/// for them. Nothing runs in this process. The daemon records
/// `idempotency_key`, so repeating a request returns the jobs it queued.
pub fn request_queued_sync(
    context: &DaemonProcessContext,
    selection: &crate::companion::SyncSelectionRequest,
    idempotency_key: &str,
) -> Result<crate::supervisor::IdempotentEnqueueAggregateSyncReport, QueuedSyncError> {
    let transport = |error: DaemonProcessError| QueuedSyncError::Transport(error.to_string());
    let record = read_runtime_record(&context.runtime_path())
        .map_err(transport)?
        .ok_or(QueuedSyncError::NotRunning)?;
    let credential = CompanionCredentialStore::at(&context.state_root)
        .load()
        .map_err(|error| QueuedSyncError::Transport(error.to_string()))?;
    if credential.id != record.credential_id {
        return Err(QueuedSyncError::Transport(
            "daemon runtime credential identity does not match device state".to_string(),
        ));
    }
    let body = serde_json::to_vec(selection)
        .map_err(|error| QueuedSyncError::Transport(error.to_string()))?;
    let (status, response) = send_http_json(
        record.bind,
        &credential,
        "/sync",
        &[(crate::http::IDEMPOTENCY_KEY_HEADER, idempotency_key)],
        &body,
    )
    .map_err(transport)?;
    match status {
        200..=299 => serde_json::from_slice(&response)
            .map_err(|error| QueuedSyncError::Transport(error.to_string())),
        400..=499 => Err(QueuedSyncError::Rejected(
            serde_json::from_slice::<serde_json::Value>(&response)
                .ok()
                .and_then(|error| error["detail"].as_str().map(str::to_string))
                .unwrap_or_else(|| String::from_utf8_lossy(&response).into_owned()),
        )),
        status => Err(QueuedSyncError::Transport(format!(
            "unexpected status {status}: {}",
            String::from_utf8_lossy(&response)
        ))),
    }
}

/// Tell the running daemon that someone is about to use `wiki_id`: it
/// queues an automatic sync unless one is queued, running, or recent, and
/// returns at once. Safe to repeat; nothing runs in this process.
pub fn request_wiki_activity(
    context: &DaemonProcessContext,
    wiki_id: &str,
) -> Result<crate::companion::WikiActivityReport, QueuedSyncError> {
    daemon_json(context, "POST", &format!("/{wiki_id}/sync/activity"))
}

/// Read one retained sync job from the running daemon.
pub fn request_sync_job(
    context: &DaemonProcessContext,
    job_id: &str,
) -> Result<crate::supervisor::SupervisedSyncJob, QueuedSyncError> {
    daemon_json(context, "GET", &format!("/jobs/{job_id}"))
}

fn daemon_json<T: serde::de::DeserializeOwned>(
    context: &DaemonProcessContext,
    method: &str,
    path: &str,
) -> Result<T, QueuedSyncError> {
    let transport = |error: DaemonProcessError| QueuedSyncError::Transport(error.to_string());
    let record = read_runtime_record(&context.runtime_path())
        .map_err(transport)?
        .ok_or(QueuedSyncError::NotRunning)?;
    let body = authenticated_request(context, &record, method, path).map_err(transport)?;
    serde_json::from_slice(&body).map_err(|error| QueuedSyncError::Transport(error.to_string()))
}

/// POST `body` as JSON with the extra `headers` and return the status and
/// body.
fn send_http_json(
    bind: SocketAddr,
    credential: &CompanionCredential,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Result<(u16, Vec<u8>), DaemonProcessError> {
    let mut stream = TcpStream::connect_timeout(&bind, Duration::from_millis(500))?;
    stream.set_read_timeout(Some(ROUTED_READ_TIMEOUT))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let extra = headers
        .iter()
        .fold(String::new(), |mut extra, (name, value)| {
            use std::fmt::Write as _;
            let _ = write!(extra, "{name}: {value}\r\n");
            extra
        });
    write!(
        stream,
        "POST {path} HTTP/1.1\r\nHost: {bind}\r\nAuthorization: Bearer {}\r\nVulcan-Protocol-Version: 1\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n",
        credential.token,
        body.len()
    )?;
    stream.write_all(body)?;
    let mut response = Vec::new();
    stream
        .take((ROUTED_RESPONSE_LIMIT + 1) as u64)
        .read_to_end(&mut response)?;
    if response.len() > ROUTED_RESPONSE_LIMIT {
        return Err(DaemonProcessError::Configuration(
            "daemon HTTP response exceeded its byte limit".to_string(),
        ));
    }
    let status_line = response
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    let status = std::str::from_utf8(status_line)
        .ok()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| {
            DaemonProcessError::Configuration("daemon HTTP response has no status".to_string())
        })?;
    let header_end = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| {
            DaemonProcessError::Configuration("daemon HTTP response has no header end".to_string())
        })?;
    let headers = String::from_utf8_lossy(&response[..header_end]).to_ascii_lowercase();
    if headers.contains("transfer-encoding:") {
        return Err(DaemonProcessError::Configuration(
            "daemon HTTP response uses an unsupported transfer encoding".to_string(),
        ));
    }
    Ok((status, response[header_end + 4..].to_vec()))
}

fn unix_time_ms() -> Result<u64, DaemonProcessError> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| DaemonProcessError::Configuration(error.to_string()))?
        .as_millis();
    u64::try_from(millis)
        .map_err(|_| DaemonProcessError::Configuration("system time is out of range".to_string()))
}

fn write_runtime_record(
    path: &Path,
    record: &DaemonRuntimeRecord,
) -> Result<(), DaemonProcessError> {
    vulcan_core::durable::replace_json(path, record, vulcan_core::durable::Durability::Full)?;
    Ok(())
}

fn read_runtime_record(path: &Path) -> Result<Option<DaemonRuntimeRecord>, DaemonProcessError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(runtime_record_error(path, &error)),
    };
    read_runtime_record_after_metadata(path, &metadata)
}

/// An I/O error reading the runtime record, naming the file: a bare "Access
/// is denied" from a Windows runner does not say which file it was.
fn runtime_record_error(path: &Path, error: &std::io::Error) -> DaemonProcessError {
    DaemonProcessError::Io(std::io::Error::new(
        error.kind(),
        format!("cannot read {}: {error}", path.display()),
    ))
}

fn read_runtime_record_after_metadata(
    path: &Path,
    metadata: &fs::Metadata,
) -> Result<Option<DaemonRuntimeRecord>, DaemonProcessError> {
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > 64 * 1024 {
        return Err(DaemonProcessError::Configuration(format!(
            "daemon runtime record at {} is not a bounded regular file",
            path.display()
        )));
    }
    // The daemon removes its record during shutdown. Disappearance after the
    // metadata check is the same stopped state as disappearance before it.
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(runtime_record_error(path, &error)),
    };
    let record: DaemonRuntimeRecord = serde_json::from_slice(&bytes)?;
    if record.version != DAEMON_RUNTIME_VERSION || !record.bind.ip().is_loopback() {
        return Err(DaemonProcessError::Configuration(format!(
            "invalid daemon runtime record at {}",
            path.display()
        )));
    }
    Ok(Some(record))
}

struct RuntimeRecordGuard {
    path: PathBuf,
    pid: u32,
}

impl Drop for RuntimeRecordGuard {
    fn drop(&mut self) {
        if read_runtime_record(&self.path)
            .ok()
            .flatten()
            .is_some_and(|record| record.pid == self.pid)
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The daemon and the direct CLI pick a vault's Git transport through the
    /// same `vulcan_app::sync_transport` decision; what could differ is
    /// where each finds the transport binding and the device key. In one
    /// environment both resolve the same sync state root and identity
    /// directory, so a bound vault authenticates identically either way.
    /// (Only paths are computed; nothing is read or written there.)
    #[test]
    fn the_daemon_resolves_the_transport_state_the_cli_does() {
        let (Ok(context), Ok(cli_state), Ok(cli_identity)) = (
            DaemonProcessContext::user_default(),
            vulcan_app::sync_state::SyncStateStore::user_default(),
            DeviceIdentityStore::user_default(),
        ) else {
            eprintln!("skipping: no user state or config directory in this environment");
            return;
        };
        let daemon_state = context.sync_state_store();
        assert_eq!(daemon_state.root(), cli_state.root());
        assert_eq!(
            context.device_identity.directory(),
            cli_identity.directory()
        );
    }

    /// One item per poll until a generous deadline, for
    /// `polls().any(|()| condition)` waits that pause between their checks.
    fn polls() -> impl Iterator<Item = ()> {
        let deadline =
            std::time::Instant::now() + vulcan_test_support::patient(Duration::from_secs(30));
        std::iter::repeat(()).take_while(move |()| std::time::Instant::now() < deadline)
    }

    /// Waits for the daemon to report itself running. CI runners can be slow
    /// to start one, so this allows a generous deadline but still returns as
    /// soon as the daemon is ready and fails at once if it exits first.
    fn wait_until_running<T: std::fmt::Debug>(
        context: &DaemonProcessContext,
        result_receiver: &std::sync::mpsc::Receiver<T>,
    ) -> DaemonStatusReport {
        let deadline =
            std::time::Instant::now() + vulcan_test_support::patient(Duration::from_secs(30));
        loop {
            if let Ok(result) = result_receiver.try_recv() {
                panic!("daemon stopped before readiness: {result:?}");
            }
            if let Some(status) = daemon_status(context).ok().filter(|status| status.running) {
                return status;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "daemon did not become ready within 30 seconds"
            );
            thread::sleep(Duration::from_millis(25));
        }
    }
    use crate::registry::{
        AddWikiRequest, DaemonConfig, DaemonConflictWorkerConfig, ManagedDirectoryProfile, WikiId,
        WikiRegistration,
    };
    use std::process::Command;
    use ulid::Ulid;

    fn git(directory: &Path, arguments: &[&str]) -> bool {
        Command::new("git")
            .current_dir(directory)
            .args(arguments)
            .output()
            .expect("run git")
            .status
            .success()
    }

    fn git_sync_config(temporary: &tempfile::TempDir) -> DaemonConfig {
        let remote = temporary.path().join("remote.git");
        assert!(git(
            temporary.path(),
            &[
                "init",
                "--quiet",
                "--bare",
                remote.to_str().expect("remote")
            ]
        ));
        let vault = temporary.path().join("vault");
        fs::create_dir(&vault).expect("vault directory");
        assert!(git(
            &vault,
            &["-c", "init.defaultBranch=main", "init", "--quiet"]
        ));
        assert!(git(
            &vault,
            &["remote", "add", "origin", remote.to_str().expect("remote")]
        ));
        fs::write(vault.join("Home.md"), "daemon sync\n").expect("note");
        assert!(git(&vault, &["add", "--all"]));
        assert!(git(
            &vault,
            &[
                "-c",
                "user.name=Vulcan Test",
                "-c",
                "user.email=vulcan@example.invalid",
                "commit",
                "--quiet",
                "-m",
                "base"
            ]
        ));
        assert!(git(&vault, &["push", "--quiet", "-u", "origin", "main"]));
        DaemonConfig {
            bind: "127.0.0.1:0".to_string(),
            vaults: vec![WikiRegistration {
                source: None,
                config: None,
                profile: crate::registry::ManagedDirectoryProfile::Knowledge,
                profile_version: None,
                materialization: crate::registry::MaterializationProfile::Full,
                id: WikiId::parse("notes").expect("wiki ID"),
                registration_id: Ulid::new(),
                path: vault,
                work_tree: None,
                groups: Vec::new(),
                git_dir: None,
                permissions_profile: None,
                sync_backend: Some("git".to_string()),
                platform_profile: None,
                sync_paused: false,
                execution_trust: None,
                mcp_remote: None,
                site: None,
            }],
            ..DaemonConfig::default()
        }
    }

    #[test]
    fn conflict_worker_requires_a_resolution_agent() {
        let config = DaemonConfig {
            conflict_worker: Some(DaemonConflictWorkerConfig {
                wikis: vec![WikiId::parse("notes").expect("wiki ID")],
                poll_seconds: 30,
            }),
            ..DaemonConfig::default()
        };
        let error = validate_worker_agents(&config, &DaemonAgents::default())
            .expect_err("worker without provider must fail");
        assert!(error
            .to_string()
            .contains("conflict worker requires a configured resolution agent"));

        let unavailable = DaemonAgents {
            resolution_unavailable: Some("OPENROUTER_API_KEY is not set".to_string()),
            ..DaemonAgents::default()
        };
        validate_worker_agents(&config, &unavailable)
            .expect("a worker whose agent lacks a credential is disabled, not fatal");
    }

    #[cfg(feature = "web")]
    #[test]
    fn missing_agent_credential_disables_ai_workers_but_the_daemon_runs() {
        let missing_name = "VULCAN_TEST_MISSING_DAEMON_WORKER_KEY_4B21D7";
        let temporary = tempfile::tempdir().expect("temporary directory");
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        let agent = DaemonAgentConfig {
            base_url: "http://127.0.0.1:9/v1".to_string(),
            model: "test-model".to_string(),
            api_key_env: Some(missing_name.to_string()),
        };
        let wiki = WikiId::parse("notes").expect("wiki ID");
        let config = DaemonConfig {
            bind: "127.0.0.1:0".to_string(),
            resolution_agent: Some(agent.clone()),
            semantic_agent: Some(agent),
            conflict_worker: Some(DaemonConflictWorkerConfig {
                wikis: vec![wiki.clone()],
                poll_seconds: 30,
            }),
            ..DaemonConfig::default()
        };
        fs::write(
            registry.path(),
            toml::to_string_pretty(&config).expect("serialize config"),
        )
        .expect("write registry");
        let context = DaemonProcessContext {
            registry,
            state_root: temporary.path().join("state"),
            device_identity: DeviceIdentityStore::at(
                temporary.path().join("state/sync/device-identity"),
            ),
            verbosity: Verbosity::Normal,
        };
        let child_context = context.clone();
        let (result_sender, result_receiver) = std::sync::mpsc::channel();
        let daemon = thread::spawn(move || {
            let result = run_daemon_foreground_with_services(&child_context, &|_, _, _| Ok(vec![]));
            result_sender.send(result).expect("send daemon result");
        });

        let status = wait_until_running(&context, &result_receiver);
        let reason = format!("resolution agent disabled: {missing_name} is not set");
        let service = status
            .services
            .iter()
            .find(|service| service.id.as_str() == "worker.conflict")
            .expect("AI worker is listed");
        assert_eq!(service.state, crate::host::ServiceLifecycleState::Disabled);
        assert_eq!(service.disabled_reason.as_deref(), Some(reason.as_str()));
        let record = read_runtime_record(&context.runtime_path())
            .expect("runtime record")
            .expect("running daemon");
        let capabilities: serde_json::Value = serde_json::from_slice(
            &authenticated_request(&context, &record, "GET", "/capabilities")
                .expect("capabilities"),
        )
        .expect("capabilities JSON");
        assert!(capabilities.get("agent_conflict_proposals").is_none());
        request_daemon_shutdown(&context).expect("request shutdown");
        daemon.join().expect("daemon thread");
        result_receiver
            .recv()
            .expect("daemon result")
            .expect("clean daemon shutdown");
    }

    #[test]
    fn a_daemon_notices_when_its_runtime_record_is_gone_or_replaced() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("daemon").join(RUNTIME_FILE);
        let record = |pid| DaemonRuntimeRecord {
            config_digest: None,
            executable: None,
            executable_modified_unix_ms: None,
            version: DAEMON_RUNTIME_VERSION,
            pid,
            bind: "127.0.0.1:1".parse().unwrap(),
            started_unix_ms: 1,
            credential_id: "0".repeat(24),
        };
        let interval = Duration::from_millis(20);
        let pending = |pid| {
            runtime.block_on(async {
                tokio::time::timeout(
                    Duration::from_millis(150),
                    wait_until_orphaned(path.clone(), pid, interval),
                )
                .await
                .is_err()
            })
        };
        write_runtime_record(&path, &record(42)).unwrap();
        assert!(pending(42), "its own record keeps it running");
        assert!(!pending(7), "a record naming another process orphans it");
        std::fs::remove_file(&path).unwrap();
        assert!(!pending(42), "a missing record orphans it");
    }

    #[test]
    fn daemon_service_graph_cannot_outgrow_the_cli_readiness_budget() {
        ensure_daemon_service_budget(DAEMON_SERVICE_REGISTRATION_LIMIT)
            .expect("configured service limit fits the readiness budget");
        let error = ensure_daemon_service_budget(DAEMON_SERVICE_REGISTRATION_LIMIT + 1)
            .expect_err("oversized service graph must fail closed");
        assert!(error.to_string().contains("exceeding the readiness budget"));
    }

    #[test]
    fn host_provided_ingress_is_ready_and_stops_with_the_daemon() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        let config = DaemonConfig {
            bind: "127.0.0.1:0".to_string(),
            ..DaemonConfig::default()
        };
        fs::write(
            registry.path(),
            toml::to_string_pretty(&config).expect("serialize config"),
        )
        .expect("write registry");
        let context = DaemonProcessContext {
            registry,
            state_root: temporary.path().join("state"),
            device_identity: DeviceIdentityStore::at(
                temporary.path().join("state/sync/device-identity"),
            ),
            verbosity: Verbosity::Normal,
        };
        let child_context = context.clone();
        let (result_sender, result_receiver) = std::sync::mpsc::channel();
        let daemon = thread::spawn(move || {
            let result = run_daemon_foreground_with_services(&child_context, &|_, _, _| {
                Ok(vec![ServiceRegistration::new(
                    ServiceDefinition {
                        id: ServiceId::parse("listener.test-ingress").expect("service ID"),
                        service_kind: "listener".to_string(),
                        scope: ServiceScope::Global,
                        enabled: true,
                        required: true,
                        dependencies: vec![
                            ServiceId::parse("worker.sync-trigger").expect("dependency")
                        ],
                        restart: RestartPolicy::Never,
                        disabled_reason: None,
                    },
                    |service| {
                        service.ready()?;
                        while !service.stop().wait_timeout(Duration::from_millis(20)) {}
                        Ok(())
                    },
                )])
            });
            result_sender.send(result).expect("send daemon result");
        });

        let status = wait_until_running(&context, &result_receiver);
        assert_eq!(status.services.len(), 11);
        assert!(status.services.iter().any(|service| {
            service.id.as_str() == "listener.test-ingress"
                && service.state == crate::host::ServiceLifecycleState::Ready
        }));
        request_daemon_shutdown(&context).expect("request shutdown");
        daemon.join().expect("daemon thread");
        result_receiver
            .recv()
            .expect("daemon result")
            .expect("clean daemon shutdown");
    }

    fn assert_daemon_sync_attempted(context: &DaemonProcessContext) {
        let status = daemon_status(context).expect("synchronized daemon status");
        let wiki_status = status.wiki_statuses.first().expect("per-wiki status");
        assert!(wiki_status
            .sync
            .as_ref()
            .expect("sync status")
            .last_attempt_unix_ms
            .is_some());
    }

    #[test]
    fn first_busy_failure_enqueues_one_recovery_before_alerting() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let supervisor =
            SyncSupervisor::at(temporary.path().join("jobs.json")).expect("supervisor");
        let failed = crate::sync::DaemonSyncExecution {
            job: crate::supervisor::SupervisedSyncJob {
                job: vulcan_sync::SyncJob {
                    version: vulcan_sync::SYNC_CONTRACT_VERSION,
                    id: "failed-job".to_string(),
                    wiki_id: Some("notes".to_string()),
                    backend: "git".to_string(),
                    vault: temporary.path().join("vault"),
                    trigger: SyncJobTrigger::Resume,
                    state: SyncJobState::Failed,
                    status: None,
                    error: Some(vulcan_sync::SyncError::new(
                        SyncErrorCategory::Busy,
                        "repository lock is held",
                        true,
                    )),
                },
                triggers: vec![SyncJobTrigger::Resume],
                watch: None,
            },
            report: None,
        };

        assert!(enqueue_busy_recovery(&supervisor, &failed).expect("schedule recovery"));
        let recovery = supervisor
            .claim_next()
            .expect("claim recovery")
            .expect("recovery job");
        assert_eq!(recovery.job.triggers, vec![SyncJobTrigger::Recovery]);

        let mut repeated = failed;
        repeated.job.triggers = vec![SyncJobTrigger::Recovery];
        assert!(!enqueue_busy_recovery(&supervisor, &repeated).expect("bound recovery"));
    }

    #[test]
    fn without_sinks_a_notice_is_logged_once_and_network_notices_still_come_due() {
        use crate::problems::{NoticePolicy, ProblemTracker};

        let temporary = tempfile::tempdir().expect("temporary directory");
        let execution = |id: &str, category: SyncErrorCategory, retryable: bool| {
            crate::sync::DaemonSyncExecution {
                job: crate::supervisor::SupervisedSyncJob {
                    job: vulcan_sync::SyncJob {
                        version: vulcan_sync::SYNC_CONTRACT_VERSION,
                        id: id.to_string(),
                        wiki_id: Some("notes".to_string()),
                        backend: "git".to_string(),
                        vault: temporary.path().join("vault"),
                        trigger: SyncJobTrigger::Poll,
                        state: SyncJobState::Failed,
                        status: None,
                        error: Some(vulcan_sync::SyncError::new(category, "failed", retryable)),
                    },
                    triggers: vec![SyncJobTrigger::Poll],
                    watch: None,
                },
                report: None,
            }
        };
        let immediate = NoticePolicy {
            network_mode: crate::registry::NetworkNotificationMode::Immediate,
            ..NoticePolicy::default()
        };
        let problems = Arc::new(Mutex::new(ProblemTracker::in_memory(immediate, "m")));
        let shared = SyncWorkerShared::new(Arc::clone(&problems), true);
        let no_sender = Mutex::new(None);
        shared
            .observe(
                &execution("1", SyncErrorCategory::Authentication, false),
                &no_sender,
            )
            .expect("observe");
        let notified = |cause: &str| {
            problems
                .lock()
                .expect("problems")
                .problems()
                .iter()
                .any(|problem| problem.cause == cause && problem.notified.is_some())
        };
        assert!(
            notified("failure:authentication"),
            "logged and counted as given"
        );
        shared
            .observe(
                &execution("2", SyncErrorCategory::Network, true),
                &no_sender,
            )
            .expect("observe");
        assert!(!notified("network"), "held for the group window");
        // A network notice released by `due` 30 seconds on, as the delivery
        // worker's tick would.
        let later = unix_now_ms() + crate::problems::NETWORK_GROUP_WINDOW_MS;
        let mut tracker = problems.lock().expect("problems");
        let due = tracker.due(later);
        assert_eq!(due.len(), 1);
    }

    #[cfg(feature = "web")]
    #[test]
    fn configured_agents_are_constructed_without_exposing_credentials() {
        let agent = DaemonAgentConfig {
            base_url: "http://127.0.0.1:9/v1".to_string(),
            model: "test-model".to_string(),
            api_key_env: None,
        };
        let config = DaemonConfig {
            resolution_agent: Some(agent.clone()),
            semantic_agent: Some(agent),
            ..DaemonConfig::default()
        };
        let agents = configured_agents(&config).expect("configured agents");
        assert!(agents.resolution.is_some());
        assert!(agents.semantic.is_some());
        assert!(agents.resolution_unavailable.is_none());
        assert!(agents.semantic_unavailable.is_none());

        let missing_name = "VULCAN_TEST_MISSING_DAEMON_AGENT_KEY_7F3C9B";
        let missing = DaemonConfig {
            resolution_agent: Some(DaemonAgentConfig {
                base_url: "http://127.0.0.1:9/v1".to_string(),
                model: "test-model".to_string(),
                api_key_env: Some(missing_name.to_string()),
            }),
            ..DaemonConfig::default()
        };
        let agents = configured_agents(&missing).expect("a missing credential is not fatal");
        assert!(agents.resolution.is_none());
        assert_eq!(
            agents.resolution_unavailable.as_deref(),
            Some(format!("{missing_name} is not set").as_str())
        );
        assert!(agents.semantic.is_none());
        assert!(agents.semantic_unavailable.is_none());

        let present_name = "VULCAN_TEST_PRESENT_DAEMON_AGENT_KEY_9A0E52";
        // The variable name is unique to this test; nothing else reads it.
        std::env::set_var(present_name, "test-key");
        let present = DaemonConfig {
            semantic_agent: Some(DaemonAgentConfig {
                base_url: "http://127.0.0.1:9/v1".to_string(),
                model: "test-model".to_string(),
                api_key_env: Some(present_name.to_string()),
            }),
            ..DaemonConfig::default()
        };
        let agents = configured_agents(&present).expect("configured agents");
        assert!(agents.semantic.is_some());
        assert!(agents.semantic_unavailable.is_none());
    }

    #[cfg(not(feature = "web"))]
    #[test]
    fn configured_agents_fail_closed_without_web_support() {
        let config = DaemonConfig {
            resolution_agent: Some(crate::registry::DaemonAgentConfig {
                base_url: "http://127.0.0.1:9/v1".to_string(),
                model: "test-model".to_string(),
                api_key_env: None,
            }),
            ..DaemonConfig::default()
        };
        let error = configured_agents(&config)
            .err()
            .expect("provider requires web support");
        assert!(error.to_string().contains("`web` feature"));
    }

    #[test]
    fn foreground_daemon_pulls_the_tracked_branch_on_startup() {
        fn rev_parse(directory: &Path, revision: &str) -> String {
            let output = Command::new("git")
                .current_dir(directory)
                .args(["rev-parse", revision])
                .output()
                .expect("run git rev-parse");
            assert!(output.status.success(), "rev-parse should succeed");
            String::from_utf8(output.stdout)
                .expect("rev-parse output should be UTF-8")
                .trim()
                .to_string()
        }

        let temporary = tempfile::tempdir().expect("temporary directory");
        let registry_path = temporary.path().join("daemon.toml");
        let registry = WikiRegistry::at(registry_path.clone());
        let config = git_sync_config(&temporary);
        let remote = temporary.path().join("remote.git");
        let vault = config.vaults[0].path.clone();
        assert!(git(&vault, &["push", "--quiet", "-u", "origin", "main"]));
        let upstream = temporary.path().join("upstream-work");
        assert!(git(
            temporary.path(),
            &[
                "clone",
                "--quiet",
                "-b",
                "main",
                remote.to_str().expect("remote"),
                upstream.to_str().expect("upstream worktree"),
            ]
        ));
        fs::write(upstream.join("Home.md"), "daemon sync advanced\n").expect("note");
        assert!(git(&upstream, &["add", "--all"]));
        assert!(git(
            &upstream,
            &[
                "-c",
                "user.name=Vulcan Test",
                "-c",
                "user.email=vulcan@example.invalid",
                "commit",
                "--quiet",
                "-m",
                "advanced",
            ]
        ));
        assert!(git(&upstream, &["push", "--quiet", "origin", "main"]));
        let expected = rev_parse(&remote, "refs/heads/main");
        assert_ne!(
            rev_parse(&vault, "HEAD"),
            expected,
            "fixture should start behind the remote"
        );
        fs::write(
            &registry_path,
            toml::to_string_pretty(&config).expect("serialize config"),
        )
        .expect("write registry");
        let context = DaemonProcessContext {
            registry,
            state_root: temporary.path().join("state"),
            device_identity: DeviceIdentityStore::at(
                temporary.path().join("state/sync/device-identity"),
            ),
            verbosity: Verbosity::Normal,
        };
        let child_context = context.clone();
        let (result_sender, result_receiver) = std::sync::mpsc::channel();
        let daemon = thread::spawn(move || {
            let result = run_daemon_foreground(&child_context);
            result_sender.send(result).expect("send daemon result");
        });

        let status = wait_until_running(&context, &result_receiver);
        assert_eq!(status.registered_wikis.len(), 1);
        let pulled = polls().any(|()| {
            if rev_parse(&vault, "HEAD") == expected {
                true
            } else {
                thread::sleep(Duration::from_millis(50));
                false
            }
        });
        assert!(pulled, "daemon startup should pull the tracked branch");
        let stopped = request_daemon_shutdown(&context).expect("request shutdown");
        assert!(!stopped.running);
        daemon.join().expect("daemon thread");
        result_receiver
            .recv()
            .expect("daemon result channel")
            .expect("daemon result");
    }

    #[test]
    #[allow(clippy::too_many_lines)] // End-to-end lifecycle assertions share one daemon fixture.
    fn foreground_process_reports_status_and_stops_over_authenticated_http() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let registry_path = temporary.path().join("daemon.toml");
        let registry = WikiRegistry::at(registry_path.clone());
        let config = git_sync_config(&temporary);
        let remote = temporary.path().join("remote.git");
        let vault = config.vaults[0].path.clone();
        fs::write(
            &registry_path,
            toml::to_string_pretty(&config).expect("serialize config"),
        )
        .expect("write registry");
        let context = DaemonProcessContext {
            registry,
            state_root: temporary.path().join("state"),
            device_identity: DeviceIdentityStore::at(
                temporary.path().join("state/sync/device-identity"),
            ),
            verbosity: Verbosity::Normal,
        };
        let child_context = context.clone();
        let (result_sender, result_receiver) = std::sync::mpsc::channel();
        let daemon = thread::spawn(move || {
            let result = run_daemon_foreground(&child_context);
            result_sender.send(result).expect("send daemon result");
        });

        let status = wait_until_running(&context, &result_receiver);
        assert_eq!(status.registered_wikis.len(), 1);
        assert_eq!(status.wiki_statuses.len(), 1);
        assert_eq!(status.services.len(), 10);
        assert!(status.services.iter().any(|service| {
            service.id.as_str() == "worker.telegram-bot"
                && service.state == crate::host::ServiceLifecycleState::Disabled
                && service.disabled_reason.is_none()
        }));
        assert!(status
            .services
            .iter()
            .any(|service| service.id.as_str() == "worker.schedules"));
        for worker in ["worker.source-watcher", "worker.jmap-push"] {
            assert!(status.services.iter().any(|service| {
                service.id.as_str() == worker
                    && service.state == crate::host::ServiceLifecycleState::Ready
            }));
        }
        assert!(status.services.iter().any(|service| {
            service.id.as_str() == "listener.companion"
                && service.state == crate::host::ServiceLifecycleState::Ready
        }));
        assert!(status.services.iter().any(|service| {
            service.id.as_str() == "worker.sync-executor"
                && service.state == crate::host::ServiceLifecycleState::Ready
        }));
        assert!(status.services.iter().any(|service| {
            service.id.as_str() == "worker.conflict"
                && service.state == crate::host::ServiceLifecycleState::Disabled
        }));
        assert!(status.uptime_ms.is_some());
        let daemon_bind = status.runtime.as_ref().expect("runtime record").bind;
        assert!(daemon_bind.ip().is_loopback());
        // Startup reconciliation publishes this device's registration.
        let synchronized = polls().any(|()| {
            let registered = std::process::Command::new("git")
                .args(["--git-dir", remote.to_str().expect("remote")])
                .args(["for-each-ref", "refs/heads/__vulcan-sync/registrations"])
                .output()
                .is_ok_and(|output| output.status.success() && !output.stdout.is_empty());
            if !registered {
                thread::sleep(Duration::from_millis(50));
            }
            registered
        });
        assert!(synchronized, "startup reconciliation should sync the wiki");
        assert_daemon_sync_attempted(&context);
        let cache_became_fresh = polls().any(|()| {
            let fresh = daemon_status(&context).is_ok_and(|status| {
                status.wiki_statuses.iter().any(|wiki| {
                    wiki.wiki_id == "notes"
                        && wiki.cache.state == crate::scan_runtime::CacheFreshnessState::Fresh
                        && wiki.cache.generation > 0
                })
            });
            if !fresh {
                thread::sleep(Duration::from_millis(25));
            }
            fresh
        });
        assert!(cache_became_fresh, "hosted cache scan should complete");

        // A running daemon answers sync status itself, including live job
        // progress that is never written to the ledger.
        let runtime = read_runtime_record(&context.runtime_path())
            .expect("runtime record")
            .expect("running daemon");
        let live = live_wiki_sync_status(&context, &runtime, "notes").expect("live status");
        assert_eq!(live.wiki_id, "notes");
        let status = daemon_status(&context).expect("status");
        assert!(status.wiki_statuses[0].sync.is_some());
        let ledger = context
            .state_root
            .join("sync/repositories/daemon/jobs.sqlite");

        fs::write(vault.join("Last-minute.md"), "captured during shutdown\n")
            .expect("last-minute note");

        let stopped = request_daemon_shutdown(&context).expect("request shutdown");
        assert!(!stopped.running);
        assert!(stopped.services.iter().all(|service| matches!(
            service.state,
            crate::host::ServiceLifecycleState::Stopped
                | crate::host::ServiceLifecycleState::Disabled
        )));
        daemon.join().expect("daemon thread");
        result_receiver
            .recv()
            .expect("daemon result channel")
            .expect("daemon result");
        assert!(!context.runtime_path().exists());
        // A stopped daemon has no running jobs, so status reads the ledger.
        let saved_ledger = fs::read(&ledger).expect("ledger");
        for companion in ["sqlite-wal", "sqlite-shm"] {
            let _ = fs::remove_file(ledger.with_extension(companion));
        }
        fs::write(&ledger, b"not a ledger").expect("damage ledger");
        let offline = daemon_status(&context).expect("status");
        assert!(offline.wiki_statuses[0].sync.is_none());
        assert!(offline.wiki_statuses[0].sync_error.is_some());
        fs::write(&ledger, &saved_ledger).expect("restore ledger");
        let rebound = std::net::TcpListener::bind(daemon_bind).expect("companion port released");
        drop(rebound);
        // Uncommitted edits stay on the device: shutdown never publishes them.
        assert!(vault.join("Last-minute.md").is_file());
        assert!(!git(
            temporary.path(),
            &[
                "--git-dir",
                remote.to_str().expect("remote"),
                "cat-file",
                "-e",
                "refs/heads/main:Last-minute.md",
            ]
        ));
        let supervisor =
            SyncSupervisor::at(context.sync_state_store().root().join("daemon/jobs.json"))
                .expect("supervisor");
        assert!(supervisor.list().expect("jobs").iter().any(|job| {
            job.triggers.contains(&SyncJobTrigger::Shutdown)
                && job.job.state == SyncJobState::Succeeded
        }));
    }

    #[test]
    fn branch_diagnostics_deduplicate_until_recovery() {
        use vulcan_sync::{GitBranchSync, GitBranchSyncAction, GitRefName};

        fn lane(action: GitBranchSyncAction) -> GitBranchSync {
            GitBranchSync {
                branch: GitRefName::parse("refs/heads/main").expect("branch"),
                remote: None,
                upstream: None,
                tracking: None,
                before: None,
                after: None,
                action,
                pause: None,
                detail: Some("boom".to_string()),
                pushed: false,
                push_detail: None,
                push_outcome: None,
                mirror_config: Vec::new(),
                mirrors: Vec::new(),
            }
        }

        let mut last = BTreeMap::new();
        let failed = lane(GitBranchSyncAction::Failed);
        let first = next_branch_diagnostic(Some("alpha"), Some(&failed), &mut last);
        assert!(first.is_some_and(|line| line.contains("alpha") && line.contains("boom")));
        assert_eq!(
            next_branch_diagnostic(Some("alpha"), Some(&failed), &mut last),
            None,
            "identical failures must not repeat every cycle"
        );
        assert_eq!(
            next_branch_diagnostic(Some("alpha"), None, &mut last),
            None,
            "recovery clears without logging"
        );
        assert!(
            next_branch_diagnostic(Some("alpha"), Some(&failed), &mut last).is_some(),
            "a later failure reports again after recovery"
        );
        let mut other = BTreeMap::new();
        assert_eq!(
            next_branch_diagnostic(
                Some("beta"),
                Some(&lane(GitBranchSyncAction::FastForwarded)),
                &mut other,
            ),
            None,
            "healthy lanes never report"
        );
    }

    #[test]
    fn sync_state_uses_the_installation_identity_not_one_beside_the_state_root() {
        let temporary = tempfile::tempdir().expect("temporary state");
        let installation = DeviceIdentityStore::at(temporary.path().join("data/device"));
        let device_id = installation
            .ensure_device_id()
            .expect("installation identity");
        let context = DaemonProcessContext {
            registry: WikiRegistry::at(temporary.path().join("daemon.toml")),
            state_root: temporary.path().join("state"),
            device_identity: installation,
            verbosity: Verbosity::Normal,
        };
        let store = context.sync_state_store();
        assert_eq!(
            store.root(),
            temporary.path().join("state/sync/repositories")
        );
        let named = store
            .load_or_create_device_id(true)
            .expect("device id")
            .expect("existing identity");
        assert_eq!(named.as_str(), device_id);
        // Naming a device must never mint a second, daemon-only identity.
        assert!(!temporary.path().join("state/sync/device-identity").exists());
    }

    #[test]
    fn runtime_records_reject_symlinks() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let target = temporary.path().join("target.json");
        fs::write(&target, "{}").expect("target");
        #[cfg(unix)]
        let link = temporary.path().join("runtime.json");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target, &link).expect("symlink");
            let error = read_runtime_record(&link).expect_err("symlink must fail");
            assert!(error.to_string().contains("bounded regular file"));
        }
    }

    #[test]
    fn stopping_waits_for_the_daemon_to_release_its_process_lock() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let path = temporary.path().join(LOCK_FILE);
        assert!(wait_for_daemon_exit(&path, Duration::ZERO).expect("no lock file"));
        let held = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .expect("lock file");
        held.try_lock_exclusive().expect("the daemon's lock");
        assert!(!wait_for_daemon_exit(&path, Duration::from_millis(100)).expect("held lock"));
        let releaser = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            drop(held);
        });
        assert!(
            wait_for_daemon_exit(&path, vulcan_test_support::patient(Duration::from_secs(30)))
                .expect("released lock")
        );
        releaser.join().expect("releaser");
    }

    #[test]
    fn runtime_record_read_errors_name_the_file() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let path = temporary.path().join("runtime.json");
        fs::write(&path, "{}").expect("runtime fixture");
        let metadata = fs::symlink_metadata(&path).expect("metadata");
        // Replaced by a directory after the metadata check, so the read fails.
        fs::remove_file(&path).expect("remove fixture");
        fs::create_dir(&path).expect("directory in its place");
        let error = read_runtime_record_after_metadata(&path, &metadata)
            .expect_err("a directory cannot be read as the record");
        assert!(
            error.to_string().contains(&path.display().to_string()),
            "{error}"
        );
    }

    #[test]
    fn runtime_record_disappearing_during_shutdown_is_stopped() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let path = temporary.path().join("runtime.json");
        fs::write(&path, "{}").expect("runtime fixture");
        let metadata = fs::symlink_metadata(&path).expect("metadata before shutdown");
        fs::remove_file(&path).expect("daemon removes runtime record");
        assert!(read_runtime_record_after_metadata(&path, &metadata)
            .expect("disappearance is a stopped state")
            .is_none());
    }

    #[test]
    fn status_distinguishes_an_unresponsive_runtime_from_a_stopped_daemon() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let context = DaemonProcessContext {
            registry: WikiRegistry::at(temporary.path().join("daemon.toml")),
            state_root: temporary.path().join("state"),
            device_identity: DeviceIdentityStore::at(
                temporary.path().join("state/sync/device-identity"),
            ),
            verbosity: Verbosity::Normal,
        };
        let credential = CompanionCredentialStore::at(&context.state_root)
            .load_or_create(vec!["app://obsidian.md".to_string()])
            .expect("companion credential");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("temporary listener");
        let bind = listener.local_addr().expect("listener address");
        drop(listener);
        write_runtime_record(
            &context.runtime_path(),
            &DaemonRuntimeRecord {
                config_digest: None,
                executable: None,
                executable_modified_unix_ms: None,
                version: DAEMON_RUNTIME_VERSION,
                pid: std::process::id(),
                bind,
                started_unix_ms: unix_time_ms().expect("current time"),
                credential_id: credential.id,
            },
        )
        .expect("runtime record");

        let status = daemon_status(&context).expect("daemon status");
        assert!(!status.running);
        assert!(status.runtime.is_some());
        assert!(status.capability_probe_error.is_some());
    }

    #[test]
    fn files_only_daemon_status_reports_disabled_cache_without_initializing_index() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let directory = temporary.path().join("media");
        fs::create_dir(&directory).expect("media directory");
        fs::write(directory.join("clip.bin"), b"plain bytes").expect("media file");
        let registry = WikiRegistry::at(temporary.path().join("config/daemon.toml"));
        registry
            .add(
                &AddWikiRequest {
                    source: None,
                    id: WikiId::parse("media").expect("wiki ID"),
                    path: directory.clone(),
                    profile: Some(ManagedDirectoryProfile::FilesOnly),
                    groups: Vec::new(),
                    git_dir: None,
                    permissions_profile: None,
                    sync_backend: Some("none".to_string()),
                    platform_profile: None,
                },
                false,
            )
            .expect("register files-only directory");
        let context = DaemonProcessContext {
            registry,
            state_root: temporary.path().join("state"),
            device_identity: DeviceIdentityStore::at(
                temporary.path().join("state/sync/device-identity"),
            ),
            verbosity: Verbosity::Normal,
        };
        let status = daemon_status(&context).expect("offline daemon status");
        assert_eq!(status.wiki_statuses.len(), 1);
        assert_eq!(
            status.wiki_statuses[0].cache.state,
            crate::scan_runtime::CacheFreshnessState::Disabled
        );
        assert!(!directory.join(".vulcan").exists());
    }
}
