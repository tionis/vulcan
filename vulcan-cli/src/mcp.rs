#![allow(clippy::needless_pass_by_value, clippy::struct_excessive_bools)]

mod catalog;
mod stdio;

use crate::{
    cli_command_tree, collect_help_command_topics, custom_tool_registry_entry,
    permission_error_to_cli, resolve_help_topic, CliError, McpToolsReport, McpTransportArg,
    ToolRegistryEntry,
};
#[cfg(test)]
use catalog::visible_tool_catalog;
use catalog::{mcp_tool_registry_entry, visible_tool_catalog_in};
use fs2::FileExt;
use serde_json::Value;
#[cfg(feature = "oauth")]
use std::collections::BTreeMap;
#[cfg(feature = "oauth")]
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
#[cfg(feature = "oauth")]
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
#[cfg(feature = "oauth")]
use std::thread;
use std::time::Duration;
#[cfg(feature = "oauth")]
use std::time::Instant;
#[cfg(feature = "oauth")]
use std::time::{SystemTime, UNIX_EPOCH};
use ulid::Ulid;
#[cfg(test)]
use vulcan_app::execution::ExecutionCancellationToken;
#[cfg(all(test, feature = "oauth"))]
use vulcan_app::execution::{
    ExecutionAuthority, ExecutionIdentity, ExecutionRetryClass, ExecutionVaultIdentity,
};
#[cfg(all(test, feature = "oauth"))]
use vulcan_app::execution::{ExecutionContext, ExecutionDeadline};
use vulcan_app::mcp_assistant;
use vulcan_app::mcp_dispatch::{McpHttpProcessResult, McpMethodHandler};
use vulcan_app::mcp_help;
use vulcan_app::mcp_protocol::{McpMethodError, McpMethodOutcome};
use vulcan_app::mcp_session_protocol::{McpProtocolCore, McpProtocolHost};
#[cfg(all(test, feature = "oauth"))]
use vulcan_core::pkce_s256_challenge;
#[cfg(all(test, feature = "oauth"))]
use vulcan_core::ClientIdMetadataDocument;
#[cfg(all(test, feature = "oauth"))]
use vulcan_core::PermissionGuard;
#[cfg(feature = "oauth")]
use vulcan_core::{
    check_indieauth_endpoints, discover_indieauth_endpoints, LocalOAuthIssuer,
    LocalOAuthIssuerConfig,
};
use vulcan_core::{VaultPaths, WatchOptions};
use vulcan_daemon::host::{
    HostSupervisor, RestartPolicy, ServiceDefinition, ServiceId, ServiceLifecycleState,
    ServiceRegistration, ServiceScope,
};
#[cfg(all(test, feature = "oauth"))]
use vulcan_daemon::hosted_executor::HostedExecutionError;
#[cfg(feature = "oauth")]
use vulcan_daemon::hosted_executor::HostedExecutor;
#[cfg(feature = "oauth")]
use vulcan_daemon::hosted_jobs::HostedJobLedger;
#[cfg(feature = "oauth")]
use vulcan_daemon::mcp_execution::HostedMcpExecution;
#[cfg(all(test, feature = "oauth"))]
use vulcan_daemon::mcp_execution::{
    attenuate_mcp_core_profile, hosted_mcp_execution_error, hosted_mcp_unknown_result,
};
#[cfg(all(test, feature = "oauth"))]
use vulcan_daemon::mcp_hosted::scheduled_operation;
#[cfg(feature = "oauth")]
use vulcan_daemon::mcp_http_auth::McpOAuthMode;
use vulcan_daemon::mcp_http_codec::McpHttpRequest;
#[cfg(all(test, feature = "oauth"))]
use vulcan_daemon::mcp_http_codec::McpHttpResponse;
use vulcan_daemon::mcp_http_driver::mcp_http_json_error_response;
#[cfg(all(test, feature = "oauth"))]
use vulcan_daemon::mcp_http_driver::session_admission_response;
use vulcan_daemon::mcp_http_host::McpHttpHost;
#[cfg(all(test, feature = "oauth"))]
use vulcan_daemon::mcp_http_routes::McpHttpRoute;
#[cfg(all(test, feature = "oauth"))]
use vulcan_daemon::mcp_oauth_authorize::subject_not_allowed_response as indieauth_subject_not_allowed_response;
#[cfg(all(test, feature = "oauth"))]
use vulcan_daemon::mcp_oauth_authorize::McpAuthorizeEndpoint;
#[cfg(feature = "oauth")]
use vulcan_daemon::mcp_oauth_authorize::{default_indieauth_exchange, IndieAuthExchange};
#[cfg(feature = "oauth")]
use vulcan_daemon::mcp_oauth_browser::IndieAuthConfig as LocalOAuthIndieAuthConfig;
#[cfg(all(test, feature = "oauth"))]
use vulcan_daemon::mcp_oauth_browser::{
    percent_encode, redirect_to_indieauth as local_oauth_redirect_to_indieauth,
    PendingConsent as LocalOAuthPendingConsent,
};
#[cfg(feature = "oauth")]
use vulcan_daemon::mcp_oauth_clients::OAuthClientRegistry;
#[cfg(all(test, feature = "oauth"))]
use vulcan_daemon::mcp_oauth_clients::RegisteredOAuthClient as LocalOAuthRegisteredClient;
#[cfg(all(test, feature = "oauth"))]
use vulcan_daemon::mcp_oauth_codes::McpAuthorizationCode as LocalOAuthCode;
#[cfg(feature = "oauth")]
use vulcan_daemon::mcp_oauth_codes::McpAuthorizationCodeMap;
#[cfg(all(test, feature = "oauth"))]
use vulcan_daemon::mcp_oauth_consent::McpConsentEndpoint;
#[cfg(all(test, feature = "oauth"))]
use vulcan_daemon::mcp_oauth_policy::parse_mcp_oauth_scopes as parse_mcp_oauth_scopes_policy;
#[cfg(all(test, feature = "oauth"))]
use vulcan_daemon::mcp_oauth_policy::McpOAuthPolicyError;
#[cfg(all(test, feature = "oauth"))]
use vulcan_daemon::mcp_oauth_policy::{McpTokenAuthMethod, McpTokenClientCredentials};
#[cfg(all(test, feature = "oauth"))]
use vulcan_daemon::mcp_oauth_token::McpLocalTokenEndpoint;
#[cfg(feature = "oauth")]
use vulcan_daemon::mcp_remote::McpRemoteAuthentication;
use vulcan_daemon::mcp_remote::McpRemoteDefinition;
#[cfg(feature = "oauth")]
use vulcan_daemon::mcp_remote_runtime::{NamedMcpRuntime, NamedMcpVaultRuntime};
use vulcan_daemon::mcp_session::McpSessionRegistry;
#[cfg(all(test, feature = "oauth"))]
use vulcan_daemon::mcp_session::ResolvedMcpSession;
#[cfg(test)]
use vulcan_daemon::mcp_session::MAX_MCP_SSE_PENDING_EVENTS;
#[cfg(test)]
use vulcan_daemon::mcp_session::{McpHttpSession as HostedMcpHttpSession, McpSessionAuthority};
#[cfg(all(test, feature = "oauth"))]
use vulcan_daemon::mcp_session::{MAX_MCP_HTTP_SESSIONS, MCP_HTTP_SESSION_IDLE_TIMEOUT};
#[cfg(feature = "oauth")]
use vulcan_daemon::mcp_state::McpAuthorizationStore;
use vulcan_daemon::mcp_transport::McpHttpConnection;
#[cfg(feature = "oauth")]
use vulcan_daemon::mutation_scheduler::MutationScheduler;
#[cfg(feature = "oauth")]
use vulcan_daemon::mutation_scheduler::MutationSchedulerConfig;
#[cfg(all(test, feature = "oauth"))]
use vulcan_daemon::mutation_scheduler::ScheduledOperation;
use vulcan_daemon::process::DaemonProcessContext;
use vulcan_daemon::shutdown::ShutdownSignal;

pub(crate) const DEFAULT_MCP_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Default)]
struct McpHttpLifecycle<'a> {
    stop: Option<&'a ShutdownSignal>,
    ready: Option<&'a dyn Fn(SocketAddr) -> Result<(), CliError>>,
    #[cfg(feature = "oauth")]
    hosted: Option<HostedMcpExecution>,
    #[cfg(all(test, feature = "oauth"))]
    indieauth_exchange: Option<IndieAuthExchange>,
}
#[derive(Debug, Clone)]
pub(crate) struct McpHttpOptions {
    pub bind: String,
    pub endpoint: String,
    pub auth_token: Option<String>,
    // Set only for a named remote, whose listener runs Vulcan's OAuth issuer
    // with IndieAuth sign-in; `vulcan mcp --transport http` has no OAuth.
    #[cfg_attr(not(feature = "oauth"), allow(dead_code))]
    pub public_url: Option<String>,
    /// Overrides the issuer's stored client secret (tests).
    #[cfg_attr(not(feature = "oauth"), allow(dead_code))]
    pub oauth_local_client_secret: Option<String>,
    /// Overrides the subject tokens are issued to; defaults to the identity.
    #[cfg_attr(not(feature = "oauth"), allow(dead_code))]
    pub oauth_local_subject: Option<String>,
    #[cfg_attr(not(feature = "oauth"), allow(dead_code))]
    pub oauth_dcr_allowed_redirect_host: Vec<String>,
    /// Override the discovered sign-in endpoints (tests).
    #[cfg_attr(not(feature = "oauth"), allow(dead_code))]
    pub oauth_indieauth_authorization_endpoint: Option<String>,
    #[cfg_attr(not(feature = "oauth"), allow(dead_code))]
    pub oauth_indieauth_token_endpoint: Option<String>,
    /// The named remote's sign-in identity; with it the listener runs OAuth.
    #[cfg_attr(not(feature = "oauth"), allow(dead_code))]
    pub oauth_indieauth_me: Option<String>,
    pub instance_id: Option<Ulid>,
    /// Reverse proxies whose `X-Forwarded-For` names the client.
    pub trusted_proxies: Vec<std::net::IpAddr>,
    #[cfg_attr(not(feature = "oauth"), allow(dead_code))]
    pub oauth_storage_dir: Option<PathBuf>,
    #[cfg_attr(not(feature = "oauth"), allow(dead_code))]
    pub oauth_credentials: Option<vulcan_daemon::mcp_credentials::McpRemoteCredentials>,
    pub request_timeout: Duration,
}

#[derive(Debug, Clone)]
struct McpServerCore {
    inner: McpProtocolCore,
}

impl Deref for McpServerCore {
    type Target = McpProtocolCore;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl DerefMut for McpServerCore {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

#[cfg(test)]
type McpHttpSession = HostedMcpHttpSession<McpServerCore>;

#[cfg(feature = "oauth")]
#[derive(Debug, Clone)]
struct ResidentMcpScheduling {
    scheduler: Arc<MutationScheduler>,
    runtime: tokio::runtime::Handle,
}

#[derive(Debug, Clone)]
struct McpHttpServerContext {
    inner: McpHttpHost<McpServerCore>,
    #[cfg(feature = "oauth")]
    hosted: Option<HostedMcpExecution>,
    #[cfg(all(test, feature = "oauth"))]
    indieauth_exchange: Option<IndieAuthExchange>,
}

impl Deref for McpHttpServerContext {
    type Target = McpHttpHost<McpServerCore>;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl DerefMut for McpHttpServerContext {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

pub(crate) fn build_mcp_tool_definitions(
    paths: &VaultPaths,
    requested_profile: Option<&str>,
) -> Result<McpToolsReport, CliError> {
    let tools = build_mcp_tool_registry_entries(paths, requested_profile)?
        .into_iter()
        .map(|tool| tool.to_mcp_definition())
        .collect::<Vec<_>>();

    Ok(McpToolsReport {
        protocol_version: vulcan_app::mcp_core::MCP_MODERN_VERSION.to_string(),
        tools,
    })
}

pub(crate) fn build_openai_tool_registry_entries(
    paths: &VaultPaths,
    requested_profile: Option<&str>,
) -> Result<Vec<ToolRegistryEntry>, CliError> {
    build_mcp_tool_registry_entries(paths, requested_profile)
}

pub(crate) fn run_mcp(
    paths: &VaultPaths,
    requested_profile: Option<&str>,
    transport_arg: McpTransportArg,
    http_options: &McpHttpOptions,
) -> Result<(), CliError> {
    match transport_arg {
        McpTransportArg::Stdio => {
            run_mcp_stdio_server(paths, requested_profile, http_options.request_timeout)
        }
        McpTransportArg::Http => run_mcp_http_server(paths, requested_profile, http_options),
    }
}

#[cfg(feature = "oauth")]
pub(crate) fn run_named_mcp_remote(
    process: &DaemonProcessContext,
    remote: &McpRemoteDefinition,
) -> Result<(), CliError> {
    run_named_mcp_remote_inner(process, remote, None, None, None)
}

#[cfg(feature = "oauth")]
#[allow(clippy::too_many_lines)] // Keeps instance ownership, executor recovery, and listener startup together.
fn run_named_mcp_remote_inner(
    process: &DaemonProcessContext,
    remote: &McpRemoteDefinition,
    stop: Option<&ShutdownSignal>,
    ready: Option<&dyn Fn(SocketAddr) -> Result<(), CliError>>,
    resident: Option<ResidentMcpScheduling>,
) -> Result<(), CliError> {
    run_named_mcp_remote_with_endpoints(process, remote, stop, ready, resident, None, None, None)
}

#[cfg(feature = "oauth")]
#[allow(clippy::too_many_lines)] // Keeps the validated named definition and shared listener startup together.
#[allow(clippy::too_many_arguments)] // Test-only IndieAuth exchange seam extends the existing startup inputs.
fn run_named_mcp_remote_with_endpoints(
    process: &DaemonProcessContext,
    remote: &McpRemoteDefinition,
    stop: Option<&ShutdownSignal>,
    ready: Option<&dyn Fn(SocketAddr) -> Result<(), CliError>>,
    resident: Option<ResidentMcpScheduling>,
    indieauth_endpoints: Option<&(String, String)>,
    foreground_scheduler: Option<Arc<MutationScheduler>>,
    indieauth_exchange: Option<IndieAuthExchange>,
) -> Result<(), CliError> {
    #[cfg(not(test))]
    let _ = indieauth_exchange;
    let mut vaults = BTreeMap::new();
    for vault in &remote.vaults {
        let registration = process
            .registry
            .show(&vault.wiki_id)
            .map_err(CliError::operation)?
            .registration;
        vaults.insert(
            vault.wiki_id.clone(),
            NamedMcpVaultRuntime {
                paths: VaultPaths::new(registration.path),
                ceiling_profile: vault.ceiling_profile.clone(),
                default_profile: vault.default_profile.clone(),
            },
        );
    }
    let first = vaults.values().next().ok_or_else(|| {
        CliError::operation("named MCP remote must expose at least one registered vault")
    })?;
    let paths = first.paths.clone();
    let default_profile = first.default_profile.clone();
    let McpRemoteAuthentication::IndieAuth { identity } = &remote.authentication;
    let endpoint = public_url_path(&remote.public_url)?;
    let storage_dir = process
        .state_root
        .join("mcp-remotes")
        .join(remote.id.as_str());
    let _runtime_lock = acquire_named_remote_runtime_lock(&storage_dir, remote)?;
    let current = process
        .registry
        .show_mcp_remote(&remote.id)
        .map_err(CliError::operation)?;
    if current != *remote {
        return Err(CliError::operation(format!(
            "named MCP remote `{}` changed while starting; retry with the current definition",
            remote.id
        )));
    }
    for vault in vaults.values() {
        // Check for an interrupted batch before taking the vault write lock: a
        // sync blocked on an unreachable remote can hold that lock for minutes,
        // and waiting for it here would miss the listener's readiness deadline
        // and take the whole daemon down with it.
        // A scan also rolls back an interrupted journaled change, such as a
        // TaskNotes conversion or archive move.
        if vault.paths.vulcan_dir().exists()
            && ((vulcan_core::ordinary_write::ordinary_write_batch_may_be_pending(&vault.paths)
                && vulcan_core::ordinary_write::recover_ordinary_write_batch(&vault.paths)
                    .map_err(CliError::operation)?
                    .is_some())
                || vulcan_core::rewrite_journal::rewrite_journal_may_be_pending(&vault.paths))
        {
            vulcan_core::scan_vault(&vault.paths, vulcan_core::ScanMode::Incremental)
                .map_err(CliError::operation)?;
        }
    }
    let foreground_runtime = if resident.is_none() {
        Some(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(CliError::operation)?,
        )
    } else {
        None
    };
    let scheduler = if let Some(resident) = resident.as_ref() {
        Arc::clone(&resident.scheduler)
    } else if let Some(scheduler) = foreground_scheduler {
        scheduler
    } else {
        Arc::new(
            MutationScheduler::new(MutationSchedulerConfig::default())
                .map_err(CliError::operation)?,
        )
    };
    let runtime = resident.map_or_else(
        || {
            foreground_runtime
                .as_ref()
                .expect("foreground runtime exists")
                .handle()
                .clone()
        },
        |resident| resident.runtime,
    );
    let ledger = Arc::new(HostedJobLedger::at(storage_dir.join("operations")));
    ledger
        .recover_interrupted(current_unix_millis())
        .map_err(CliError::operation)?;
    let hosted = HostedMcpExecution {
        executor: Arc::new(HostedExecutor::new(Arc::clone(&scheduler), ledger)),
        scheduler,
        runtime,
    };
    let options = McpHttpOptions {
        bind: remote.bind.clone(),
        endpoint,
        auth_token: None,
        public_url: Some(remote.public_url.clone()),
        oauth_local_client_secret: None,
        oauth_local_subject: None,
        oauth_dcr_allowed_redirect_host: remote.redirect_hosts.clone(),
        oauth_indieauth_authorization_endpoint: indieauth_endpoints.map(|item| item.0.clone()),
        oauth_indieauth_token_endpoint: indieauth_endpoints.map(|item| item.1.clone()),
        oauth_indieauth_me: Some(identity.clone()),
        instance_id: Some(remote.instance_id),
        trusted_proxies: remote.trusted_proxies.clone(),
        oauth_storage_dir: Some(storage_dir),
        oauth_credentials: Some(vulcan_daemon::mcp_credentials::McpRemoteCredentials::at(
            &process.state_root,
            remote,
        )),
        request_timeout: DEFAULT_MCP_REQUEST_TIMEOUT,
    };
    run_mcp_http_server_with_named_runtime(
        &paths,
        Some(&default_profile),
        &options,
        NamedMcpRuntime {
            remote_id: remote.id.clone(),
            vaults,
            authorization_store: McpAuthorizationStore::at(&process.state_root),
            pairing: remote.pairing.as_ref().map(|_| {
                // Read afresh at each check: disabling pairing in
                // daemon.toml stops requests already waiting.
                let registry = process.registry.clone();
                let id = remote.id.clone();
                Arc::new(vulcan_daemon::hub_pairing::Pairing::new(
                    Arc::new(move || {
                        registry
                            .show_mcp_remote(&id)
                            .ok()
                            .and_then(|remote| remote.pairing)
                    }),
                    identity.clone(),
                    vulcan_app::request_log::LocalRequestLog::for_device().map(|log| {
                        Arc::new(log) as Arc<dyn vulcan_app::request_log::RequestLogSink>
                    }),
                ))
            }),
        },
        McpHttpLifecycle {
            stop,
            ready,
            hosted: Some(hosted),
            #[cfg(test)]
            indieauth_exchange,
        },
    )
}

#[cfg(feature = "oauth")]
#[derive(Debug)]
enum ResidentMcpEvent {
    Ready(String),
    Exited(String, Result<(), String>),
}

#[cfg(feature = "oauth")]
#[allow(clippy::too_many_lines)] // Wires each named listener into one aggregate supervised service.
pub(crate) fn resident_named_mcp_service(
    process: &DaemonProcessContext,
    remotes: &[McpRemoteDefinition],
    scheduler: Arc<MutationScheduler>,
    runtime: tokio::runtime::Handle,
) -> Result<Option<ServiceRegistration>, CliError> {
    resident_named_mcp_service_with_endpoints(process, remotes, scheduler, runtime, None, None)
}

#[cfg(feature = "oauth")]
#[allow(clippy::too_many_lines)] // Wires each named listener into one aggregate supervised service.
fn resident_named_mcp_service_with_endpoints(
    process: &DaemonProcessContext,
    remotes: &[McpRemoteDefinition],
    scheduler: Arc<MutationScheduler>,
    runtime: tokio::runtime::Handle,
    indieauth_endpoints: Option<(String, String)>,
    indieauth_exchange: Option<IndieAuthExchange>,
) -> Result<Option<ServiceRegistration>, CliError> {
    if remotes.is_empty() {
        return Ok(None);
    }
    let definition = ServiceDefinition {
        id: ServiceId::parse("listener.mcp-remotes").map_err(CliError::operation)?,
        service_kind: "listener".to_string(),
        scope: ServiceScope::Global,
        enabled: true,
        required: true,
        dependencies: vec![ServiceId::parse("worker.sync-trigger").map_err(CliError::operation)?],
        restart: RestartPolicy::Never,
        disabled_reason: None,
    };
    let process = process.clone();
    let remotes = remotes.to_vec();
    Ok(Some(ServiceRegistration::new(definition, move |service| {
        let (sender, receiver) = mpsc::channel::<ResidentMcpEvent>();
        let mut handles = Vec::with_capacity(remotes.len());
        for remote in remotes.clone() {
            let sender = sender.clone();
            let stop = Arc::clone(service.stop());
            let process = process.clone();
            let name = remote.id.to_string();
            let hosted = ResidentMcpScheduling {
                scheduler: Arc::clone(&scheduler),
                runtime: runtime.clone(),
            };
            let indieauth_endpoints = indieauth_endpoints.clone();
            let handle = match thread::Builder::new()
                .name(format!("mcp-remote-{name}"))
                .spawn(move || {
                    let on_ready = |_address| {
                        sender
                            .send(ResidentMcpEvent::Ready(name.clone()))
                            .map_err(CliError::operation)
                    };
                    report_resident_mcp_listener_exit(&sender, name.clone(), || {
                        run_named_mcp_remote_with_endpoints(
                            &process,
                            &remote,
                            Some(&stop),
                            Some(&on_ready),
                            Some(hosted),
                            indieauth_endpoints.as_ref(),
                            None,
                            indieauth_exchange,
                        )
                    });
                }) {
                Ok(handle) => handle,
                Err(error) => {
                    return Err(finish_failed_resident_mcp_startup(
                        service.stop(),
                        handles,
                        format!("failed to spawn named MCP remote: {error}"),
                    ));
                }
            };
            handles.push(handle);
        }
        drop(sender);
        let expected = remotes.iter().map(|remote| remote.id.to_string()).collect();
        if let Err(error) = await_resident_mcp_readiness(
            &receiver,
            &expected,
            Instant::now() + Duration::from_secs(8),
        ) {
            return Err(finish_failed_resident_mcp_startup(
                service.stop(),
                handles,
                error,
            ));
        }
        if let Err(error) = service.ready() {
            return Err(finish_failed_resident_mcp_startup(
                service.stop(),
                handles,
                error,
            ));
        }
        loop {
            if service.stop().wait_timeout(Duration::from_millis(50)) {
                break;
            }
            match receiver.try_recv() {
                Ok(ResidentMcpEvent::Exited(name, result)) => {
                    return Err(finish_failed_resident_mcp_startup(
                        service.stop(),
                        handles,
                        format!(
                            "named MCP remote `{name}` stopped unexpectedly: {}",
                            result
                                .err()
                                .unwrap_or_else(|| "listener exited".to_string())
                        ),
                    ));
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(finish_failed_resident_mcp_startup(
                        service.stop(),
                        handles,
                        "named MCP listeners disconnected unexpectedly".to_string(),
                    ));
                }
                Ok(ResidentMcpEvent::Ready(_)) | Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        join_resident_mcp_threads(handles)
    })))
}

#[cfg(feature = "oauth")]
fn report_resident_mcp_listener_exit<F>(
    sender: &mpsc::Sender<ResidentMcpEvent>,
    name: String,
    run: F,
) where
    F: FnOnce() -> Result<(), CliError>,
{
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
        .map_err(|_| "listener panicked".to_string())
        .and_then(|result| result.map_err(|error| error.message));
    let _ = sender.send(ResidentMcpEvent::Exited(name, result));
}

#[cfg(feature = "oauth")]
fn await_resident_mcp_readiness(
    receiver: &mpsc::Receiver<ResidentMcpEvent>,
    expected: &BTreeSet<String>,
    deadline: Instant,
) -> Result<(), String> {
    let mut pending = expected.clone();
    while !pending.is_empty() {
        match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(ResidentMcpEvent::Ready(name)) => {
                if !expected.contains(&name) {
                    return Err(format!(
                        "unexpected named MCP remote `{name}` reported readiness"
                    ));
                }
                pending.remove(&name);
            }
            Ok(ResidentMcpEvent::Exited(name, result)) => {
                return Err(format!(
                    "named MCP remote `{name}` stopped during startup: {}",
                    result
                        .err()
                        .unwrap_or_else(|| "listener exited".to_string())
                ));
            }
            Err(error) => return Err(format!("named MCP listener startup timed out: {error}")),
        }
    }
    loop {
        match receiver.try_recv() {
            Ok(ResidentMcpEvent::Exited(name, result)) => {
                return Err(format!(
                    "named MCP remote `{name}` stopped during startup: {}",
                    result
                        .err()
                        .unwrap_or_else(|| "listener exited".to_string())
                ));
            }
            Ok(ResidentMcpEvent::Ready(_)) => {}
            Err(mpsc::TryRecvError::Empty) => return Ok(()),
            Err(mpsc::TryRecvError::Disconnected) => {
                return Err("named MCP listeners disconnected during startup".to_string());
            }
        }
    }
}

#[cfg(feature = "oauth")]
fn finish_failed_resident_mcp_startup(
    stop: &ShutdownSignal,
    handles: Vec<thread::JoinHandle<()>>,
    error: String,
) -> String {
    stop.cancel();
    match join_resident_mcp_threads(handles) {
        Ok(()) => error,
        Err(join_error) => format!("{error}; {join_error}"),
    }
}

#[cfg(feature = "oauth")]
fn join_resident_mcp_threads(handles: Vec<thread::JoinHandle<()>>) -> Result<(), String> {
    let mut first_error = None;
    for handle in handles {
        if handle.join().is_err() && first_error.is_none() {
            first_error = Some("named MCP listener thread panicked".to_string());
        }
    }
    first_error.map_or(Ok(()), Err)
}

pub(crate) fn acquire_named_remote_runtime_lock(
    storage_dir: &Path,
    remote: &McpRemoteDefinition,
) -> Result<fs::File, CliError> {
    fs::create_dir_all(storage_dir).map_err(CliError::operation)?;
    let path = storage_dir.join("runtime.lock");
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&path).map_err(CliError::operation)?;
    file.try_lock_exclusive().map_err(|error| {
        CliError::operation(format!(
            "named MCP remote `{}` is already running or its runtime lock at {} is unavailable: {error}",
            remote.id,
            path.display()
        ))
    })?;
    Ok(file)
}

#[cfg(not(feature = "oauth"))]
pub(crate) fn run_named_mcp_remote(
    _process: &DaemonProcessContext,
    _remote: &McpRemoteDefinition,
) -> Result<(), CliError> {
    Err(CliError::operation(
        "named MCP remotes require a build with the `oauth` feature enabled",
    ))
}

#[cfg(feature = "oauth")]
fn public_url_path(public_url: &str) -> Result<String, CliError> {
    let (_, rest) = public_url
        .split_once("://")
        .ok_or_else(|| CliError::operation("named MCP public URL must be absolute"))?;
    let path = rest.find('/').map_or("/mcp", |index| &rest[index..]);
    if path.contains(['?', '#']) {
        return Err(CliError::operation(
            "named MCP public URL must not contain a query or fragment",
        ));
    }
    Ok(normalize_mcp_http_endpoint(path))
}

/// Lets `sync_refresh` and `sync_resume` reach the daemon from this
/// process; inside the daemon its own host is already installed.
fn install_mcp_sync_host() -> Option<vulcan_app::mcp_sync::SyncHostRegistration> {
    let context = DaemonProcessContext::user_default().ok()?;
    vulcan_app::mcp_sync::install_sync_host(Box::new(
        vulcan_daemon::mcp_sync_host::RegistrySyncHost::in_process(context),
    ))
}

/// Record the core's requests in the device's request log, built once per
/// process from `daemon.toml`'s `[request_log]` and shared by its sessions.
fn install_request_log(
    core: &mut vulcan_app::mcp_session_protocol::McpProtocolCore,
    server: impl Into<String>,
) {
    static SINK: std::sync::OnceLock<Option<Arc<dyn vulcan_app::request_log::RequestLogSink>>> =
        std::sync::OnceLock::new();
    let sink = SINK.get_or_init(|| {
        let config = vulcan_daemon::registry::WikiRegistry::user_default()
            .and_then(|registry| registry.load())
            .ok()
            .and_then(|config| config.request_log);
        let sink = vulcan_app::request_log::device_request_log(config.as_ref()).or_else(|error| {
            // A broken stream setting keeps the local log.
            eprintln!("vulcan: {error}; logging MCP requests locally only");
            vulcan_app::request_log::device_request_log(None)
        });
        sink.ok().flatten().map(|inner| {
            Arc::new(ReportingRequestLog {
                inner,
                reported: std::sync::atomic::AtomicBool::new(false),
            }) as Arc<dyn vulcan_app::request_log::RequestLogSink>
        })
    });
    if let Some(sink) = sink {
        core.set_request_log(Arc::clone(sink), server);
    }
}

/// The device request log, reporting its first failure on standard error
/// (never standard output, which a stdio server speaks MCP on).
struct ReportingRequestLog {
    inner: Arc<dyn vulcan_app::request_log::RequestLogSink>,
    reported: std::sync::atomic::AtomicBool,
}

impl vulcan_app::request_log::RequestLogSink for ReportingRequestLog {
    fn keep_arguments(&self, bytes: &[u8]) -> bool {
        self.inner.keep_arguments(bytes)
    }

    fn record(&self, record: &vulcan_app::request_log::RequestRecord) -> Result<(), String> {
        let result = self.inner.record(record);
        if let Err(error) = &result {
            if !self
                .reported
                .swap(true, std::sync::atomic::Ordering::Relaxed)
            {
                eprintln!("vulcan: cannot write the MCP request log: {error}");
            }
        }
        result
    }
}

fn run_mcp_stdio_server(
    paths: &VaultPaths,
    requested_profile: Option<&str>,
    request_timeout: Duration,
) -> Result<(), CliError> {
    let _sync_host = install_mcp_sync_host();
    let mut server = McpServerCore::new(paths, requested_profile)?;
    let grant = vulcan_app::hub::fixed_grant_name("stdio");
    server.inner.set_grant(grant.clone(), grant);
    install_request_log(&mut server.inner, "stdio");
    // The server lives as long as its client: keep what renders reuse.
    server
        .inner
        .retain_renders(Arc::new(vulcan_app::routed::render::RetainedRenders::new(
            paths,
        )));
    stdio::serve(
        server,
        request_timeout,
        io::stdin().lock(),
        Box::new(io::stdout()),
    )
    .map_err(CliError::operation)
}

fn run_mcp_http_server(
    paths: &VaultPaths,
    requested_profile: Option<&str>,
    options: &McpHttpOptions,
) -> Result<(), CliError> {
    run_mcp_http_server_inner(
        paths,
        requested_profile,
        options,
        #[cfg(feature = "oauth")]
        None,
        McpHttpLifecycle::default(),
    )
}

#[cfg(feature = "oauth")]
fn run_mcp_http_server_with_named_runtime(
    paths: &VaultPaths,
    requested_profile: Option<&str>,
    options: &McpHttpOptions,
    named_runtime: NamedMcpRuntime,
    lifecycle: McpHttpLifecycle<'_>,
) -> Result<(), CliError> {
    run_mcp_http_server_inner(
        paths,
        requested_profile,
        options,
        Some(named_runtime),
        lifecycle,
    )
}

#[allow(clippy::too_many_lines)] // Keeps listener setup and its lifecycle in one place.
fn run_mcp_http_server_inner(
    paths: &VaultPaths,
    requested_profile: Option<&str>,
    options: &McpHttpOptions,
    #[cfg(feature = "oauth")] named_runtime: Option<NamedMcpRuntime>,
    lifecycle: McpHttpLifecycle<'_>,
) -> Result<(), CliError> {
    let _sync_host = install_mcp_sync_host();
    #[cfg(feature = "oauth")]
    let oauth = build_mcp_oauth_validator(paths, options)?;
    #[cfg(feature = "oauth")]
    let auth_enabled = options.auth_token.is_some() || oauth.is_some();
    #[cfg(not(feature = "oauth"))]
    let auth_enabled = options.auth_token.is_some();
    let bind_addr = parse_mcp_http_bind_addr(&options.bind, auth_enabled)?;
    let endpoint = normalize_mcp_http_endpoint(&options.endpoint);
    let listener = vulcan_daemon::mcp_transport::McpHttpListener::bind(bind_addr)
        .map_err(CliError::operation)?;
    let addr = listener.local_addr();
    eprintln!("MCP HTTP server listening on http://{addr}{endpoint}");
    let mut watched = Vec::new();
    if lifecycle.stop.is_none() {
        watched.push(paths.clone());
        #[cfg(feature = "oauth")]
        if let Some(named) = named_runtime.as_ref() {
            for vault in named.vaults.values() {
                if vault.paths.vault_root() != paths.vault_root() {
                    watched.push(vault.paths.clone());
                }
            }
        }
    }
    // A named remote keeps its web sessions in the daemon's state, so a
    // restart signs no one out.
    #[cfg(feature = "oauth")]
    let hub_web = named_runtime
        .as_ref()
        .map_or_else(Default::default, |named| {
            vulcan_daemon::hub_web::HubWebSessions::persistent(
                named.authorization_store.clone(),
                named.remote_id.clone(),
            )
        });
    #[cfg(not(feature = "oauth"))]
    let hub_web = vulcan_daemon::hub_web::HubWebSessions::default();
    let context = McpHttpServerContext {
        #[cfg(feature = "oauth")]
        hosted: lifecycle.hosted,
        #[cfg(all(test, feature = "oauth"))]
        indieauth_exchange: lifecycle.indieauth_exchange,
        inner: McpHttpHost {
            paths: paths.clone(),
            renders: std::sync::Arc::new(vulcan_app::routed::render::RetainedRenders::new(paths)),
            hub_web: std::sync::Arc::new(hub_web),
            admin: vulcan_daemon::web_admin::AdminSource::user_default(),
            // The daemon's listener claims co-edited notes as `daemon`.
            collab: std::sync::Arc::new(
                vulcan_app::collab::service::CollabService::with_reporter(
                    if lifecycle.stop.is_some() { "daemon" } else { "app" },
                    vulcan_app::collab::CollabSettings::for_vault(paths).max_connections,
                    Arc::new(|message| eprintln!("co-editing: {message}")),
                ),
            ),
            requested_profile: requested_profile.map(ToOwned::to_owned),
            endpoint,
            auth_token: options.auth_token.clone(),
            #[cfg(feature = "oauth")]
            oauth,
            bind_addr: addr,
            trusted_proxies: options.trusted_proxies.clone(),
            instance_id: match options.instance_id {
                Some(instance_id) => instance_id,
                None => Ulid::new(),
            },
            sessions: Arc::new(McpSessionRegistry::new()),
            operations: Arc::default(),
            #[cfg(feature = "oauth")]
            oauth_codes: Arc::new(McpAuthorizationCodeMap::default()),
            #[cfg(feature = "oauth")]
            oauth_clients: Arc::new(match options.oauth_credentials.as_ref() {
                Some(credentials) => credentials
                    .client_registry(oauth_clients_path(paths, options))
                    .map_err(CliError::operation)?,
                None => OAuthClientRegistry::at(oauth_clients_path(paths, options))
                    .map_err(CliError::operation)?,
            }),
            #[cfg(feature = "oauth")]
            oauth_pending_indieauth: Arc::new(Mutex::new(BTreeMap::new())),
            #[cfg(feature = "oauth")]
            oauth_pending_consent: Arc::new(Mutex::new(BTreeMap::new())),
            #[cfg(feature = "oauth")]
            oauth_dcr_enabled: options.oauth_indieauth_me.is_some(),
            #[cfg(feature = "oauth")]
            // Empty means any valid redirect; consent shows where it goes.
            oauth_dcr_allowed_redirect_hosts: options.oauth_dcr_allowed_redirect_host.clone(),
            #[cfg(feature = "oauth")]
            oauth_indieauth: build_indieauth_config(options)?,
            #[cfg(feature = "oauth")]
            named_runtime,
            request_timeout: options.request_timeout,
        },
    };

    let Some(stop) = lifecycle.stop else {
        let instance_id = context.inner.instance_id;
        return run_mcp_http_temporary_host(
            listener,
            context,
            instance_id,
            watched,
            lifecycle.ready,
        );
    };
    if let Some(ready) = lifecycle.ready {
        ready(addr)?;
    }
    serve_mcp_http(&listener, Some(stop), context).map_err(CliError::operation)
}

fn serve_mcp_http(
    listener: &vulcan_daemon::mcp_transport::McpHttpListener,
    stop: Option<&ShutdownSignal>,
    context: McpHttpServerContext,
) -> io::Result<()> {
    let handler_context = context.clone();
    // Co-edited documents left by a crash are recovered as soon as the
    // listener serves their vaults (design §6.6).
    let collab = Arc::clone(&context.collab);
    let vaults = served_vaults(&context);
    std::thread::spawn(move || {
        for paths in vaults {
            collab.serve_vault(&paths);
        }
    });
    let collab = Arc::clone(&context.collab);
    // The listener that serves `/notify/<vault>` marks itself alive from
    // here, after it bound and until its accept loop ends, so forwarding
    // devices are not reported stale for time it was down (central sync
    // notifications §6.3).
    let alive_root = stop
        .is_some()
        .then(|| context.admin.process.as_ref())
        .flatten()
        .map(|process| process.state_root.clone());
    let done = std::sync::atomic::AtomicBool::new(false);
    let result = std::thread::scope(|scope| {
        if let (Some(state_root), Some(stop)) = (alive_root.as_deref(), stop) {
            let done = &done;
            scope.spawn(move || {
                vulcan_daemon::notify_ingress::run_alive_marks(state_root, stop, done);
            });
        }
        let result = listener.serve_draining(
            stop,
            move |request, stream| {
                if let Err(error) = handle_mcp_http_connection(&handler_context, request, stream) {
                    let response =
                        mcp_http_json_error_response(500, error.to_string(), Value::Null);
                    let _ = stream.respond(response);
                }
            },
            // Before the listener stops, editors are told and every document
            // flushes (design §6.7).
            Some(Box::new(move || {
                collab.drain(std::time::Instant::now() + Duration::from_secs(10));
            })),
        );
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        result
    });
    close_mcp_http_sessions(&context);
    result
}

/// A foreground `vulcan mcp --transport http` invocation: the listener
/// (`endpoint.mcp/<instance-id>`, required) and one index watcher per served
/// vault (`observation.vault/temporary-mcp-<n>`, optional and independent of
/// listener readiness, as before) run in an ephemeral host. A failed watcher
/// is reported and leaves the listener serving; a failed listener stops the
/// invocation with its error.
fn run_mcp_http_temporary_host(
    listener: vulcan_daemon::mcp_transport::McpHttpListener,
    context: McpHttpServerContext,
    instance_id: Ulid,
    watched: Vec<VaultPaths>,
    ready: Option<&dyn Fn(SocketAddr) -> Result<(), CliError>>,
) -> Result<(), CliError> {
    let addr = listener.local_addr();
    let scope = ServiceScope::Instance {
        instance_id: format!("temporary-mcp-{instance_id}").to_ascii_lowercase(),
    };
    let mut registrations = watched
        .into_iter()
        .enumerate()
        .map(|(index, paths)| {
            ServiceId::parse(format!("observation.vault/temporary-mcp-{index}"))
                .map(|id| mcp_index_watch_service(id, scope.clone(), paths))
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(CliError::operation)?;
    let listener = Arc::new(Mutex::new(Some(listener)));
    registrations.push(ServiceRegistration::new(
        ServiceDefinition {
            id: ServiceId::parse(format!("endpoint.mcp/{instance_id}").to_ascii_lowercase())
                .map_err(CliError::operation)?,
            service_kind: "listener".to_string(),
            scope,
            enabled: true,
            required: true,
            dependencies: Vec::new(),
            restart: RestartPolicy::Never,
            disabled_reason: None,
        },
        move |service| {
            let listener = listener
                .lock()
                .map_err(|_| "MCP HTTP listener state is unavailable".to_string())?
                .take()
                .ok_or_else(|| "MCP HTTP listener was already consumed".to_string())?;
            service.ready()?;
            serve_mcp_http(&listener, Some(service.stop()), context.clone())
                .map_err(|error| format!("MCP HTTP listener failed: {error}"))
        },
    ));
    let stop = Arc::new(ShutdownSignal::default());
    let host = HostSupervisor::start_with_signal(
        registrations,
        Duration::from_secs(10),
        Arc::clone(&stop),
    )
    .map_err(CliError::operation)?;
    if let Some(ready) = ready {
        if let Err(error) = ready(addr) {
            let _ = host.shutdown();
            return Err(error);
        }
    }
    while !stop.wait_timeout(Duration::from_secs(1)) {}
    let failed = host
        .status_handle()
        .statuses()
        .map_err(CliError::operation)?
        .into_iter()
        .find(|status| status.state == ServiceLifecycleState::Failed && status.required);
    host.shutdown().map_err(CliError::operation)?;
    match failed {
        Some(failed) => Err(CliError::operation(format!(
            "temporary service `{}` failed: {}",
            failed.id,
            failed
                .last_failure
                .map_or_else(|| "unknown failure".to_string(), |failure| failure.detail)
        ))),
        None => Ok(()),
    }
}

/// The vaults a listener serves: its own, and a named remote's.
fn served_vaults(context: &McpHttpServerContext) -> Vec<VaultPaths> {
    #[cfg_attr(not(feature = "oauth"), allow(unused_mut))]
    let mut vaults = vec![context.paths.clone()];
    #[cfg(feature = "oauth")]
    if let Some(named) = context.named_runtime.as_ref() {
        for vault in named.vaults.values() {
            if vault.paths.vault_root() != context.paths.vault_root() {
                vaults.push(vault.paths.clone());
            }
        }
    }
    vaults
}

fn close_mcp_http_sessions(context: &McpHttpServerContext) {
    context.sessions.close_all();
}

#[cfg(all(test, feature = "oauth"))]
fn admit_mcp_http_session(
    context: &McpHttpServerContext,
    session_id: String,
    session: Arc<McpHttpSession>,
) -> Result<(), McpHttpResponse> {
    context
        .sessions
        .admit(session_id, session)
        .map_err(session_admission_response)
}

#[cfg(all(test, feature = "oauth"))]
fn live_mcp_http_session(
    context: &McpHttpServerContext,
    session_id: &str,
) -> Option<Arc<McpHttpSession>> {
    context.sessions.live(session_id)
}

fn mcp_index_watch_service(
    id: ServiceId,
    scope: ServiceScope,
    paths: VaultPaths,
) -> ServiceRegistration {
    ServiceRegistration::new(
        ServiceDefinition {
            id,
            service_kind: "observation".to_string(),
            scope,
            enabled: true,
            required: false,
            dependencies: Vec::new(),
            restart: RestartPolicy::Never,
            disabled_reason: None,
        },
        move |service| {
            // Ready before the initial scan, which can outlast host startup on
            // a large vault; the listener serves meanwhile, as before.
            service.ready()?;
            // Another process may already keep this vault's index fresh; the
            // watcher then waits and takes over when that process exits.
            if let Ok(Some(owner)) = vulcan_core::index_owner::current_index_owner(&paths) {
                eprintln!("MCP index watcher following the index owner ({owner})");
            }
            let result = vulcan_core::watch::watch_vault_as_owner(
                &paths,
                &WatchOptions::default(),
                vulcan_core::index_owner::IndexOwnerKind::McpHttp,
                || service.stop().is_cancelled(),
                || eprintln!("MCP index watcher owns the vault index"),
                |report| -> Result<(), String> {
                    if report.startup {
                        eprintln!(
                            "MCP index watcher initialized: {} added, {} updated, {} unchanged, {} deleted",
                            report.summary.added,
                            report.summary.updated,
                            report.summary.unchanged,
                            report.summary.deleted
                        );
                    } else if report.summary.added + report.summary.updated + report.summary.deleted
                        > 0
                    {
                        eprintln!(
                            "MCP index watcher refreshed {} paths: {} added, {} updated, {} deleted",
                            report.paths.len(),
                            report.summary.added,
                            report.summary.updated,
                            report.summary.deleted
                        );
                    }
                    Ok(())
                },
            );
            result.map_err(|error| {
                eprintln!("MCP index watcher stopped: {error}");
                format!("MCP index watcher stopped: {error}")
            })
        },
    )
}

fn mcp_http_driver(
    context: &McpHttpServerContext,
) -> vulcan_daemon::mcp_http_driver::McpHttpDriver<'_, McpServerCore> {
    #[cfg(feature = "oauth")]
    let hosted = context.hosted.as_ref();
    #[cfg(not(feature = "oauth"))]
    let hosted = None;
    #[cfg(all(test, feature = "oauth"))]
    let exchange = context
        .indieauth_exchange
        .unwrap_or(default_indieauth_exchange);
    #[cfg(all(not(test), feature = "oauth"))]
    let exchange = default_indieauth_exchange;
    vulcan_daemon::mcp_http_driver::McpHttpDriver {
        inner: &context.inner,
        hosted,
        core_factory: |config| {
            let mut core = McpServerCore::new(&config.paths, config.permission_profile.as_deref())
                .map_err(|error| error.to_string())?;
            core.inner
                .set_authenticated_client(config.client_id, config.subject);
            core.inner.set_grant(config.grant_key, config.grant_name);
            install_request_log(&mut core.inner, config.server);
            Ok(core)
        },
        #[cfg(feature = "oauth")]
        indieauth_exchange: exchange,
    }
}

fn handle_mcp_http_connection(
    context: &McpHttpServerContext,
    request: &McpHttpRequest,
    stream: &mut McpHttpConnection,
) -> Result<(), CliError> {
    vulcan_daemon::mcp_http_driver::handle_mcp_http_connection(
        &mcp_http_driver(context),
        request,
        stream,
    )
    .map_err(CliError::operation)
}

#[cfg(all(test, feature = "oauth"))]
fn handle_named_mcp_operation_status(
    context: &McpHttpServerContext,
    authority: &McpSessionAuthority,
    operation_id: &str,
) -> McpHttpResponse {
    vulcan_daemon::mcp_http_driver::handle_named_mcp_operation_status(
        &mcp_http_driver(context),
        authority,
        operation_id,
    )
}

#[cfg(all(test, feature = "oauth"))]
fn handle_mcp_http_post(
    context: &McpHttpServerContext,
    request: &McpHttpRequest,
    authority: &McpSessionAuthority,
    payload: &Value,
) -> McpHttpResponse {
    vulcan_daemon::mcp_http_driver::handle_mcp_http_post(
        &mcp_http_driver(context),
        request,
        authority,
        payload,
    )
}

#[cfg(all(test, feature = "oauth"))]
fn resolve_mcp_http_session(
    context: &McpHttpServerContext,
    request: &McpHttpRequest,
    payload: &Value,
    authority: &McpSessionAuthority,
) -> Result<ResolvedMcpSession<McpServerCore>, McpHttpResponse> {
    vulcan_daemon::mcp_http_driver::resolve_mcp_http_session(
        &mcp_http_driver(context),
        request,
        payload,
        authority,
    )
}

#[cfg(all(test, feature = "oauth"))]
fn handle_mcp_http_sse(
    context: &McpHttpServerContext,
    request: &McpHttpRequest,
    authority: &McpSessionAuthority,
    stream: &mut McpHttpConnection,
) -> Result<(), CliError> {
    vulcan_daemon::mcp_http_driver::handle_mcp_http_sse(
        &mcp_http_driver(context),
        request,
        authority,
        stream,
    )
    .map_err(CliError::operation)
}

#[cfg(all(test, feature = "oauth"))]
fn authenticate_mcp_http_request(
    context: &McpHttpServerContext,
    request: &McpHttpRequest,
) -> Result<McpSessionAuthority, McpHttpResponse> {
    vulcan_daemon::mcp_http_driver::authenticate_mcp_http_request(
        &mcp_http_driver(context),
        request,
    )
}

impl McpServerCore {
    fn new(paths: &VaultPaths, requested_profile: Option<&str>) -> Result<Self, CliError> {
        // One core per session, stdio or HTTP: the session is starting.
        crate::signal_session_activity(paths.vault_root());
        Ok(Self {
            inner: McpProtocolCore::new(
                paths,
                requested_profile,
                McpProtocolHost {
                    command_help: resolve_command_help_for_mcp,
                    help_candidates: help_topic_completion_candidates,
                    server_version: crate::build_version(),
                },
            )
            .map_err(permission_error_to_cli)?,
        })
    }

    fn process_request_with_timeout(&mut self, request: Value, timeout: Duration) -> Vec<Value> {
        vulcan_daemon::mcp_execution::process_request_with_timeout(self, request, timeout)
    }

    #[cfg(test)]
    fn process_request(&mut self, request: Value) -> Vec<Value> {
        self.inner.process_request(request)
    }

    #[cfg(test)]
    fn process_http_request(&mut self, request: &Value) -> Result<McpHttpProcessResult, Value> {
        self.inner.process_http_request(request)
    }

    #[cfg(all(test, feature = "oauth"))]
    fn process_http_request_with_timeout(
        &mut self,
        request: Value,
        timeout: Duration,
        http_context: &McpHttpServerContext,
        inbound: &McpHttpRequest,
        authority: &McpSessionAuthority,
        cancellation: ExecutionCancellationToken,
    ) -> Result<McpHttpProcessResult, Value> {
        #[cfg(feature = "oauth")]
        let hosted = http_context.hosted.as_ref();
        #[cfg(not(feature = "oauth"))]
        let hosted = None;
        vulcan_daemon::mcp_execution::process_http_request_with_timeout(
            self,
            request,
            timeout,
            &http_context.inner,
            inbound,
            authority,
            &cancellation,
            hosted,
            None,
        )
    }
}

impl McpMethodHandler for McpServerCore {
    fn handle_method(
        &mut self,
        method: &str,
        params: Option<&Value>,
    ) -> Result<McpMethodOutcome, McpMethodError> {
        self.inner.handle_method(method, params)
    }

    fn list_changed_notifications(&mut self) -> Vec<Value> {
        self.inner.list_changed_notifications()
    }
}

impl vulcan_daemon::mcp_execution::McpRequestCore for McpServerCore {
    fn vault_paths(&self) -> &VaultPaths {
        self.inner.paths()
    }

    fn hub_feed(
        &self,
        session: Option<&str>,
        after: Option<u64>,
        limit: usize,
    ) -> Option<Result<vulcan_app::hub::FeedPage, vulcan_app::hub::HubError>> {
        self.inner.hub_feed(session, after, limit)
    }

    fn hub_api(
        &self,
        session: Option<&str>,
        request: &vulcan_app::hub::HubApiRequest<'_>,
    ) -> Option<vulcan_app::hub::HubApiResponse> {
        Some(self.inner.hub_api(session, request))
    }

    fn permission_grant(&self) -> vulcan_core::PermissionGrant {
        self.inner.selection().grant.clone()
    }

    fn attenuate_profile(&mut self) -> Result<(), String> {
        self.inner.attenuate_profile()
    }

    fn list_changed_notifications(&mut self) -> Vec<Value> {
        McpMethodHandler::list_changed_notifications(self)
    }

    fn offer_subscriptions(&mut self) {
        self.inner.offer_subscriptions();
    }

    fn keep_operations(
        &mut self,
        operations: Arc<dyn vulcan_app::mcp_operations::McpOperationLookup>,
    ) {
        self.inner.keep_operations(operations);
    }

    fn list_changes(&mut self) -> Vec<Value> {
        self.inner.list_changes()
    }

    fn set_notifier(&mut self, notifier: Option<vulcan_app::mcp_progress::McpNotifier>) {
        self.inner.set_notifier(notifier);
    }

    fn set_cancellation(
        &mut self,
        cancellation: Option<vulcan_app::execution::ExecutionCancellationToken>,
    ) {
        self.inner.set_cancellation(cancellation);
    }

    fn retain_renders(&mut self, renders: Arc<vulcan_app::routed::render::RetainedRenders>) {
        self.inner.retain_renders(renders);
    }

    fn process_request(&mut self, request: Value) -> Vec<Value> {
        self.inner.process_request(request)
    }

    fn process_http_request(&mut self, request: &Value) -> Result<McpHttpProcessResult, Value> {
        self.inner.process_http_request(request)
    }
}

fn resolve_command_help_for_mcp(
    topic_path: &[String],
) -> Result<mcp_help::HelpTopicReport, String> {
    resolve_help_topic(topic_path).map_err(|error| error.message)
}

fn parse_mcp_http_bind_addr(bind: &str, allow_remote: bool) -> Result<SocketAddr, CliError> {
    let addr = bind.parse::<SocketAddr>().map_err(|_| {
        CliError::operation("mcp bind address must be a socket address like 127.0.0.1:8765")
    })?;
    if !addr.ip().is_loopback() && !allow_remote {
        return Err(CliError::operation(
            "non-loopback MCP HTTP binds require --auth-token",
        ));
    }
    Ok(addr)
}

/// The OAuth issuer of a named remote's listener: Vulcan's own, with `IndieAuth`
/// sign-in for its identity and open client registration. Other listeners
/// have no OAuth.
#[cfg(feature = "oauth")]
fn build_mcp_oauth_validator(
    paths: &VaultPaths,
    options: &McpHttpOptions,
) -> Result<Option<McpOAuthMode>, CliError> {
    let Some(identity) = options.oauth_indieauth_me.as_deref() else {
        return Ok(None);
    };
    if options.auth_token.is_some() {
        return Err(CliError::operation(
            "a named remote's OAuth cannot be combined with --auth-token",
        ));
    }
    let public_url = options
        .public_url
        .as_deref()
        .ok_or_else(|| CliError::operation("a named remote needs its public URL"))?;
    let client_secret = match options.oauth_local_client_secret.as_deref() {
        Some(secret) => secret.to_string(),
        None => load_or_create_local_oauth_issuer_secret(paths, options)?,
    };
    LocalOAuthIssuer::from_config(LocalOAuthIssuerConfig {
        public_url: public_url.to_string(),
        client_id: "vulcan-mcp".to_string(),
        client_secret,
        signing_key: load_or_create_local_oauth_signing_key(paths, options)?,
        subject: options
            .oauth_local_subject
            .as_deref()
            .unwrap_or(identity)
            .to_string(),
        dcr_enabled: true,
    })
    .map(Arc::new)
    .map(Some)
    .map_err(CliError::operation)
}

#[cfg(all(test, feature = "oauth"))]
fn handle_mcp_oauth_route(
    context: &McpHttpServerContext,
    request: &McpHttpRequest,
    route: McpHttpRoute<'_>,
) -> McpHttpResponse {
    vulcan_daemon::mcp_http_driver::handle_mcp_oauth_route(
        &mcp_http_driver(context),
        request,
        route,
    )
}

#[cfg(all(test, feature = "oauth"))]
fn parse_query_params(query: &str) -> BTreeMap<String, String> {
    vulcan_daemon::mcp_oauth_routes::parse_oauth_params(query)
}

#[cfg(all(test, feature = "oauth"))]
fn oauth_authorization_server_metadata(
    context: &McpHttpServerContext,
    _oauth: &McpOAuthMode,
) -> Value {
    let request = McpHttpRequest {
        peer: None,
        cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
        method: "GET".to_string(),
        path: "/.well-known/oauth-authorization-server".to_string(),
        query: String::new(),
        headers: BTreeMap::new(),
        body: Vec::new(),
    };
    let response =
        handle_mcp_oauth_route(context, &request, McpHttpRoute::AuthorizationServerMetadata);
    serde_json::from_slice(&response.body).expect("OAuth metadata JSON")
}

#[cfg(all(test, feature = "oauth"))]
fn handle_local_oauth_register(
    context: &McpHttpServerContext,
    request: &McpHttpRequest,
) -> McpHttpResponse {
    handle_mcp_oauth_route(context, request, McpHttpRoute::LocalOAuthRegister)
}

#[cfg(all(test, feature = "oauth"))]
fn handle_local_oauth_token(
    context: &McpHttpServerContext,
    _issuer: &LocalOAuthIssuer,
    request: &McpHttpRequest,
) -> McpHttpResponse {
    handle_mcp_oauth_route(context, request, McpHttpRoute::LocalOAuthToken)
}

#[cfg(all(test, feature = "oauth"))]
fn handle_local_oauth_consent(
    context: &McpHttpServerContext,
    _issuer: &LocalOAuthIssuer,
    request: &McpHttpRequest,
) -> McpHttpResponse {
    handle_mcp_oauth_route(context, request, McpHttpRoute::LocalOAuthConsent)
}

#[cfg(all(test, feature = "oauth"))]
fn local_token_endpoint<'a>(
    context: &'a McpHttpServerContext,
    issuer: &'a LocalOAuthIssuer,
) -> McpLocalTokenEndpoint<'a> {
    context.inner.token_endpoint(issuer)
}

#[cfg(all(test, feature = "oauth"))]
fn handle_local_oauth_refresh(
    context: &McpHttpServerContext,
    issuer: &LocalOAuthIssuer,
    client_id: &str,
    params: &BTreeMap<String, String>,
) -> McpHttpResponse {
    local_token_endpoint(context, issuer).refresh(client_id, params)
}

#[cfg(all(test, feature = "oauth"))]
fn local_authorize_endpoint<'a>(
    context: &'a McpHttpServerContext,
    issuer: &'a LocalOAuthIssuer,
) -> McpAuthorizeEndpoint<'a> {
    context.inner.authorize_endpoint(
        issuer,
        context
            .indieauth_exchange
            .unwrap_or(default_indieauth_exchange),
    )
}

#[cfg(all(test, feature = "oauth"))]
fn local_consent_endpoint<'a>(
    context: &'a McpHttpServerContext,
    issuer: &'a LocalOAuthIssuer,
) -> McpConsentEndpoint<'a> {
    context.inner.consent_endpoint(issuer)
}

#[cfg(all(test, feature = "oauth"))]
fn create_named_connection_grant(
    context: &McpHttpServerContext,
    pending: &LocalOAuthPendingConsent,
    params: &BTreeMap<String, String>,
) -> Result<Option<String>, McpHttpResponse> {
    let issuer = context.oauth.as_ref().expect("OAuth test context");
    local_consent_endpoint(context, issuer).create_named_grant(pending, params)
}

#[cfg(all(test, feature = "oauth"))]
fn local_oauth_consent_form(
    context: &McpHttpServerContext,
    issuer: &LocalOAuthIssuer,
    transaction_id: &str,
    pending: &LocalOAuthPendingConsent,
) -> McpHttpResponse {
    local_authorize_endpoint(context, issuer).render_consent(transaction_id, pending)
}

#[cfg(all(test, feature = "oauth"))]
fn local_oauth_client_redirect_allowed(
    context: &McpHttpServerContext,
    issuer: &LocalOAuthIssuer,
    client_id: &str,
    redirect_uri: &str,
) -> bool {
    local_authorize_endpoint(context, issuer).client_redirect_allowed(client_id, redirect_uri)
}

#[cfg(feature = "oauth")]
fn oauth_clients_path(paths: &VaultPaths, options: &McpHttpOptions) -> PathBuf {
    options.oauth_storage_dir.as_ref().map_or_else(
        || paths.vulcan_dir().join("mcp-oauth-clients.json"),
        |directory| directory.join("oauth-clients.json"),
    )
}

#[cfg(feature = "oauth")]
fn oauth_issuer_secret_path(paths: &VaultPaths, options: &McpHttpOptions) -> PathBuf {
    options.oauth_storage_dir.as_ref().map_or_else(
        || paths.vulcan_dir().join("mcp-oauth-issuer-secret"),
        |directory| directory.join("oauth-issuer-secret"),
    )
}

#[cfg(feature = "oauth")]
fn oauth_signing_key_path(paths: &VaultPaths, options: &McpHttpOptions) -> PathBuf {
    options.oauth_storage_dir.as_ref().map_or_else(
        || paths.vulcan_dir().join("mcp-oauth-signing-key"),
        |directory| directory.join("oauth-signing-key"),
    )
}

#[cfg(feature = "oauth")]
fn generate_pkce_verifier() -> String {
    format!(
        "{}{}{}{}",
        Ulid::new(),
        Ulid::new(),
        Ulid::new(),
        Ulid::new()
    )
}

#[cfg(feature = "oauth")]
fn load_or_create_local_oauth_issuer_secret(
    paths: &VaultPaths,
    options: &McpHttpOptions,
) -> Result<String, CliError> {
    if let Some(credentials) = options.oauth_credentials.as_ref() {
        return credentials.issuer_secret().map_err(CliError::operation);
    }
    let path = oauth_issuer_secret_path(paths, options);
    if path.exists() {
        let secret = fs::read_to_string(&path).map_err(CliError::operation)?;
        let secret = secret.trim().to_string();
        if secret.is_empty() {
            return Err(CliError::operation(format!(
                "{} is empty; remove it so Vulcan can regenerate the OAuth issuer secret",
                path.display()
            )));
        }
        return Ok(secret);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(CliError::operation)?;
    }
    let secret = generate_pkce_verifier();
    write_secret_file(&path, &secret)?;
    Ok(secret)
}

#[cfg(feature = "oauth")]
fn load_or_create_local_oauth_signing_key(
    paths: &VaultPaths,
    options: &McpHttpOptions,
) -> Result<String, CliError> {
    if let Some(credentials) = options.oauth_credentials.as_ref() {
        return credentials.signing_key().map_err(CliError::operation);
    }
    load_or_create_secret_file(&oauth_signing_key_path(paths, options), "OAuth signing key")
}

#[cfg(feature = "oauth")]
fn load_or_create_secret_file(path: &Path, label: &str) -> Result<String, CliError> {
    if path.exists() {
        let secret = fs::read_to_string(path).map_err(CliError::operation)?;
        let secret = secret.trim().to_string();
        if secret.is_empty() {
            return Err(CliError::operation(format!(
                "{} is empty; remove it so Vulcan can regenerate the {label}",
                path.display()
            )));
        }
        return Ok(secret);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(CliError::operation)?;
    }
    let secret = generate_pkce_verifier();
    write_secret_file(path, &secret)?;
    Ok(secret)
}

#[cfg(all(unix, feature = "oauth"))]
fn write_secret_file(path: &Path, secret: &str) -> Result<(), CliError> {
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(CliError::operation)?;
    file.write_all(secret.as_bytes())
        .map_err(CliError::operation)?;
    file.write_all(b"\n").map_err(CliError::operation)
}

#[cfg(all(not(unix), feature = "oauth"))]
fn write_secret_file(path: &Path, secret: &str) -> Result<(), CliError> {
    fs::write(path, format!("{secret}\n")).map_err(CliError::operation)
}

#[cfg(feature = "oauth")]
fn build_indieauth_config(
    options: &McpHttpOptions,
) -> Result<Option<LocalOAuthIndieAuthConfig>, CliError> {
    if options.oauth_indieauth_authorization_endpoint.is_none()
        && options.oauth_indieauth_token_endpoint.is_none()
        && options.oauth_indieauth_me.is_none()
    {
        return Ok(None);
    }
    let discovered = match (
        options.oauth_indieauth_authorization_endpoint.as_ref(),
        options.oauth_indieauth_token_endpoint.as_ref(),
        options.oauth_indieauth_me.as_ref(),
    ) {
        (Some(_), Some(_), _) => None,
        (_, _, Some(me)) => Some(discover_indieauth_endpoints(me).map_err(CliError::operation)?),
        _ => {
            return Err(CliError::operation(
                "--oauth-indieauth-me is required unless both IndieAuth endpoints are provided",
            ))
        }
    };
    let authorization_endpoint = options
        .oauth_indieauth_authorization_endpoint
        .clone()
        .or_else(|| {
            discovered
                .as_ref()
                .map(|endpoints| endpoints.authorization_endpoint.clone())
        })
        .ok_or_else(|| CliError::operation("IndieAuth authorization endpoint is required"))?;
    let token_endpoint = options
        .oauth_indieauth_token_endpoint
        .clone()
        .or_else(|| {
            discovered
                .as_ref()
                .map(|endpoints| endpoints.token_endpoint.clone())
        })
        .ok_or_else(|| CliError::operation("IndieAuth token endpoint is required"))?;
    // Endpoints given directly pass the same check as discovered ones, so the
    // code exchange only reaches loopback HTTP for a loopback identity.
    check_indieauth_endpoints(
        options.oauth_indieauth_me.as_deref(),
        &authorization_endpoint,
        &token_endpoint,
    )
    .map_err(CliError::operation)?;
    let public_url = options
        .public_url
        .as_deref()
        .ok_or_else(|| CliError::operation("--public-url is required with IndieAuth options"))?;
    let origin = public_url_origin_for_cli(public_url)?;
    let redirect_uri = format!("{origin}/oauth/indieauth/callback");
    let client_id = origin;
    Ok(Some(LocalOAuthIndieAuthConfig {
        authorization_endpoint,
        token_endpoint,
        client_id,
        redirect_uri,
        me: options.oauth_indieauth_me.clone(),
    }))
}

#[cfg(feature = "oauth")]
fn public_url_origin_for_cli(public_url: &str) -> Result<String, CliError> {
    let Some((scheme, rest)) = public_url.split_once("://") else {
        return Err(CliError::operation("--public-url must be absolute"));
    };
    let host = rest.split('/').next().unwrap_or(rest);
    Ok(format!("{scheme}://{host}"))
}

#[cfg(all(test, feature = "oauth"))]
fn current_unix_timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

#[cfg(feature = "oauth")]
fn current_unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}

#[cfg(all(test, feature = "oauth"))]
fn oauth_plain_response(status: u16, message: &str) -> McpHttpResponse {
    McpHttpResponse {
        status,
        content_type: Some("text/plain; charset=utf-8"),
        body: message.as_bytes().to_vec(),
        extra_headers: Vec::new(),
    }
}

#[cfg(all(test, feature = "oauth"))]
fn oauth_json_error_response(
    status: u16,
    error: &str,
    error_description: impl Into<String>,
) -> McpHttpResponse {
    let body = serde_json::json!({
        "error": error,
        "error_description": error_description.into(),
    });
    McpHttpResponse {
        status,
        content_type: Some("application/json"),
        body: serde_json::to_vec(&body).expect("json should serialize"),
        extra_headers: vec![("Cache-Control".to_string(), "no-store".to_string())],
    }
}

fn normalize_mcp_http_endpoint(endpoint: &str) -> String {
    if endpoint.is_empty() || endpoint == "/" {
        "/mcp".to_string()
    } else if endpoint.starts_with('/') {
        endpoint.to_string()
    } else {
        format!("/{endpoint}")
    }
}

#[cfg(all(test, feature = "oauth"))]
fn parse_mcp_oauth_scopes(scope: Option<&str>) -> Result<Vec<String>, McpHttpResponse> {
    parse_mcp_oauth_scopes_policy(scope).map_err(mcp_oauth_policy_error_response)
}

#[cfg(all(test, feature = "oauth"))]
fn mcp_oauth_policy_error_response(error: McpOAuthPolicyError) -> McpHttpResponse {
    match error {
        McpOAuthPolicyError::InvalidScope => oauth_json_error_response(
            400,
            "invalid_scope",
            "requested OAuth scope is empty, unsupported, or too large",
        ),
        McpOAuthPolicyError::InvalidAuthorizationRequest => {
            oauth_plain_response(400, "invalid OAuth authorization request")
        }
    }
}

fn build_mcp_tool_registry_entries(
    paths: &VaultPaths,
    requested_profile: Option<&str>,
) -> Result<Vec<ToolRegistryEntry>, CliError> {
    let selection = vulcan_core::resolve_selected_permission_profile(paths, requested_profile)
        .map_err(permission_error_to_cli)?;
    // As the default stdio server lists them, operation_get included.
    let mut tools = visible_tool_catalog_in(paths, &selection.profile)
        .into_iter()
        .chain(vulcan_app::mcp_catalog::transport_tools(true))
        .map(|tool| mcp_tool_registry_entry(tool, &selection.profile))
        .collect::<Vec<_>>();
    tools.extend(
        mcp_assistant::visible_custom_tools(paths, requested_profile)
            .map_err(|error| CliError::operation(format!("{error:?}")))?
            .iter()
            .map(custom_tool_registry_entry),
    );
    Ok(tools)
}

fn help_topic_completion_candidates(prefix: &str) -> Vec<String> {
    mcp_help::help_completion_candidates(&collect_help_command_topics(&cli_command_tree()), prefix)
}

#[cfg(test)]
mod tests;
