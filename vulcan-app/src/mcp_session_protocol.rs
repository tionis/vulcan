//! The host-facing MCP adapter: the stateless core plus, for legacy
//! clients, the `initialize` connection. stdio and HTTP hosts feed it one
//! JSON-RPC message at a time.

use serde_json::Value;
use std::sync::Arc;
use vulcan_core::{PermissionError, ResolvedPermissionProfile, VaultPaths};

use crate::mcp_authority::{McpAuthority, McpClientAttribution};
pub use crate::mcp_core::McpProtocolHost;
use crate::mcp_core::{handle, modern_meta, McpEra, McpLegacyConnection, McpRequestContext};
use crate::mcp_dispatch::{
    acquire_request_ordinary_write_gate, jsonrpc_error, process_http_request,
    process_stdio_request, request_id, McpHttpProcessResult, McpMethodHandler,
};
use crate::mcp_operations::McpOperationLookup;
use crate::mcp_progress::{McpNotifier, McpProgress};
use crate::mcp_protocol::{McpMethodError, McpMethodOutcome};
use crate::request_log::{RequestLogSink, RequestRecord};
use crate::routed::render::RetainedRenders;

/// One client of one vault: the authority it acts under, the authenticated
/// OAuth client when there is one, and the legacy connection state that a
/// 2025 client's `initialize` creates. Modern requests use none of the
/// latter: each carries its own client information.
#[derive(Debug, Clone)]
pub struct McpProtocolCore {
    authority: McpAuthority,
    legacy: McpLegacyConnection,
    oauth_client_id: Option<String>,
    /// The connection grant's hub key and name, set by the transport.
    grant: Option<(String, String)>,
    /// The session label this connection last gave a hub tool, so the
    /// unread count on other tools is the session's own.
    hub_session: Option<String>,
    /// Where each request is recorded, and the server name it is under.
    request_log: Option<RequestLogHandle>,
    subject: Option<String>,
    host: McpProtocolHost,
    /// Whether legacy list changes ride along with responses. A host with
    /// its own change watcher turns this off and polls instead.
    list_changes_on_responses: bool,
    /// Operation records, where the host keeps them.
    operations: Option<Arc<dyn McpOperationLookup>>,
    /// Whether the host serves `subscriptions/listen`.
    subscriptions: bool,
    /// Delivers progress on the stream of the request being served.
    notifier: Option<McpNotifier>,
    /// Asks the request being served to stop.
    cancellation: Option<crate::execution::ExecutionCancellationToken>,
    /// What the host keeps for rendering, shared between its sessions.
    renders: Option<Arc<RetainedRenders>>,
}

impl McpProtocolCore {
    pub fn new(
        paths: &VaultPaths,
        requested_profile: Option<&str>,
        host: McpProtocolHost,
    ) -> Result<Self, PermissionError> {
        let authority = McpAuthority::new(paths, requested_profile)?;
        Ok(Self {
            legacy: McpLegacyConnection::new(&authority),
            authority,
            oauth_client_id: None,
            grant: None,
            hub_session: None,
            request_log: None,
            subject: None,
            host,
            list_changes_on_responses: true,
            operations: None,
            subscriptions: false,
            notifier: None,
            cancellation: None,
            renders: None,
        })
    }

    #[must_use]
    pub fn paths(&self) -> &VaultPaths {
        self.authority.paths()
    }

    #[must_use]
    pub fn selection(&self) -> &ResolvedPermissionProfile {
        self.authority.selection()
    }

    #[must_use]
    pub fn authority(&self) -> &McpAuthority {
        &self.authority
    }

    /// Re-read the profile; it may narrow, never widen.
    pub fn attenuate_profile(&mut self) -> Result<(), String> {
        self.authority.attenuate_profile()
    }

    /// Deliver progress notifications for the next requests through
    /// `notifier`, which writes to the stream of the request being served.
    pub fn set_notifier(&mut self, notifier: Option<McpNotifier>) {
        self.notifier = notifier;
    }

    /// Let the next requests stop when `cancellation` is cancelled, where
    /// their tool can stop safely.
    pub fn set_cancellation(
        &mut self,
        cancellation: Option<crate::execution::ExecutionCancellationToken>,
    ) {
        self.cancellation = cancellation;
    }

    /// Attribute requests to an authenticated remote client.
    pub fn set_authenticated_client(&mut self, client_id: Option<String>, subject: Option<String>) {
        self.oauth_client_id = client_id;
        self.subject = subject;
    }

    /// Name the connection grant for the hub: a stable `key` (the grant id,
    /// or a fixed name) and its current display `name`.
    pub fn set_grant(&mut self, key: String, name: String) {
        self.grant = Some((key, name));
    }

    /// Record every request this core serves in `sink`, under `server`
    /// (`stdio`, `http`, a remote id).
    pub fn set_request_log(&mut self, sink: Arc<dyn RequestLogSink>, server: impl Into<String>) {
        self.request_log = Some(RequestLogHandle {
            sink,
            server: server.into(),
        });
    }

    fn log_request(
        &self,
        method: &str,
        params: Option<&Value>,
        result: &Result<McpMethodOutcome, McpMethodError>,
        elapsed: std::time::Duration,
    ) {
        let Some(log) = &self.request_log else {
            return;
        };
        let client = match modern_meta(params) {
            Ok(Some(meta)) => {
                let mut reported = McpClientAttribution::default();
                reported.record_implementation(meta.client_info.as_ref());
                reported
            }
            _ => self.legacy.client().clone(),
        };
        let client_label = client.name.map(|name| match client.version {
            Some(version) => format!("{name} {version}"),
            None => name,
        });
        let tool = (method == "tools/call")
            .then(|| {
                params
                    .and_then(|params| params.get("name"))
                    .and_then(Value::as_str)
            })
            .flatten()
            .map(str::to_string);
        let arguments = if tool.is_some() {
            params.and_then(|params| params.get("arguments"))
        } else {
            params
        }
        .map_or(Value::Null, |arguments| {
            crate::request_log::cap_arguments_into(arguments, Some(log.sink.as_ref()))
        });
        let (outcome, result_bytes, truncated, paged) = match result {
            Ok(outcome) => crate::request_log::summarize_response(outcome.response.as_ref()),
            Err(McpMethodError::JsonRpc { code, .. }) => {
                (format!("jsonrpc:{code}"), 0, false, false)
            }
            Err(McpMethodError::Tool {
                message,
                structured,
            }) => (
                structured
                    .as_ref()
                    .and_then(|structured| structured.pointer("/error/code"))
                    .and_then(Value::as_str)
                    .map_or_else(
                        // As the tool result will: classified from the message.
                        || {
                            crate::mcp_protocol::McpToolErrorCode::classify(message)
                                .0
                                .as_str()
                        },
                        |code| code,
                    )
                    .to_string(),
                0,
                false,
                false,
            ),
        };
        let session = (method == "tools/call")
            .then(|| crate::mcp_hub::session_of_hub_call(params))
            .flatten();
        let record = RequestRecord {
            id: ulid::Ulid::new().to_string(),
            time: crate::hub::format_time(jiff::Timestamp::now()),
            server: log.server.clone(),
            vault: self.paths().vault_root().display().to_string(),
            grant: self.grant.as_ref().map(|(key, _)| key.clone()),
            grant_name: self.grant.as_ref().map(|(_, name)| name.clone()),
            session,
            client: client_label,
            profile: self.selection().name.clone(),
            method: method.to_string(),
            tool,
            arguments,
            outcome,
            latency_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
            result_bytes,
            truncated,
            paged,
        };
        // Recording never fails the request; a host that wants to hear of
        // failures wraps its sink.
        let _ = log.sink.record(&record);
    }

    /// Offer `operation_get` over the host's operation records.
    pub fn keep_operations(&mut self, operations: Arc<dyn McpOperationLookup>) {
        self.operations = Some(operations);
    }

    /// Render with what the host keeps for this vault: evaluated
    /// `DataviewJS` blocks share its universes while the cache is unchanged.
    pub fn retain_renders(&mut self, renders: Arc<RetainedRenders>) {
        self.renders = Some(renders);
    }

    /// Tell modern clients that list changes can be subscribed to: the host
    /// serves `subscriptions/listen` with [`Self::list_changes`].
    pub fn offer_subscriptions(&mut self) {
        self.subscriptions = true;
    }

    /// List-change notifications for what changed since the core was made
    /// or last asked, whatever the era; a subscription stream filters them.
    pub fn list_changes(&mut self) -> Vec<Value> {
        self.legacy.list_changed_notifications(&self.authority)
    }

    /// Deliver legacy list changes through [`Self::poll_list_changes`] from a
    /// change watcher instead of with responses.
    pub fn watch_list_changes(&mut self) {
        self.list_changes_on_responses = false;
    }

    /// `list_changed` notifications for a legacy connection that has
    /// initialized, for what changed since the last poll.
    pub fn poll_list_changes(&mut self) -> Vec<Value> {
        if self.legacy.version().is_none() {
            return Vec::new();
        }
        self.legacy.list_changed_notifications(&self.authority)
    }

    /// The hub feed for this connection's grant (and `session`): inbox items
    /// after `after`, for an event stream. `None` when the vault has no hub.
    #[must_use]
    pub fn hub_feed(
        &self,
        session: Option<&str>,
        after: Option<u64>,
        limit: usize,
    ) -> Option<Result<crate::hub::FeedPage, crate::hub::HubError>> {
        let client = self.client(&McpClientAttribution::default());
        crate::mcp_hub::hub_feed(
            self.paths(),
            &self.selection().profile,
            &client,
            session,
            after,
            limit,
        )
    }

    /// One hub JSON API request for this connection.
    #[must_use]
    pub fn hub_api(
        &self,
        session: Option<&str>,
        request: &crate::hub::HubApiRequest<'_>,
    ) -> crate::hub::HubApiResponse {
        let client = self.client(&McpClientAttribution::default());
        // Make task writes a note under this connection's profile.
        if let Some(thread) = crate::hub::make_task_thread(request.method, request.path) {
            let caller = crate::mcp_hub::hub_caller(
                &self.selection().profile,
                &client,
                session.map(str::to_string),
            );
            return crate::hub::handle_make_task(
                self.paths(),
                &caller,
                self.authority().guard(),
                &self.selection().name,
                thread,
                request.body,
            );
        }
        crate::mcp_hub::hub_api(
            self.paths(),
            &self.selection().profile,
            &client,
            session,
            request,
        )
    }

    /// The legacy connection's negotiated version, once `initialize` ran.
    #[must_use]
    pub fn legacy_version(&self) -> Option<&str> {
        self.legacy.version()
    }

    fn client(&self, self_reported: &McpClientAttribution) -> McpClientAttribution {
        McpClientAttribution {
            oauth_client_id: self.oauth_client_id.clone(),
            subject: self.subject.clone(),
            grant_key: self.grant.as_ref().map(|(key, _)| key.clone()),
            grant_name: self.grant.as_ref().map(|(_, name)| name.clone()),
            hub_session: self.hub_session.clone(),
            profile_name: Some(self.selection().name.clone()),
            ..self_reported.clone()
        }
    }

    /// Process a local request while excluding cooperating writers from reads
    /// and refusing canonical state with an unfinished ordinary-write journal.
    pub fn process_request(&mut self, request: Value) -> Vec<Value> {
        let _read_guard = match acquire_request_ordinary_write_gate(self.paths(), &request) {
            Ok(guard) => guard,
            Err(message) => {
                return request_id(&request)
                    .map_or_default(|id| vec![jsonrpc_error(id, -32603, message, None)]);
            }
        };
        process_stdio_request(self, request)
    }

    /// Apply the same canonical read barrier before HTTP protocol dispatch.
    pub fn process_http_request(&mut self, request: &Value) -> Result<McpHttpProcessResult, Value> {
        let _read_guard = match acquire_request_ordinary_write_gate(self.paths(), request) {
            Ok(guard) => guard,
            Err(message) => {
                return if let Some(id) = request_id(request) {
                    Err(jsonrpc_error(id, -32603, message, None))
                } else {
                    Ok(McpHttpProcessResult {
                        response: None,
                        notifications: Vec::new(),
                        accepted_notification: true,
                        session_stale: false,
                    })
                };
            }
        };
        process_http_request(self, request)
    }
}

/// A request log sink and the server name records carry.
#[derive(Clone)]
struct RequestLogHandle {
    sink: Arc<dyn RequestLogSink>,
    server: String,
}

impl std::fmt::Debug for RequestLogHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RequestLogHandle")
            .field("server", &self.server)
            .finish_non_exhaustive()
    }
}

impl McpMethodHandler for McpProtocolCore {
    fn handle_method(
        &mut self,
        method: &str,
        params: Option<&Value>,
    ) -> Result<McpMethodOutcome, McpMethodError> {
        if self.request_log.is_none() || method.starts_with("notifications/") {
            return self.serve_method(method, params);
        }
        let started = std::time::Instant::now();
        let result = self.serve_method(method, params);
        self.log_request(method, params, &result, started.elapsed());
        result
    }

    fn list_changed_notifications(&mut self) -> Vec<Value> {
        if self.list_changes_on_responses {
            self.legacy.list_changed_notifications(&self.authority)
        } else {
            Vec::new()
        }
    }
}

impl McpProtocolCore {
    fn serve_method(
        &mut self,
        method: &str,
        params: Option<&Value>,
    ) -> Result<McpMethodOutcome, McpMethodError> {
        let progress = McpProgress::for_request(params, self.notifier.as_ref());
        if method == "tools/call" {
            if let Some(session) = crate::mcp_hub::session_of_hub_call(params) {
                self.hub_session = Some(session);
            }
        }
        if let Some(meta) = modern_meta(params)? {
            let mut reported = McpClientAttribution::default();
            reported.record_implementation(meta.client_info.as_ref());
            let client = self.client(&reported);
            let response = handle(
                &McpRequestContext {
                    authority: &self.authority,
                    client: &client,
                    era: McpEra::Modern,
                    host: &self.host,
                    operations: self.operations.as_deref(),
                    subscriptions: self.subscriptions,
                    progress: progress.as_ref(),
                    cancellation: self.cancellation.as_ref(),
                    renders: self.renders.as_deref(),
                },
                method,
                params,
            )?;
            // Modern clients learn of list changes by subscribing, not
            // through notifications piggybacked on responses.
            return Ok(McpMethodOutcome {
                response,
                emit_list_notifications: false,
            });
        }
        let response = match method {
            "initialize" => Some(self.legacy.initialize(&self.authority, &self.host, params)),
            "ping" => Some(Value::Object(serde_json::Map::new())),
            "notifications/initialized" => None,
            _ => {
                let client = self.client(self.legacy.client());
                handle(
                    &McpRequestContext {
                        authority: &self.authority,
                        client: &client,
                        era: McpEra::Legacy,
                        host: &self.host,
                        operations: self.operations.as_deref(),
                        subscriptions: self.subscriptions,
                        progress: progress.as_ref(),
                        cancellation: self.cancellation.as_ref(),
                        renders: self.renders.as_deref(),
                    },
                    method,
                    params,
                )?
            }
        };
        Ok(McpMethodOutcome {
            response,
            emit_list_notifications: !matches!(
                method,
                "initialize" | "notifications/initialized" | "notifications/cancelled"
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{McpProtocolCore, McpProtocolHost};
    use crate::mcp_dispatch::McpMethodHandler;
    use crate::mcp_help::HelpTopicReport;
    use vulcan_core::VaultPaths;

    fn no_command_help(_: &[String]) -> Result<HelpTopicReport, String> {
        Err("unknown command help".to_string())
    }

    fn no_help_candidates(_: &str) -> Vec<String> {
        vec![]
    }

    #[test]
    fn one_core_serves_legacy_and_modern_requests() {
        let vault = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(vault.path());
        let mut core = McpProtocolCore::new(
            &paths,
            Some("readonly"),
            McpProtocolHost {
                command_help: no_command_help,
                help_candidates: no_help_candidates,
                server_version: "test-version",
            },
        )
        .unwrap();

        // A modern request needs no handshake and carries its own client.
        let meta = serde_json::json!({"_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        }});
        let modern = core.handle_method("tools/list", Some(&meta)).unwrap();
        assert!(!modern.emit_list_notifications);
        let listed = modern.response.unwrap();
        assert_eq!(listed["resultType"], "complete");
        assert!(listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "note_get"));
        assert_eq!(core.legacy_version(), None);

        // A legacy client still negotiates through initialize.
        let initialize = core
            .handle_method(
                "initialize",
                Some(&serde_json::json!({"protocolVersion": "2025-11-25"})),
            )
            .unwrap();
        assert_eq!(
            initialize.response.unwrap()["protocolVersion"],
            "2025-11-25"
        );
        assert_eq!(core.legacy_version(), Some("2025-11-25"));
        let legacy = core.handle_method("tools/list", None).unwrap();
        assert!(legacy.response.unwrap().get("resultType").is_none());
        assert!(core.handle_method("ping", None).unwrap().response.is_some());
    }

    #[test]
    fn a_cancelled_request_reaches_the_tool_and_a_later_one_runs() {
        let vault = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(vault.path());
        vulcan_core::initialize_vulcan_dir(&paths).unwrap();
        std::fs::write(vault.path().join("Home.md"), "# Home\n").unwrap();
        let mut core = McpProtocolCore::new(
            &paths,
            Some("daily-wiki-agent"),
            McpProtocolHost {
                command_help: no_command_help,
                help_candidates: no_help_candidates,
                server_version: "test-version",
            },
        )
        .unwrap();
        let scan = serde_json::json!({
            "name": "index_scan", "arguments": {"no_commit": true},
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {},
            }
        });
        let token = crate::execution::ExecutionCancellationToken::default();
        token.cancel();
        core.set_cancellation(Some(token));
        let stopped = core
            .handle_method("tools/call", Some(&scan))
            .unwrap()
            .response
            .unwrap();
        assert_eq!(stopped["isError"], true, "{stopped}");
        assert!(stopped["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("scan cancelled"));
        core.set_cancellation(None);
        let ran = core
            .handle_method("tools/call", Some(&scan))
            .unwrap()
            .response
            .unwrap();
        assert_eq!(ran["isError"], false, "{ran}");
        assert_eq!(ran["structuredContent"]["added"], 1);
    }

    #[test]
    fn a_watching_host_polls_list_changes_once_the_client_initialized() {
        let vault = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(vault.path());
        vulcan_core::initialize_vulcan_dir(&paths).unwrap();
        let mut core = McpProtocolCore::new(
            &paths,
            Some("unrestricted"),
            McpProtocolHost {
                command_help: no_command_help,
                help_candidates: no_help_candidates,
                server_version: "watch",
            },
        )
        .unwrap();
        core.watch_list_changes();
        let prompts = vault.path().join("AI/Prompts");
        std::fs::create_dir_all(&prompts).unwrap();
        std::fs::write(prompts.join("one.md"), "---\nname: one\n---\nOne.\n").unwrap();
        // Nothing is announced before the client initialized.
        assert!(core.poll_list_changes().is_empty());
        core.handle_method("initialize", None).unwrap();
        // Responses no longer carry list changes; the poll does.
        let listed = core.handle_method("prompts/list", None).unwrap();
        assert!(listed.emit_list_notifications);
        assert!(core.list_changed_notifications().is_empty());
        let changes = core.poll_list_changes();
        assert!(
            changes
                .iter()
                .any(|change| change["method"] == "notifications/prompts/list_changed"),
            "{changes:?}"
        );
        assert!(core.poll_list_changes().is_empty());
    }

    #[test]
    fn persistent_core_routes_methods_with_injected_host_catalog() {
        let vault = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(vault.path());
        let mut core = McpProtocolCore::new(
            &paths,
            Some("readonly"),
            McpProtocolHost {
                command_help: no_command_help,
                help_candidates: no_help_candidates,
                server_version: "app-core-test",
            },
        )
        .unwrap();
        let initialized = core.handle_method("initialize", None).unwrap();
        assert_eq!(
            initialized.response.unwrap()["serverInfo"]["version"],
            "app-core-test"
        );
        let listed = core.handle_method("tools/list", None).unwrap();
        assert!(listed.response.unwrap()["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "note_get"));
    }

    #[test]
    fn both_core_transports_refuse_invalid_pending_write_state_without_removing_it() {
        let vault = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(vault.path());
        vulcan_core::initialize_vulcan_dir(&paths).unwrap();
        let mut core = McpProtocolCore::new(
            &paths,
            Some("readonly"),
            McpProtocolHost {
                command_help: no_command_help,
                help_candidates: no_help_candidates,
                server_version: "app-core-test",
            },
        )
        .unwrap();
        let state = paths
            .operational_state_dir()
            .unwrap()
            .join("ordinary-write");
        std::fs::create_dir_all(&state).unwrap();
        let journal = state.join("journal.json");
        std::fs::write(&journal, b"{}").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&journal, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let request = serde_json::json!({"jsonrpc":"2.0", "id":7, "method":"tools/list"});
        let stdio = core.process_request(request.clone());
        assert_eq!(stdio[0]["id"], 7);
        assert_eq!(stdio[0]["error"]["code"], -32603);
        let http = core.process_http_request(&request).unwrap_err();
        assert_eq!(http, stdio[0]);
        let notification =
            serde_json::json!({"jsonrpc":"2.0", "method":"notifications/initialized"});
        assert!(core.process_request(notification.clone()).is_empty());
        let accepted = core.process_http_request(&notification).unwrap();
        assert!(accepted.accepted_notification);
        assert!(accepted.response.is_none());
        assert_eq!(std::fs::read(&journal).unwrap(), b"{}");
    }

    #[test]
    fn every_request_is_recorded_with_its_caller_and_outcome() {
        let vault = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(vault.path());
        std::fs::write(vault.path().join("Note.md"), "# Note\n").unwrap();
        let mut core = McpProtocolCore::new(
            &paths,
            Some("readonly"),
            McpProtocolHost {
                command_help: no_command_help,
                help_candidates: no_help_candidates,
                server_version: "test-version",
            },
        )
        .unwrap();
        let log = crate::request_log::LocalRequestLog::at(state.path());
        core.set_request_log(std::sync::Arc::new(log.clone()), "stdio");
        core.set_grant("stdio@box".to_string(), "stdio@box".to_string());
        core.handle_method(
            "initialize",
            Some(&serde_json::json!({"protocolVersion": "2025-11-25",
                "clientInfo": {"name": "Probe", "version": "2"}})),
        )
        .unwrap();
        core.handle_method("notifications/initialized", None)
            .unwrap();
        let call = |name: &str, arguments: serde_json::Value| serde_json::json!({"name": name, "arguments": arguments});
        core.handle_method(
            "tools/call",
            Some(&call("note_get", serde_json::json!({"note": "Note"}))),
        )
        .unwrap();
        let _ = core.handle_method(
            "tools/call",
            Some(&call("note_get", serde_json::json!({"note": "Missing"}))),
        );
        let _ = core.handle_method("bogus/method", None);

        let records = log
            .query(&crate::request_log::RequestQuery {
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        let methods: Vec<&str> = records
            .iter()
            .map(|record| record.method.as_str())
            .collect();
        // Newest first; notifications are not requests.
        assert_eq!(
            methods,
            ["bogus/method", "tools/call", "tools/call", "initialize"]
        );
        assert!(
            records[0].outcome.starts_with("jsonrpc:"),
            "{:?}",
            records[0]
        );
        assert_eq!(records[1].outcome, "not_found");
        assert_eq!(records[2].outcome, "ok");
        assert_eq!(records[2].tool.as_deref(), Some("note_get"));
        assert_eq!(records[2].arguments["note"], "Note");
        assert_eq!(records[2].client.as_deref(), Some("Probe 2"));
        assert_eq!(records[2].grant_name.as_deref(), Some("stdio@box"));
        assert_eq!(records[2].profile, "readonly");
        assert_eq!(records[2].server, "stdio");
        assert!(records[2].result_bytes > 0);
    }
}
