//! Change events of reference sources: what a refresh that changed a
//! replica sets off (`docs/specs/calendars-and-contacts.md`, Change events).
//!
//! Fan-out runs in the process that ran the refresh, after the replica is
//! committed, and only on the route's `owner_device` (or anywhere when the
//! route names none, the single-device case), so two devices never both act
//! on one change. Other devices refresh their replicas silently.
//!
//! - The agent hub gets a content-free `source.changed` record (name,
//!   generation, counts) when some subscription names the source.
//! - Plugins get the `on_source_change` post hook.
//!
//! Baseline deltas (first loads, full resyncs, replaced replicas) are not
//! news: they reach only hooks that opt in with `source_change_baseline`.
//! The agenda and the agenda feed hold no caches (they read the replicas on
//! each request and are served `no-store`); every agenda read reports each
//! source's generation, which views compare to know when to refetch.

use serde::Serialize;
use serde_json::{json, Value};
use vulcan_core::{VaultConfig, VaultPaths};

use super::delta::ItemKey;
use super::sources::RefreshReport;
use crate::hub::{record::SourceChangedData, Hub};
use crate::integrations::ensure_route_owner;
use crate::plugins::{dispatch_source_change, PluginHookOutcome};

/// What one source change set off.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SourceFanOut {
    /// Whether a `source.changed` record was appended to the vault's hub.
    pub hub_recorded: bool,
    /// The `on_source_change` hooks, run, failed or skipped.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<PluginHookOutcome>,
    /// What could not be done, such as a hub that would not open. The
    /// refresh succeeded all the same.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
}

/// Fans the change `report` describes out, when it has one and this device
/// owns route `name`; `None` otherwise. Never fails: problems end up in the
/// result's diagnostics and hook outcomes.
#[must_use]
pub fn fan_out_source_change(
    paths: &VaultPaths,
    config: &VaultConfig,
    name: &str,
    report: &RefreshReport,
) -> Option<SourceFanOut> {
    let route = config.integrations.routes.get(name)?;
    if report.delta.is_empty() || ensure_route_owner(name, route).is_err() {
        return None;
    }
    let delta = &report.delta;
    let mut outcome = SourceFanOut::default();
    if config.hub.enabled && !delta.baseline {
        let change = SourceChangedData {
            vault: vault_name(paths),
            source: name.to_string(),
            generation: report.generation,
            baseline: false,
            added: delta.added.len(),
            changed: delta.changed.len(),
            removed: delta.removed.len(),
        };
        match Hub::open(paths, &config.hub)
            .and_then(|hub| hub.record_source_change(&change, jiff::Timestamp::now()))
        {
            Ok(recorded) => outcome.hub_recorded = recorded,
            Err(error) => outcome
                .diagnostics
                .push(format!("the hub did not record the change: {error}")),
        }
    }
    outcome.hooks = dispatch_source_change(
        paths,
        name,
        delta.baseline,
        &hook_payload(name, route.connector.as_str(), report),
    );
    Some(outcome)
}

/// The `on_source_change` event: keys only. Hooks read the items through
/// the scoped calendar and contact surfaces.
fn hook_payload(name: &str, connector: &str, report: &RefreshReport) -> Value {
    let keys = |keys: &[ItemKey]| serde_json::to_value(keys).unwrap_or(Value::Null);
    json!({
        "kind": "source_change",
        "source": name,
        "connector": connector,
        "generation": report.generation,
        "baseline": report.delta.baseline,
        "added": keys(&report.delta.added),
        "changed": keys(&report.delta.changed),
        "removed": keys(&report.delta.removed),
    })
}

fn vault_name(paths: &VaultPaths) -> String {
    let root = paths.vault_root();
    root.canonicalize()
        .ok()
        .as_deref()
        .unwrap_or(root)
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests;
