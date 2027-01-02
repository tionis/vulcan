//! Shared request execution for client-owned stdio and foreground/resident HTTP.
//! Registration precedes worker launch; a response timeout never proves a write stopped.

use crate::mcp_http_codec::McpHttpRequest;
use crate::mcp_http_host::McpHttpHost;
use crate::mcp_session::McpSessionAuthority;
use crate::mcp_worker::{run_mcp_worker, run_mcp_worker_or_background, McpWorkerResult};
use crate::{
    hosted_executor::{HostedExecutionError, HostedExecutor},
    mcp_hosted::{
        prepare_hosted_mcp_request, run_hosted_mcp_request, scheduled_operation, HostedMcpRunError,
    },
    mutation_scheduler::{MutationScheduleError, MutationScheduler, ScheduledOperation},
};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};
use vulcan_app::execution::ExecutionCancellationToken;
use vulcan_app::execution::{ExecutionContext, ExecutionDeadline};
use vulcan_app::mcp_dispatch::tool_error_response;
use vulcan_app::mcp_dispatch::{
    jsonrpc_error, request_id, timeout_http_result, timeout_response_for_request,
    McpHttpProcessResult,
};
use vulcan_app::mcp_operations::{indeterminate_response, McpOperationLookup};
use vulcan_app::mcp_progress::McpNotifier;
use vulcan_app::mcp_session_protocol::McpProtocolCore;
use vulcan_app::mcp_task_ext::{task_after, task_created_response, task_eligible};
use vulcan_app::routed::render::RetainedRenders;
use vulcan_core::{PermissionGrant, VaultPaths};

/// Owned protocol state is supplied by the app, never by CLI options or handlers.
pub trait McpRequestCore: Clone + Send + 'static {
    fn vault_paths(&self) -> &VaultPaths;
    fn permission_grant(&self) -> PermissionGrant;
    fn attenuate_profile(&mut self) -> Result<(), String>;
    fn process_request(&mut self, request: Value) -> Vec<Value>;
    fn process_http_request(&mut self, request: &Value) -> Result<McpHttpProcessResult, Value>;
    fn list_changed_notifications(&mut self) -> Vec<Value>;
    /// Tell modern clients that `subscriptions/listen` is served.
    fn offer_subscriptions(&mut self);
    /// Offer `operation_get` over this caller's operation records.
    fn keep_operations(&mut self, operations: Arc<dyn McpOperationLookup>);
    /// List changes since the core was made or last asked, for a
    /// subscription stream.
    fn list_changes(&mut self) -> Vec<Value>;
    /// Deliver progress for the requests this core serves next.
    fn set_notifier(&mut self, _notifier: Option<McpNotifier>) {}
    /// Let the requests this core serves next stop when `cancellation` is
    /// cancelled, where their tool can stop safely.
    fn set_cancellation(&mut self, _cancellation: Option<ExecutionCancellationToken>) {}
    /// Render with what the host keeps for its vault.
    fn retain_renders(&mut self, _renders: Arc<RetainedRenders>) {}
    /// This connection's hub feed after `after` (from the hub's end when
    /// `None`); `None` when the core or the vault has no hub.
    fn hub_feed(
        &self,
        _session: Option<&str>,
        _after: Option<u64>,
        _limit: usize,
    ) -> Option<Result<vulcan_app::hub::FeedPage, vulcan_app::hub::HubError>> {
        None
    }
    /// One hub JSON API request for this connection; `None` when the core
    /// has no hub API.
    fn hub_api(
        &self,
        _session: Option<&str>,
        _request: &vulcan_app::hub::HubApiRequest<'_>,
    ) -> Option<vulcan_app::hub::HubApiResponse> {
        None
    }
}

impl McpRequestCore for McpProtocolCore {
    fn hub_api(
        &self,
        session: Option<&str>,
        request: &vulcan_app::hub::HubApiRequest<'_>,
    ) -> Option<vulcan_app::hub::HubApiResponse> {
        Some(McpProtocolCore::hub_api(self, session, request))
    }
    fn vault_paths(&self) -> &VaultPaths {
        self.paths()
    }
    fn hub_feed(
        &self,
        session: Option<&str>,
        after: Option<u64>,
        limit: usize,
    ) -> Option<Result<vulcan_app::hub::FeedPage, vulcan_app::hub::HubError>> {
        McpProtocolCore::hub_feed(self, session, after, limit)
    }
    fn permission_grant(&self) -> PermissionGrant {
        self.selection().grant.clone()
    }
    fn attenuate_profile(&mut self) -> Result<(), String> {
        McpProtocolCore::attenuate_profile(self)
    }
    fn process_request(&mut self, request: Value) -> Vec<Value> {
        McpProtocolCore::process_request(self, request)
    }
    fn process_http_request(&mut self, request: &Value) -> Result<McpHttpProcessResult, Value> {
        McpProtocolCore::process_http_request(self, request)
    }

    fn list_changed_notifications(&mut self) -> Vec<Value> {
        vulcan_app::mcp_dispatch::McpMethodHandler::list_changed_notifications(self)
    }

    fn offer_subscriptions(&mut self) {
        McpProtocolCore::offer_subscriptions(self);
    }

    fn keep_operations(&mut self, operations: Arc<dyn McpOperationLookup>) {
        McpProtocolCore::keep_operations(self, operations);
    }

    fn list_changes(&mut self) -> Vec<Value> {
        McpProtocolCore::list_changes(self)
    }

    fn set_notifier(&mut self, notifier: Option<McpNotifier>) {
        McpProtocolCore::set_notifier(self, notifier);
    }
    fn set_cancellation(&mut self, cancellation: Option<ExecutionCancellationToken>) {
        McpProtocolCore::set_cancellation(self, cancellation);
    }
    fn retain_renders(&mut self, renders: Arc<RetainedRenders>) {
        McpProtocolCore::retain_renders(self, renders);
    }
}

#[derive(Debug, Clone)]
pub struct HostedMcpExecution {
    pub scheduler: Arc<MutationScheduler>,
    pub executor: Arc<HostedExecutor>,
    pub runtime: tokio::runtime::Handle,
}

struct HostedMcpDispatch<C: McpRequestCore> {
    http: McpHttpHost<C>,
    inbound: McpHttpRequest,
    authority: McpSessionAuthority,
    execution: ExecutionContext,
}

impl HostedMcpExecution {
    pub fn prepare<C: McpRequestCore>(
        &self,
        core: &C,
        payload: &Value,
        authority: &McpSessionAuthority,
        cancellation: ExecutionCancellationToken,
        deadline: ExecutionDeadline,
    ) -> Result<ExecutionContext, Value> {
        prepare_hosted_mcp_request(
            &self.executor,
            &self.runtime,
            core.vault_paths().vault_root(),
            core.permission_grant(),
            payload,
            authority,
            cancellation,
            deadline,
        )
        .map_err(|message| {
            jsonrpc_error(
                request_id(payload).unwrap_or(Value::Null),
                -32603,
                message,
                None,
            )
        })
    }

    fn execute<C: McpRequestCore>(
        &self,
        core: &mut C,
        payload: &Value,
        dispatch: &HostedMcpDispatch<C>,
    ) -> Result<McpHttpProcessResult, Value> {
        let http = dispatch.http.clone();
        let inbound = dispatch.inbound.clone();
        let authority = dispatch.authority.clone();
        match run_hosted_mcp_request(
            &self.scheduler,
            &self.executor,
            &self.runtime,
            core.clone(),
            payload.clone(),
            dispatch.execution.clone(),
            move |_| revalidate_hosted_mcp_authority(&http, &inbound, &authority),
            attenuate_mcp_core_profile,
            C::process_http_request,
        ) {
            Ok((next, response)) => {
                *core = next;
                response
            }
            Err(HostedMcpRunError::BeforeDispatch(message)) => {
                Err(hosted_mcp_json_error(payload, message, None))
            }
            Err(HostedMcpRunError::Execution(error)) => hosted_mcp_execution_error(
                payload,
                &dispatch.execution,
                &dispatch.http.endpoint,
                error,
            ),
        }
    }
}

fn revalidate_hosted_mcp_authority<C: McpRequestCore>(
    http: &McpHttpHost<C>,
    inbound: &McpHttpRequest,
    authority: &McpSessionAuthority,
) -> Result<(), MutationScheduleError> {
    let current = http.authenticate(&inbound.headers).map_err(|_| {
        MutationScheduleError::Revalidation("MCP authority is no longer valid".to_string())
    })?;
    if !current.matches(authority) {
        return Err(MutationScheduleError::Revalidation(
            "MCP authority changed while queued".to_string(),
        ));
    }
    Ok(())
}

fn hosted_mcp_json_error(payload: &Value, message: String, operation_id: Option<&str>) -> Value {
    jsonrpc_error(
        request_id(payload).unwrap_or(Value::Null),
        -32603,
        message,
        operation_id.map(|id| serde_json::json!({ "operation_id": id })),
    )
}

#[must_use]
pub fn hosted_mcp_unknown_result(
    payload: &Value,
    operation_id: &str,
    detail: &str,
    endpoint: &str,
) -> McpHttpProcessResult {
    let response = request_id(payload).map(|id| {
        let structured = serde_json::json!({
            "error": {
                "code": "indeterminate",
                "message": detail,
                "hint": "call operation_get with operation_id before repeating the call",
            },
            "operation_id": operation_id,
            "status_path": format!("{}/operations/{operation_id}", endpoint.trim_end_matches('/')),
        });
        if payload.get("method").and_then(Value::as_str) == Some("tools/call") {
            tool_error_response(id, detail.to_string(), Some(structured))
        } else {
            jsonrpc_error(id, -32000, detail.to_string(), Some(structured))
        }
    });
    McpHttpProcessResult {
        accepted_notification: response.is_none(),
        response,
        notifications: Vec::new(),
        session_stale: true,
    }
}

pub fn hosted_mcp_execution_error(
    payload: &Value,
    execution: &ExecutionContext,
    endpoint: &str,
    error: HostedExecutionError,
) -> Result<McpHttpProcessResult, Value> {
    let operation_id = &execution.identity.operation_id;
    match error {
        HostedExecutionError::BeforeDispatch { detail, .. } => Err(jsonrpc_error(
            request_id(payload).unwrap_or(Value::Null),
            -32603,
            detail,
            Some(serde_json::json!({
                "operation_id": operation_id,
                "status_path": format!("{}/operations/{operation_id}", endpoint.trim_end_matches('/')),
                "dispatched": false,
            })),
        )),
        HostedExecutionError::Operation {
            detail,
            committed: Some(false),
            ..
        } => Err(jsonrpc_error(
            request_id(payload).unwrap_or(Value::Null),
            -32603,
            detail,
            Some(serde_json::json!({
                "operation_id": operation_id,
                "status_path": format!("{}/operations/{operation_id}", endpoint.trim_end_matches('/')),
                "dispatched": true,
                "committed": false,
            })),
        )),
        other => Ok(hosted_mcp_unknown_result(
            payload,
            operation_id,
            &other.to_string(),
            endpoint,
        )),
    }
}

pub fn attenuate_mcp_core_profile<C: McpRequestCore>(core: &mut C) -> Result<(), String> {
    core.attenuate_profile()
}

pub fn process_request_with_timeout<C: McpRequestCore>(
    core: &mut C,
    request: Value,
    timeout: Duration,
) -> Vec<Value> {
    if timeout.is_zero() {
        return timeout_response_for_request(&request, timeout)
            .into_iter()
            .collect();
    }
    let timeout_request = request.clone();
    let mut worker = core.clone();
    match run_mcp_worker("vulcan-mcp-request", timeout, None, move || {
        let messages = worker.process_request(request);
        (worker, messages)
    }) {
        McpWorkerResult::Completed((next, messages)) => {
            *core = next;
            messages
        }
        McpWorkerResult::TimedOut | McpWorkerResult::Backgrounded => {
            timeout_response_for_request(&timeout_request, timeout)
                .into_iter()
                .collect()
        }
        McpWorkerResult::Disconnected => {
            let id = request_id(&timeout_request).unwrap_or(Value::Null);
            vec![jsonrpc_error(
                id,
                -32603,
                "MCP request worker stopped before producing a response".to_string(),
                None,
            )]
        }
        McpWorkerResult::SpawnFailed => {
            let id = request_id(&timeout_request).unwrap_or(Value::Null);
            vec![jsonrpc_error(
                id,
                -32603,
                "MCP request worker could not be started".to_string(),
                None,
            )]
        }
    }
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)] // Registration must precede the worker, and all timeout branches share its ID.
pub fn process_http_request_with_timeout<C: McpRequestCore>(
    core: &mut C,
    request: Value,
    timeout: Duration,
    http_context: &McpHttpHost<C>,
    inbound: &McpHttpRequest,
    authority: &McpSessionAuthority,
    cancellation: &ExecutionCancellationToken,
    hosted: Option<&HostedMcpExecution>,
    notifier: Option<McpNotifier>,
) -> Result<McpHttpProcessResult, Value> {
    if cancellation.is_cancelled() {
        return Err(jsonrpc_error(
            request_id(&request).unwrap_or(Value::Null),
            -32800,
            "MCP request cancelled before dispatch".to_string(),
            None,
        ));
    }
    if timeout.is_zero() {
        return Ok(timeout_http_result(&request, timeout));
    }
    let timeout_request = request.clone();
    let mut worker = core.clone();
    // Progress reaches this call only: the copy carries the notifier, and it
    // is taken off again before the copy replaces the caller's core.
    worker.set_notifier(notifier);
    worker.set_cancellation(Some(cancellation.clone()));
    let hosted = hosted.cloned();
    // One deadline shared by the scheduler and this response wait, so a queued mutation whose
    // pre-dispatch deadline fires before the worker wait still gets the durable status response.
    let dispatch_deadline = ExecutionDeadline::after(timeout);
    let dispatch = hosted
        .as_ref()
        .map(|hosted| {
            hosted
                .prepare(
                    core,
                    &request,
                    authority,
                    cancellation.clone(),
                    dispatch_deadline,
                )
                .map(|execution| HostedMcpDispatch {
                    http: http_context.clone(),
                    inbound: inbound.clone(),
                    authority: authority.clone(),
                    execution,
                })
        })
        .transpose()?;
    let operation_id = dispatch
        .as_ref()
        .filter(|_| scheduled_operation(&request) == ScheduledOperation::Mutation)
        .map(|dispatch| dispatch.execution.identity.operation_id.clone());
    let failed_ledger = hosted.as_ref().map(|hosted| hosted.executor.ledger());
    // Tool calls the hosted ledger does not keep are recorded here, so one
    // that outlives its deadline can still be looked up with operation_get.
    // A hosted mutation that may become a task is recorded here too, under
    // its ledger id, so the task can report the call's result; the ledger
    // stays the durable record that operation_get and status_path read.
    let recorded = (request.get("method").and_then(Value::as_str) == Some("tools/call"))
        .then(|| {
            let tool = request
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let owner = authority.operation_owner();
            match operation_id.as_deref() {
                None => Some(http_context.operations.begin_owned(&owner, tool)),
                Some(ledger_id) if task_eligible(&request) => {
                    http_context
                        .operations
                        .begin_owned_as(&owner, tool, ledger_id);
                    Some(ledger_id.to_string())
                }
                Some(_) => None,
            }
        })
        .flatten();
    // A task-capable call from a client that declares the tasks extension
    // becomes a task once it has run for a while, instead of timing out.
    let background_after = recorded
        .as_deref()
        .filter(|_| task_eligible(&request))
        .map(|record| {
            http_context
                .operations
                .attach_cancellation(record, cancellation.clone());
            task_after()
        });
    let records = Arc::clone(&http_context.operations);
    let worker_record = recorded.clone();
    #[cfg(feature = "oauth")]
    let named_runtime = http_context.named_runtime.is_some();
    #[cfg(not(feature = "oauth"))]
    let named_runtime = false;
    let worker_cancellation = cancellation.clone();
    let worker_result = run_mcp_worker_or_background(
        "vulcan-mcp-http-request",
        timeout,
        background_after,
        Some(cancellation),
        move || {
            let result = if let (Some(hosted), Some(dispatch)) = (hosted, dispatch) {
                // A hosted mutation is already durably registered. Let its executor
                // record pre-dispatch cancellation and retain the operation ID.
                hosted.execute(&mut worker, &request, &dispatch)
            } else if worker_cancellation.is_cancelled() {
                Err(jsonrpc_error(
                    request_id(&request).unwrap_or(Value::Null),
                    -32800,
                    "MCP request cancelled before dispatch".to_string(),
                    None,
                ))
            } else if named_runtime {
                attenuate_mcp_core_profile(&mut worker)
                    .map_err(|message| {
                        jsonrpc_error(
                            request_id(&request).unwrap_or(Value::Null),
                            -32603,
                            message,
                            None,
                        )
                    })
                    .and_then(|()| worker.process_http_request(&request))
            } else {
                worker.process_http_request(&request)
            };
            if let Some(record) = worker_record.as_deref() {
                match &result {
                    Ok(processed) => records.finish(record, processed.response.as_ref()),
                    Err(error) => records.finish(record, Some(error)),
                }
            }
            (worker, result)
        },
    );
    if matches!(worker_result, McpWorkerResult::SpawnFailed) {
        if let (Some(operation_id), Some(ledger)) = (&operation_id, failed_ledger) {
            let _ = ledger.mark_failed(
                operation_id,
                Some(false),
                "MCP request worker could not be started",
                current_unix_millis(),
            );
        }
        return Err(jsonrpc_error(
            request_id(&timeout_request).unwrap_or(Value::Null),
            -32603,
            "MCP request worker could not be started".to_string(),
            None,
        ));
    }
    match worker_result {
        McpWorkerResult::Completed((mut next, result)) => {
            next.set_notifier(None);
            next.set_cancellation(None);
            *core = next;
            if let (Err(_), Some(operation_id)) = (&result, operation_id.as_deref()) {
                if dispatch_deadline.is_expired_at(SystemTime::now()) {
                    return Ok(hosted_mcp_unknown_result(
                        &timeout_request,
                        operation_id,
                        "MCP response deadline expired; write outcome is not yet known",
                        &http_context.endpoint,
                    ));
                }
            }
            result
        }
        McpWorkerResult::TimedOut => {
            if let Some(operation_id) = operation_id.as_deref() {
                return Ok(hosted_mcp_unknown_result(
                    &timeout_request,
                    operation_id,
                    "MCP response deadline expired; write outcome is not yet known",
                    &http_context.endpoint,
                ));
            }
            if let Some(record) = recorded.as_deref() {
                return Ok(McpHttpProcessResult {
                    response: Some(indeterminate_response(
                        request_id(&timeout_request).unwrap_or(Value::Null),
                        record,
                        timeout,
                    )),
                    notifications: Vec::new(),
                    accepted_notification: false,
                    session_stale: true,
                });
            }
            Ok(timeout_http_result(&timeout_request, timeout))
        }
        McpWorkerResult::Backgrounded => {
            let record = recorded
                .as_deref()
                .expect("only recorded calls are backgrounded");
            let task = http_context
                .operations
                .task_owned(&authority.operation_owner(), record)
                .unwrap_or_else(|| serde_json::json!({ "taskId": record, "status": "working" }));
            Ok(McpHttpProcessResult {
                response: Some(task_created_response(
                    request_id(&timeout_request).unwrap_or(Value::Null),
                    task,
                )),
                notifications: Vec::new(),
                accepted_notification: false,
                session_stale: true,
            })
        }
        McpWorkerResult::Disconnected => {
            if let Some(record) = recorded.as_deref() {
                http_context.operations.finish(record, None);
            }
            if let Some(operation_id) = operation_id.as_deref() {
                return Ok(hosted_mcp_unknown_result(
                    &timeout_request,
                    operation_id,
                    "MCP request worker stopped; write outcome is not yet known",
                    &http_context.endpoint,
                ));
            }
            Err(jsonrpc_error(
                request_id(&timeout_request).unwrap_or(Value::Null),
                -32603,
                "MCP request worker stopped before producing a response".to_string(),
                None,
            ))
        }
        McpWorkerResult::SpawnFailed => unreachable!("handled before result dispatch"),
    }
}
fn current_unix_millis() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp_session::McpSessionRegistry;
    #[cfg(feature = "oauth")]
    use crate::{
        mcp_oauth_browser::{PendingConsentMap, PendingIndieAuthMap},
        mcp_oauth_clients::OAuthClientRegistry,
        mcp_oauth_codes::McpAuthorizationCodeMap,
    };
    use std::collections::BTreeMap;
    use std::sync::{mpsc, Arc, Mutex};
    use ulid::Ulid;
    use vulcan_core::PermissionProfile;

    struct Gate {
        release: Mutex<mpsc::Receiver<()>>,
        entered: mpsc::Sender<()>,
        finished: mpsc::Sender<()>,
    }

    #[derive(Clone)]
    struct CounterCore {
        paths: VaultPaths,
        calls: usize,
        panic: bool,
        gate: Option<Arc<Gate>>,
    }

    impl CounterCore {
        fn new(paths: &VaultPaths) -> Self {
            Self {
                paths: paths.clone(),
                calls: 0,
                panic: false,
                gate: None,
            }
        }
        fn run(&mut self) {
            assert!(!self.panic, "test worker panic");
            if let Some(gate) = &self.gate {
                gate.entered.send(()).unwrap();
                gate.release.lock().unwrap().recv().unwrap();
            }
            self.calls += 1;
            if let Some(gate) = &self.gate {
                gate.finished.send(()).unwrap();
            }
        }
    }

    impl McpRequestCore for CounterCore {
        fn vault_paths(&self) -> &VaultPaths {
            &self.paths
        }
        fn permission_grant(&self) -> PermissionGrant {
            PermissionGrant::from_profile(&PermissionProfile::readonly())
        }
        fn attenuate_profile(&mut self) -> Result<(), String> {
            Ok(())
        }

        fn list_changed_notifications(&mut self) -> Vec<Value> {
            Vec::new()
        }
        fn offer_subscriptions(&mut self) {}
        fn keep_operations(&mut self, _: Arc<dyn McpOperationLookup>) {}
        fn list_changes(&mut self) -> Vec<Value> {
            Vec::new()
        }
        fn process_request(&mut self, request: Value) -> Vec<Value> {
            self.run();
            vec![
                serde_json::json!({"jsonrpc":"2.0", "id":request["id"], "result":{"calls":self.calls}}),
            ]
        }
        fn process_http_request(&mut self, request: &Value) -> Result<McpHttpProcessResult, Value> {
            self.run();
            Ok(McpHttpProcessResult {
                response: Some(
                    serde_json::json!({"jsonrpc":"2.0", "id":request["id"], "result":{"calls":self.calls}}),
                ),
                notifications: Vec::new(),
                accepted_notification: false,
                session_stale: false,
            })
        }
    }

    fn host(paths: &VaultPaths) -> McpHttpHost<CounterCore> {
        McpHttpHost {
            paths: paths.clone(),
            renders: std::sync::Arc::new(vulcan_app::routed::render::RetainedRenders::new(paths)),
            hub_web: std::sync::Arc::default(),
            admin: crate::web_admin::AdminSource::default(),
            collab: std::sync::Arc::new(vulcan_app::collab::service::CollabService::new(
                "app", 128,
            )),
            requested_profile: Some("readonly".into()),
            endpoint: "/mcp".into(),
            auth_token: None,
            bind_addr: "127.0.0.1:4321".parse().unwrap(),
            trusted_proxies: Vec::new(),
            instance_id: Ulid::new(),
            sessions: Arc::new(McpSessionRegistry::new()),
            operations: Arc::default(),
            request_timeout: Duration::from_secs(30),
            #[cfg(feature = "oauth")]
            oauth: None,
            #[cfg(feature = "oauth")]
            oauth_codes: Arc::new(McpAuthorizationCodeMap::default()),
            #[cfg(feature = "oauth")]
            oauth_clients: Arc::new(OAuthClientRegistry::ephemeral()),
            #[cfg(feature = "oauth")]
            oauth_pending_indieauth: Arc::new(PendingIndieAuthMap::default()),
            #[cfg(feature = "oauth")]
            oauth_pending_consent: Arc::new(PendingConsentMap::default()),
            #[cfg(feature = "oauth")]
            oauth_dcr_enabled: true,
            #[cfg(feature = "oauth")]
            oauth_dcr_allowed_redirect_hosts: vec!["client.example.test".into()],
            #[cfg(feature = "oauth")]
            oauth_indieauth: None,
            #[cfg(feature = "oauth")]
            named_runtime: None,
        }
    }

    fn inbound() -> McpHttpRequest {
        McpHttpRequest {
            peer: None,
            cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
            method: "POST".into(),
            path: "/mcp".into(),
            query: String::new(),
            headers: BTreeMap::new(),
            body: Vec::new(),
        }
    }

    /// Runs `call` with a gated core until its worker is inside the core when
    /// the call times out, and returns the call's result with the gate's
    /// release and finish channels. On a loaded machine a short timeout can
    /// fire before the worker thread starts; the worker then sees the
    /// cancelled request and never dispatches it, which is correct but not
    /// what these tests examine. Once the caller's core drops its gate, only
    /// the worker holds it, so a worker that skipped the core drops it and
    /// disconnects `entered` instead of leaving the test to wait it out.
    fn run_until_gated<R>(
        core: &mut CounterCore,
        mut call: impl FnMut(&mut CounterCore) -> R,
    ) -> (R, mpsc::Sender<()>, mpsc::Receiver<()>) {
        loop {
            let (release, wait) = mpsc::channel();
            let (entered, observed_entered) = mpsc::channel();
            let (finished, observed_finished) = mpsc::channel();
            core.gate = Some(Arc::new(Gate {
                release: Mutex::new(wait),
                entered,
                finished,
            }));
            let result = call(core);
            core.gate = None;
            match observed_entered
                .recv_timeout(vulcan_test_support::patient(Duration::from_secs(5)))
            {
                Ok(()) => return (result, release, observed_finished),
                Err(mpsc::RecvTimeoutError::Disconnected) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    panic!("the worker neither entered the core nor stopped")
                }
            }
        }
    }

    #[test]
    fn stdio_execution_publishes_only_completed_core_and_preserves_error_shapes() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        let mut core = CounterCore::new(&paths);
        let request = serde_json::json!({"id":7,"method":"tools/list"});
        let timed = process_request_with_timeout(&mut core, request.clone(), Duration::ZERO);
        assert_eq!(core.calls, 0);
        assert_eq!(timed[0]["id"], 7);
        assert!(timed[0].get("error").is_some());
        assert!(process_request_with_timeout(
            &mut core,
            serde_json::json!({"method":"notifications/initialized"}),
            Duration::ZERO
        )
        .is_empty());
        let complete =
            process_request_with_timeout(&mut core, request.clone(), Duration::from_secs(5));
        assert_eq!(core.calls, 1);
        assert_eq!(complete[0]["result"]["calls"], 1);
        core.panic = true;
        let failed = process_request_with_timeout(&mut core, request, Duration::from_secs(5));
        assert_eq!(core.calls, 1);
        assert_eq!(failed[0]["error"]["code"], -32603);
        assert!(failed[0]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("stopped before producing"));
    }

    #[test]
    fn http_execution_rejects_cancelled_requests_and_does_not_publish_timed_out_core() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        let mut core = CounterCore::new(&paths);
        let host = host(&paths);
        let inbound = inbound();
        let authority = host.authenticate(&inbound.headers).unwrap();
        let request = serde_json::json!({"id":7,"method":"tools/list"});
        let cancellation = ExecutionCancellationToken::default();
        cancellation.cancel();
        let denied = process_http_request_with_timeout(
            &mut core,
            request.clone(),
            Duration::from_secs(5),
            &host,
            &inbound,
            &authority,
            &cancellation,
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(denied["error"]["code"], -32800);
        assert_eq!(core.calls, 0);
        let complete = process_http_request_with_timeout(
            &mut core,
            request.clone(),
            Duration::from_secs(5),
            &host,
            &inbound,
            &authority,
            &ExecutionCancellationToken::default(),
            None,
            None,
        )
        .unwrap();
        assert!(!complete.session_stale);
        assert_eq!(core.calls, 1);

        let ((result, cancellation), release, observed_finished) =
            run_until_gated(&mut core, |core| {
                let cancellation = ExecutionCancellationToken::default();
                let result = process_http_request_with_timeout(
                    core,
                    request.clone(),
                    Duration::from_millis(10),
                    &host,
                    &inbound,
                    &authority,
                    &cancellation,
                    None,
                    None,
                )
                .unwrap();
                (result, cancellation)
            });
        assert!(result.session_stale);
        assert!(cancellation.is_cancelled());
        assert_eq!(core.calls, 1);
        release.send(()).unwrap();
        observed_finished
            .recv_timeout(vulcan_test_support::patient(Duration::from_secs(5)))
            .unwrap();
        assert_eq!(core.calls, 1);
    }

    #[test]
    fn a_timed_out_tool_call_is_indeterminate_and_recorded_for_its_caller() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        let mut core = CounterCore::new(&paths);
        let host = host(&paths);
        let inbound = inbound();
        let authority = host.authenticate(&inbound.headers).unwrap();
        let request = serde_json::json!({
            "jsonrpc": "2.0", "id": 8, "method": "tools/call",
            "params": {"name": "note_get", "arguments": {}}
        });
        let (result, release, observed_finished) = run_until_gated(&mut core, |core| {
            process_http_request_with_timeout(
                core,
                request.clone(),
                Duration::from_millis(10),
                &host,
                &inbound,
                &authority,
                &ExecutionCancellationToken::default(),
                None,
                None,
            )
            .unwrap()
        });
        assert!(result.session_stale);
        let structured = &result.response.unwrap()["result"]["structuredContent"];
        assert_eq!(structured["error"]["code"], "indeterminate");
        let operation_id = structured["operation_id"].as_str().unwrap().to_string();
        let owner = authority.operation_owner();
        assert_eq!(
            host.operations.get_owned(&owner, &operation_id).unwrap()["state"],
            "running"
        );
        assert!(host
            .operations
            .get_owned("someone-else", &operation_id)
            .is_none());

        release.send(()).unwrap();
        observed_finished
            .recv_timeout(vulcan_test_support::patient(Duration::from_secs(5)))
            .unwrap();
        let deadline =
            std::time::Instant::now() + vulcan_test_support::patient(Duration::from_secs(5));
        let mut record = host.operations.get_owned(&owner, &operation_id).unwrap();
        while record["state"] == "running" && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            record = host.operations.get_owned(&owner, &operation_id).unwrap();
        }
        assert_eq!(record["state"], "succeeded");
        assert_eq!(record["tool"], "note_get");
    }

    #[cfg(feature = "oauth")]
    #[test]
    fn dispatched_hosted_timeout_retains_operation_identity_and_terminal_evidence() {
        use crate::hosted_jobs::{HostedJobLedger, HostedJobState};
        use crate::mutation_scheduler::MutationSchedulerConfig;
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        let mut core = CounterCore::new(&paths);
        let (release, wait) = mpsc::channel();
        let (entered, observed_entered) = mpsc::channel();
        let (finished, observed_finished) = mpsc::channel();
        core.gate = Some(Arc::new(Gate {
            release: Mutex::new(wait),
            entered,
            finished,
        }));
        let host = host(&paths);
        let inbound = inbound();
        let authority = host.authenticate(&inbound.headers).unwrap();
        let request = serde_json::json!({"id":9,"method":"tools/call","params":{"name":"custom-write","arguments":{}}});
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let scheduler =
            Arc::new(MutationScheduler::new(MutationSchedulerConfig::default()).unwrap());
        let ledger = Arc::new(HostedJobLedger::at(temporary.path().join("operations")));
        let executor = Arc::new(HostedExecutor::new(
            Arc::clone(&scheduler),
            Arc::clone(&ledger),
        ));
        let hosted = HostedMcpExecution {
            scheduler,
            executor,
            runtime: runtime.handle().clone(),
        };
        let worker = std::thread::spawn(move || {
            let result = process_http_request_with_timeout(
                &mut core,
                request,
                Duration::from_secs(2),
                &host,
                &inbound,
                &authority,
                &ExecutionCancellationToken::default(),
                Some(&hosted),
                None,
            );
            (core, result)
        });
        observed_entered
            .recv_timeout(vulcan_test_support::patient(Duration::from_secs(5)))
            .unwrap();
        let (core, result) = worker.join().unwrap();
        let result = result.unwrap();
        assert!(result.session_stale);
        assert_eq!(core.calls, 0);
        let response = result.response.unwrap();
        let operation = response
            .pointer("/result/structuredContent/operation_id")
            .and_then(Value::as_str)
            .unwrap();
        assert_eq!(
            response
                .pointer("/result/structuredContent/status_path")
                .unwrap(),
            &format!("/mcp/operations/{operation}")
        );
        let running = ledger.load(operation).unwrap();
        assert!(running.dispatched);
        assert_ne!(running.state, HostedJobState::Succeeded);
        release.send(()).unwrap();
        observed_finished
            .recv_timeout(vulcan_test_support::patient(Duration::from_secs(5)))
            .unwrap();
        // Completion is persisted by the same executor even though the response worker's receiver has gone away.
        let deadline =
            std::time::Instant::now() + vulcan_test_support::patient(Duration::from_secs(5));
        loop {
            let record = ledger.load(operation).unwrap();
            if record.state == HostedJobState::Succeeded {
                assert_eq!(record.committed, Some(true));
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
    }

    #[cfg(feature = "oauth")]
    #[test]
    fn a_hosted_mutation_becomes_a_task_under_its_ledger_id() {
        use crate::hosted_jobs::HostedJobLedger;
        use crate::mutation_scheduler::MutationSchedulerConfig;
        let temporary = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(temporary.path());
        let mut core = CounterCore::new(&paths);
        let (release, wait) = mpsc::channel();
        let (entered, observed_entered) = mpsc::channel();
        let (finished, observed_finished) = mpsc::channel();
        core.gate = Some(Arc::new(Gate {
            release: Mutex::new(wait),
            entered,
            finished,
        }));
        let host = host(&paths);
        let inbound = inbound();
        let authority = host.authenticate(&inbound.headers).unwrap();
        let request = serde_json::json!({
            "jsonrpc": "2.0", "id": 11, "method": "tools/call",
            "params": {
                "name": "index_scan", "arguments": {},
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {
                        "extensions": {"io.modelcontextprotocol/tasks": {}}
                    }
                }
            }
        });
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let scheduler =
            Arc::new(MutationScheduler::new(MutationSchedulerConfig::default()).unwrap());
        let ledger = Arc::new(HostedJobLedger::at(temporary.path().join("operations")));
        let executor = Arc::new(HostedExecutor::new(
            Arc::clone(&scheduler),
            Arc::clone(&ledger),
        ));
        let hosted = HostedMcpExecution {
            scheduler,
            executor,
            runtime: runtime.handle().clone(),
        };
        let records = Arc::clone(&host.operations);
        let owner = authority.operation_owner();
        let worker = std::thread::spawn(move || {
            process_http_request_with_timeout(
                &mut core,
                request,
                Duration::from_secs(60),
                &host,
                &inbound,
                &authority,
                &ExecutionCancellationToken::default(),
                Some(&hosted),
                None,
            )
        });
        observed_entered
            .recv_timeout(vulcan_test_support::patient(Duration::from_secs(5)))
            .unwrap();
        // The call is still held at the gate when the task threshold passes.
        let result = worker.join().unwrap().unwrap();
        let response = result.response.unwrap();
        assert_eq!(response["result"]["resultType"], "task", "{response}");
        let task_id = response["result"]["taskId"].as_str().unwrap().to_string();
        assert!(
            ledger.load(&task_id).is_ok(),
            "the task id is the ledger id"
        );
        assert_eq!(
            records.task_owned(&owner, &task_id).unwrap()["status"],
            "working"
        );

        release.send(()).unwrap();
        observed_finished
            .recv_timeout(vulcan_test_support::patient(Duration::from_secs(5)))
            .unwrap();
        let deadline =
            std::time::Instant::now() + vulcan_test_support::patient(Duration::from_secs(5));
        loop {
            let task = records.task_owned(&owner, &task_id).unwrap();
            if task["status"] == "completed" {
                assert_eq!(task["result"]["calls"], 1, "{task}");
                break;
            }
            assert!(std::time::Instant::now() < deadline, "{task}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
