#![forbid(unsafe_code)]

//! Long-lived Vulcan service boundaries.
//!
//! The initial slice owns the device-local multi-wiki registry. Async runtime,
//! HTTP, watcher, and scheduling modules will be added here without making the
//! registry depend on a running daemon.

mod adaptive_poll;
pub mod alert_delivery;
pub mod alerts;
pub mod api_tokens;
pub mod auto_commit_worker;
pub mod clone;
pub mod collab_ws;
pub mod companion;
pub mod conflict_worker;
pub mod credentials;
pub mod daemon_host;
pub mod declarative;
pub mod environment;
pub mod final_sync;
pub mod forward;
pub mod host;
pub mod hosted_executor;
pub mod hosted_jobs;
pub mod http;
pub mod http_policy;
pub mod hub_delivery;
pub mod hub_pairing;
pub mod hub_web;
#[cfg(feature = "web")]
pub mod jmap_push;
/// Without the `web` feature there is no HTTP client to hold JMAP
/// connections with; the service stays registered and idle.
#[cfg(not(feature = "web"))]
pub mod jmap_push {
    use std::sync::Arc;

    use crate::registry::WikiRegistry;
    use crate::shutdown::ShutdownSignal;
    use crate::source_watcher::SourceTriggers;
    use crate::watcher_health::WatcherHealthRegistry;

    /// Waits for `stop`.
    #[allow(clippy::unnecessary_wraps)]
    pub fn run_jmap_push(
        _registry: &WikiRegistry,
        _triggers: &Arc<SourceTriggers>,
        _health: &WatcherHealthRegistry,
        _runtime: &tokio::runtime::Handle,
        stop: &ShutdownSignal,
    ) -> Result<(), String> {
        while !stop.wait_timeout(std::time::Duration::from_millis(50)) {}
        Ok(())
    }
}
pub mod mcp_credentials;
pub mod mcp_execution;
pub mod mcp_grant_expiry;
pub mod mcp_hosted;
pub mod mcp_http_auth;
pub mod mcp_http_codec;
pub mod mcp_http_driver;
pub mod mcp_http_host;
pub mod mcp_http_routes;
#[cfg(feature = "oauth")]
pub mod mcp_oauth_authorize;
#[cfg(feature = "oauth")]
pub mod mcp_oauth_browser;
pub mod mcp_oauth_clients;
pub mod mcp_oauth_codes;
#[cfg(feature = "oauth")]
pub mod mcp_oauth_consent;
pub mod mcp_oauth_policy;
pub mod mcp_oauth_registration;
#[cfg(feature = "oauth")]
pub mod mcp_oauth_routes;
#[cfg(feature = "oauth")]
pub mod mcp_oauth_token;
pub mod mcp_remote;
pub mod mcp_remote_runtime;
pub mod mcp_session;
pub mod mcp_sse;
pub mod mcp_state;
pub mod mcp_sync_host;
pub mod mcp_transport;
pub mod mcp_web_sessions;
pub mod mcp_worker;
pub mod mutation_scheduler;
mod notice_text;
pub mod notify_ingress;
pub mod notify_worker;
pub mod observation;
pub mod preview;
pub mod problems;
pub mod process;
pub mod registry;
pub mod rest;
pub mod rest_canvas;
pub mod rest_hedgedoc;
pub mod rest_idempotency;
pub mod rest_integrations;
pub mod rest_lint;
pub mod rest_metabind;
pub mod rest_writes;
pub mod routed_reads;
pub mod runtime;
pub mod scan_runtime;
pub mod scheduler;
pub mod service;
pub mod shutdown;
pub mod source_watcher;
pub mod status;
pub mod supervisor;
pub mod sync;
pub mod telegram_api;
pub mod telegram_bot;
pub mod termux_scheduler;
pub mod transcription;
pub mod update_schedule;
pub mod vault_health;
pub mod vault_http;
pub mod vault_remotes;
pub mod vault_runtime;
pub mod vault_scan;
pub mod watch;
pub mod watcher_health;
pub mod web_admin;
pub mod web_app;
pub mod web_app_api;
pub mod worker_gate;
