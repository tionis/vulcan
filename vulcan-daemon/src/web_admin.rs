//! The web app's operator views (roadmap 13.2, `docs/specs/web-app.md` §7):
//! the state of each vault an operator runs, the daemon's health, and
//! service tokens made in the browser.
//!
//! Everything here is read from what `vulcan daemon status` and `vulcan
//! vault list` read: the registry and the daemon's durable state, with the
//! running daemon asked over its companion transport for what lives only in
//! its memory (job progress, watcher components, cache freshness). So the
//! views work for a listener inside the daemon and for one run on its own
//! (`vulcan mcp remote run`), and say so when no daemon answers.
//!
//! An operator is a person `[hub.roles] operator` names in a vault; they see
//! only the vaults of this listener they operate, and errors of those.

use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::hub_web::{json_error, json_response};
use crate::mcp_execution::McpRequestCore;
use crate::mcp_http_codec::{McpHttpRequest, McpHttpResponse};
use crate::mcp_http_driver::McpHttpDriver;
use crate::process::{DaemonProcessContext, DaemonStatusReport};
use crate::web_app_api::{web_vaults, WebVault};

/// The most recent errors the health view lists.
const MAX_ERRORS: usize = 50;
/// Sync failures read per vault for the error list, newest first.
const SYNC_FAILURES_PER_VAULT: usize = 10;

/// Where a listener reads the device's daemon state from.
#[derive(Debug, Clone)]
pub struct AdminSource {
    /// The registry and state directory; `None` reads no daemon state.
    pub process: Option<DaemonProcessContext>,
    /// When this listener started, for its uptime.
    pub started_unix_ms: u64,
}

impl Default for AdminSource {
    fn default() -> Self {
        Self {
            process: None,
            started_unix_ms: unix_ms(),
        }
    }
}

impl AdminSource {
    /// This user's registry and state, as the CLI reads them.
    #[must_use]
    pub fn user_default() -> Self {
        Self {
            process: DaemonProcessContext::user_default().ok(),
            ..Self::default()
        }
    }

    /// The daemon state under `process`, for tests and embedders.
    #[must_use]
    pub fn at(process: DaemonProcessContext) -> Self {
        Self {
            process: Some(process),
            ..Self::default()
        }
    }
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

/// `GET admin/vaults` and `GET admin/health` of the hub API, for a person
/// signed in as `subject`; `None` for any other path. Others than
/// operators are refused.
pub(crate) fn admin_routes<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    path: &str,
    subject: &str,
    operator: bool,
) -> Option<McpHttpResponse> {
    let route = path
        .strip_prefix("admin/")
        .or((path == "admin").then_some(""))?;
    if !operator {
        return Some(json_error(
            403,
            "permission_denied",
            "the operator views are for operators",
        ));
    }
    if request.method != "GET" {
        return Some(json_error(405, "method_not_allowed", "method not allowed"));
    }
    let vaults = operated_vaults(context, subject);
    Some(match route {
        "vaults" => json_response(200, &vaults_report(&context.admin, &vaults)),
        "health" => json_response(
            200,
            &health_report(&context.admin, &vaults, context.sessions.len()),
        ),
        _ => json_error(404, "not_found", "not found"),
    })
}

/// The vaults of this listener whose hub names `subject`'s person an
/// operator.
fn operated_vaults<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    subject: &str,
) -> Vec<WebVault> {
    web_vaults(context)
        .into_iter()
        .filter(|vault| {
            let config = vulcan_core::load_vault_config(&vault.paths).config.hub;
            config.humans.iter().any(|(name, human)| {
                human
                    .me
                    .as_deref()
                    .is_some_and(|me| crate::hub_web::identity_matches(me, subject))
                    && vulcan_app::hub::is_operator(&config, name)
            })
        })
        .collect()
}

/// What the device's daemon state says, read once per request.
struct DeviceState {
    status: Option<DaemonStatusReport>,
    /// The running daemon's `GET /health`.
    live: Option<Value>,
}

impl DeviceState {
    fn read(source: &AdminSource) -> Self {
        let Some(process) = &source.process else {
            return Self {
                status: None,
                live: None,
            };
        };
        let status = crate::process::daemon_status(process).ok();
        let live = status
            .as_ref()
            .filter(|status| status.running)
            .and_then(|status| status.runtime.as_ref())
            .and_then(|record| crate::process::live_daemon_health(process, record).ok());
        Self { status, live }
    }

    fn running(&self) -> bool {
        self.status.as_ref().is_some_and(|status| status.running)
    }

    /// The registered wiki serving `vault`: the same id, else the same
    /// directory.
    fn registration(&self, vault: &WebVault) -> Option<&crate::registry::WikiRegistrationStatus> {
        let wikis = &self.status.as_ref()?.registered_wikis;
        wikis
            .iter()
            .find(|wiki| wiki.registration.id.as_str() == vault.id)
            .or_else(|| {
                wikis
                    .iter()
                    .find(|wiki| same_directory(&wiki.registration.path, vault.paths.vault_root()))
            })
    }

    /// The running daemon's health entry for the wiki `wiki_id`.
    fn live_vault(&self, wiki_id: &str) -> Option<&Value> {
        self.live
            .as_ref()?
            .get("vaults")?
            .as_array()?
            .iter()
            .find(|entry| entry["id"] == wiki_id)
    }
}

fn same_directory(left: &Path, right: &Path) -> bool {
    left == right
        || matches!(
            (left.canonicalize(), right.canonicalize()),
            (Ok(left), Ok(right)) if left == right
        )
}

/// `GET admin/vaults`: each operated vault with its health (the state
/// `vulcan vault list` shows), cache and watcher.
fn vaults_report(source: &AdminSource, vaults: &[WebVault]) -> Value {
    let device = DeviceState::read(source);
    let failures = source
        .process
        .as_ref()
        .and_then(|process| {
            vulcan_app::sync_failures::SyncFailureLog::in_state_root(&process.state_root)
                .read()
                .ok()
        })
        .unwrap_or_default();
    let entries = vaults
        .iter()
        .map(|vault| {
            let Some(wiki) = device.registration(vault) else {
                return json!({
                    "id": vault.id, "wiki_id": null, "registered": false,
                    "health": null, "cache": null, "watcher": null,
                });
            };
            let wiki_id = wiki.registration.id.as_str();
            let operational = device.status.as_ref().and_then(|status| {
                status
                    .wiki_statuses
                    .iter()
                    .find(|candidate| candidate.wiki_id == wiki_id)
            });
            let mut health = crate::vault_health::vault_health(wiki, operational);
            health.attach_last_failure(wiki_id, &failures);
            let live = device.live_vault(wiki_id);
            // The running daemon's view of the cache is fresher than the
            // completion it last wrote.
            let cache = live
                .map(|entry| entry["cache"].clone())
                .filter(|cache| !cache.is_null())
                .or_else(|| {
                    operational.and_then(|status| serde_json::to_value(&status.cache).ok())
                });
            json!({
                "id": vault.id,
                "wiki_id": wiki_id,
                "registered": true,
                "health": health,
                "cache": cache,
                "watcher": live.map(|entry| entry["watcher"].clone()),
            })
        })
        .collect::<Vec<_>>();
    json!({
        "daemon_running": device.running(),
        "checked_unix_ms": unix_ms(),
        "vaults": entries,
    })
}

/// `GET admin/health`: the daemon's process and services, this listener,
/// the watchers of the operated vaults, and their most recent errors.
fn health_report(source: &AdminSource, vaults: &[WebVault], mcp_sessions: usize) -> Value {
    let now = unix_ms();
    let device = DeviceState::read(source);
    let wiki_ids = vaults
        .iter()
        .filter_map(|vault| device.registration(vault))
        .map(|wiki| wiki.registration.id.as_str().to_string())
        .collect::<BTreeSet<_>>();
    let registration_ids = vaults
        .iter()
        .filter_map(|vault| device.registration(vault))
        .map(|wiki| wiki.registration.registration_id.to_string())
        .collect::<BTreeSet<_>>();
    let own_pid = std::process::id();
    let daemon = device.status.as_ref().map(|status| {
        let pid = status.runtime.as_ref().map(|record| record.pid);
        let services = status
            .services
            .iter()
            .filter(|service| match &service.scope {
                crate::host::ServiceScope::Vault { registration_id } => {
                    registration_ids.contains(registration_id)
                }
                _ => true,
            })
            .collect::<Vec<_>>();
        json!({
            "running": status.running,
            "pid": pid.filter(|_| status.running),
            "started_unix_ms": status.runtime.as_ref().filter(|_| status.running).map(|record| record.started_unix_ms),
            "uptime_ms": status.uptime_ms,
            "memory_rss_bytes": pid.filter(|_| status.running).and_then(resident_bytes),
            "probe_error": status.capability_probe_error,
            "services": services,
        })
    });
    let watchers = wiki_ids
        .iter()
        .filter_map(|id| {
            let watcher = device.live_vault(id)?.get("watcher")?;
            let components = watcher.get("components")?.as_object()?;
            let running = components
                .values()
                .filter(|component| component["running"] == true)
                .count();
            Some(json!({
                "vault": id, "running": running, "total": components.len(),
                "components": components,
            }))
        })
        .collect::<Vec<_>>();
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "checked_unix_ms": now,
        "daemon": daemon,
        "listener": {
            "pid": own_pid,
            "in_daemon": device
                .status
                .as_ref()
                .filter(|status| status.running)
                .and_then(|status| status.runtime.as_ref())
                .is_some_and(|record| record.pid == own_pid),
            "started_unix_ms": source.started_unix_ms,
            "uptime_ms": now.saturating_sub(source.started_unix_ms),
            "memory_rss_bytes": resident_bytes(own_pid),
            "mcp_sessions": mcp_sessions,
        },
        "watchers": watchers,
        "errors": recent_errors(source, &device, &wiki_ids, now),
    })
}

/// The newest errors about the vaults `wiki_ids` names: open problems,
/// recorded sync failures, watcher exits and scan errors, newest first.
fn recent_errors(
    source: &AdminSource,
    device: &DeviceState,
    wiki_ids: &BTreeSet<String>,
    now: u64,
) -> Vec<Value> {
    let mut errors = Vec::new();
    if let Some(process) = &source.process {
        for problem in crate::problems::open_problems(&process.state_root, Some(wiki_ids), now)
            .unwrap_or_default()
        {
            errors.push(json!({
                "at_unix_ms": problem.opened_unix_ms, "vault": problem.wiki_id,
                "source": "problem", "message": problem.what, "fix": problem.fix,
            }));
        }
        let failures =
            vulcan_app::sync_failures::SyncFailureLog::in_state_root(&process.state_root)
                .read()
                .unwrap_or_default();
        for wiki_id in wiki_ids {
            for record in failures
                .iter()
                .rev()
                .filter(|record| record.wiki_id.as_deref() == Some(wiki_id))
                .take(SYNC_FAILURES_PER_VAULT)
            {
                errors.push(json!({
                    "at_unix_ms": record
                        .recorded_at
                        .parse::<jiff::Timestamp>()
                        .ok()
                        .and_then(|time| u64::try_from(time.as_millisecond()).ok()),
                    "vault": wiki_id, "source": "sync", "message": record.summary(),
                }));
            }
        }
    }
    for wiki_id in wiki_ids {
        let Some(live) = device.live_vault(wiki_id) else {
            continue;
        };
        if let Some(error) = live["cache"]["error"].as_str() {
            errors.push(json!({
                "at_unix_ms": live["cache"]["completed_unix_ms"], "vault": wiki_id,
                "source": "index", "message": error,
            }));
        }
        let Some(components) = live["watcher"]["components"].as_object() else {
            continue;
        };
        for (name, component) in components {
            if let Some(error) = component["last_error"].as_str() {
                errors.push(json!({
                    "at_unix_ms": component["last_error_unix_ms"], "vault": wiki_id,
                    "source": "watcher", "component": name, "message": error,
                }));
            }
        }
    }
    errors.sort_by_key(|error| std::cmp::Reverse(error["at_unix_ms"].as_u64().unwrap_or(0)));
    errors.truncate(MAX_ERRORS);
    errors
}

/// The resident memory of process `pid`, where the system tells it
/// (`/proc` on Linux).
fn resident_bytes(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let line = status.lines().find(|line| line.starts_with("VmRSS:"))?;
    let kib = line
        .trim_start_matches("VmRSS:")
        .trim()
        .trim_end_matches("kB")
        .trim()
        .parse::<u64>()
        .ok()?;
    Some(kib * 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resident_memory_is_read_for_this_process_on_linux() {
        let found = resident_bytes(std::process::id());
        if cfg!(target_os = "linux") {
            assert!(found.is_some_and(|bytes| bytes > 0));
        }
        assert_eq!(resident_bytes(u32::MAX), None);
    }
}
