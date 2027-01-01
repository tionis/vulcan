//! Named external-content routes and topology validation.

pub mod connectors;
pub mod contract;
#[cfg(test)]
pub(crate) mod golden;
pub mod live;
pub mod planner;
pub mod publication;
#[cfg(feature = "web")]
pub mod run;
pub mod sessions;
pub mod webhook;

use crate::silverbullet::SpaceKind;
use crate::{device_state, AppError};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use unicode_normalization::UnicodeNormalization;
use vulcan_core::config::{
    IntegrationConnectorConfig, IntegrationMissingPolicyConfig, IntegrationProfileConfig,
    IntegrationRouteAuthorityConfig, IntegrationRouteConfig, IntegrationRouteDirectionConfig,
    OutlinePublishProfileConfig, VaultConfig,
};
use vulcan_core::{validate_selection_plan, QueryAst, VaultPaths};

const ROUTE_STATE_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteDiagnosticSeverity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RouteDiagnostic {
    pub severity: RouteDiagnosticSeverity,
    pub route: String,
    pub field: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RouteValidationReport {
    pub valid: bool,
    pub route_count: usize,
    pub diagnostics: Vec<RouteDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IntegrationRouteView {
    pub name: String,
    #[serde(flatten)]
    pub config: IntegrationRouteConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteRunRecord {
    pub operation_id: String,
    pub started_unix_seconds: u64,
    pub completed_unix_seconds: Option<u64>,
    pub dry_run: bool,
    pub outcome: String,
    pub message: Option<String>,
    /// What the run changed; absent for runs recorded before counts were.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counts: Option<RouteRunCounts>,
    /// What started the run: `cli`, `timer` (`integration run --scheduled`),
    /// `schedule` (a daemon job), `rest`, or `webhook`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

/// The changes one route run made, kept in its history instead of any
/// remote content.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteRunCounts {
    /// Notes and attachments the pull wrote, moved, archived, or deleted.
    pub pull_changes: usize,
    /// Documents and attachments the publish created, updated, moved,
    /// uploaded, or archived.
    pub publish_changes: usize,
    pub conflicts: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteRuntimeState {
    pub version: u32,
    pub route: String,
    pub last_run: Option<RouteRunRecord>,
    pub last_successful_unix_seconds: Option<u64>,
    #[serde(default)]
    pub history: Vec<RouteRunRecord>,
}

pub struct RouteRunLock {
    _lock: crate::state_lock::StateLock,
    state_path: PathBuf,
    state: RouteRuntimeState,
}

impl RouteRunLock {
    pub fn finish(self, outcome: &str, message: Option<String>) -> Result<(), AppError> {
        self.finish_with_counts(outcome, message, None)
    }

    /// Records the run's outcome with what it changed.
    pub fn finish_with_counts(
        mut self,
        outcome: &str,
        message: Option<String>,
        counts: Option<RouteRunCounts>,
    ) -> Result<(), AppError> {
        let now = unix_seconds()?;
        let completed_record = {
            let record = self.state.last_run.as_mut().ok_or_else(|| {
                AppError::operation("route run state omitted its active operation")
            })?;
            record.completed_unix_seconds = Some(now);
            record.outcome = outcome.to_string();
            record.message = message;
            record.counts = counts;
            record.clone()
        };
        if outcome == "completed" {
            self.state.last_successful_unix_seconds = Some(now);
        }
        self.state.history.push(completed_record);
        trim_route_history(&mut self.state.history);
        save_route_state(&self.state_path, &self.state)
    }
}

/// The environment variable that names a runner, such as `ci`, for owner
/// checks. When set, it replaces this device's ID in them, so a CI job without
/// a persistent device identity can be the one publisher of a route or profile.
pub const RUNNER_ENV: &str = "VULCAN_RUNNER";

/// Who this process is for `owner_device` checks: `VULCAN_RUNNER` when set,
/// else this device's ID. The bool is whether it is a runner name.
fn local_owner_identity() -> Option<(String, bool)> {
    if let Some(runner) = std::env::var(RUNNER_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        return Some((runner, true));
    }
    crate::device_identity::DeviceIdentityStore::user_default()
        .ok()
        .and_then(|store| store.inspect().device_id)
        .map(|id| (id, false))
}

/// Whether this process is `owner` for owner checks: its `VULCAN_RUNNER`
/// name when set, else this device's ID (case-insensitive). Used for a
/// vault's notification `sender` (`docs/design/notifications.md` §3.2).
#[must_use]
pub fn is_local_owner(owner: &str) -> bool {
    check_owner("", owner.trim(), local_owner_identity()).is_ok()
}

/// Refuses to apply a route on any device other than its configured owner.
///
/// Route mappings, pending creates, and run locks are device-local state, so the shared route
/// configuration names the one device (or `VULCAN_RUNNER` runner) allowed to mutate the remote.
/// Planning and dry runs are always allowed. A route without `owner_device` keeps the
/// single-device behavior.
pub fn ensure_route_owner(name: &str, route: &IntegrationRouteConfig) -> Result<(), AppError> {
    let Some(owner) = route.owner_device.as_deref() else {
        return Ok(());
    };
    check_owner(
        &format!("integration route `{name}`"),
        owner,
        local_owner_identity(),
    )
}

/// Refuses a scheduled job that would run a route on a device other than
/// the route's `owner_device`, before it runs, so the schedule and the
/// route cannot disagree about who the runner is.
pub fn ensure_scheduled_route_runner(
    name: &str,
    route: &IntegrationRouteConfig,
    node: &str,
) -> Result<(), AppError> {
    match route.owner_device.as_deref() {
        Some(owner) if owner != node => Err(AppError::operation(format!(
            "the job runs integration route `{name}` on `{node}`, but the route's `owner_device` is `{owner}`; make the owner the job's node or change `owner_device` deliberately"
        ))),
        _ => Ok(()),
    }
}

/// Refuses a live publish of an Outline profile anywhere but its `owner_device`.
pub fn ensure_publish_profile_owner(
    name: &str,
    profile: &vulcan_core::config::OutlinePublishProfileConfig,
) -> Result<(), AppError> {
    let Some(owner) = profile.owner_device.as_deref() else {
        return Ok(());
    };
    check_owner(
        &format!("Outline profile `{name}`"),
        owner,
        local_owner_identity(),
    )
}

/// Whether this device may apply `route`. Batch runs (`--all`, `--scheduled`) use this to skip
/// routes owned by another device instead of failing on every timer tick.
#[must_use]
pub fn route_applies_on_this_device(route: &IntegrationRouteConfig) -> bool {
    ensure_route_owner("", route).is_ok()
}

fn check_owner(what: &str, owner: &str, local: Option<(String, bool)>) -> Result<(), AppError> {
    match local {
        Some((local, _)) if local.eq_ignore_ascii_case(owner) => Ok(()),
        Some((local, true)) => Err(AppError::operation(format!(
            "{what} is owned by {owner}; this run is runner {local} (`{RUNNER_ENV}`). \
             Run it where it belongs or change `owner_device` deliberately"
        ))),
        Some((local, false)) => Err(AppError::operation(format!(
            "{what} is owned by {owner}; this device is {local}. \
             Run it on the owning device (or set `{RUNNER_ENV}` in a CI job) or change \
             `owner_device` deliberately"
        ))),
        None => Err(AppError::operation(format!(
            "{what} is owned by {owner}, but this installation has no device identity and \
             `{RUNNER_ENV}` is not set; check `vulcan device show`"
        ))),
    }
}

pub fn begin_route_run(
    paths: &VaultPaths,
    route: &str,
    dry_run: bool,
) -> Result<RouteRunLock, AppError> {
    begin_route_run_from(paths, route, dry_run, None)
}

/// [`begin_route_run`] recording what started the run.
pub fn begin_route_run_from(
    paths: &VaultPaths,
    route: &str,
    dry_run: bool,
    origin: Option<&str>,
) -> Result<RouteRunLock, AppError> {
    validate_state_route_name(route)?;
    let state_path = route_state_path(paths, route)?;
    let directory = state_path.parent().expect("route state has a parent");
    let lock =
        crate::state_lock::StateLock::acquire(&directory.join(format!("{route}.lock")), || {
            format!("integration route `{route}` is already running")
        })?;
    device_state::migrate_file(paths, &route_relative_path(route))?;
    let mut state = load_route_runtime_state(paths, route)?.unwrap_or(RouteRuntimeState {
        version: ROUTE_STATE_VERSION,
        route: route.to_string(),
        last_run: None,
        last_successful_unix_seconds: None,
        history: Vec::new(),
    });
    let now = unix_seconds()?;
    if let Some(previous) = state
        .last_run
        .as_mut()
        .filter(|run| run.completed_unix_seconds.is_none())
    {
        previous.completed_unix_seconds = Some(now);
        previous.outcome = "interrupted".to_string();
        previous.message = Some("a later run recovered an incomplete route checkpoint".to_string());
        state.history.push(previous.clone());
        trim_route_history(&mut state.history);
    }
    state.last_run = Some(RouteRunRecord {
        operation_id: ulid::Ulid::new().to_string(),
        started_unix_seconds: now,
        completed_unix_seconds: None,
        dry_run,
        outcome: "running".to_string(),
        message: None,
        counts: None,
        origin: origin.map(str::to_string),
    });
    save_route_state(&state_path, &state)?;
    Ok(RouteRunLock {
        _lock: lock,
        state_path,
        state,
    })
}

fn trim_route_history(history: &mut Vec<RouteRunRecord>) {
    const MAX_HISTORY: usize = 50;
    if history.len() > MAX_HISTORY {
        history.drain(..history.len() - MAX_HISTORY);
    }
}

pub fn load_route_runtime_state(
    paths: &VaultPaths,
    route: &str,
) -> Result<Option<RouteRuntimeState>, AppError> {
    validate_state_route_name(route)?;
    let path = device_state::readable_path(paths, &route_relative_path(route))?;
    if !path.exists() {
        return Ok(None);
    }
    let state: RouteRuntimeState =
        serde_json::from_slice(&fs::read(&path).map_err(AppError::operation)?)
            .map_err(|_| AppError::operation("integration route state contains malformed JSON"))?;
    if state.version != ROUTE_STATE_VERSION || state.route != route {
        return Err(AppError::operation(
            "integration route state belongs to another route or version",
        ));
    }
    Ok(Some(state))
}

/// The lock a route's runs hold, for other workflows that change the
/// route's durable state (such as `hedgedoc create` recording a new note).
///
/// # Errors
///
/// `state_locked` while a run (or another holder) has it.
#[cfg(feature = "web")]
pub(crate) fn lock_route(
    paths: &VaultPaths,
    route: &str,
) -> Result<crate::state_lock::StateLock, AppError> {
    let state_path = route_state_path(paths, route)?;
    let directory = state_path.parent().expect("route state has a parent");
    crate::state_lock::StateLock::acquire(&directory.join(format!("{route}.lock")), || {
        format!("integration route `{route}` is running")
    })
}

fn route_state_path(paths: &VaultPaths, route: &str) -> Result<PathBuf, AppError> {
    validate_state_route_name(route)?;
    device_state::path(paths, &route_relative_path(route))
}

fn route_relative_path(route: &str) -> PathBuf {
    PathBuf::from("integrations/routes").join(format!("{route}.json"))
}

fn validate_state_route_name(route: &str) -> Result<(), AppError> {
    if route.is_empty()
        || !route
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(AppError::operation(
            "route names may contain only ASCII letters, digits, '-' and '_'",
        ));
    }
    Ok(())
}

fn save_route_state(path: &Path, state: &RouteRuntimeState) -> Result<(), AppError> {
    vulcan_core::durable::replace_json(path, state, vulcan_core::durable::Durability::Full)
        .map_err(AppError::operation)
}

fn unix_seconds() -> Result<u64, AppError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(AppError::operation)
}

#[must_use]
pub fn list_routes(config: &VaultConfig) -> Vec<IntegrationRouteView> {
    config
        .integrations
        .routes
        .iter()
        .map(|(name, route)| IntegrationRouteView {
            name: name.clone(),
            config: route.clone(),
        })
        .collect()
}

#[must_use]
pub fn route(config: &VaultConfig, name: &str) -> Option<IntegrationRouteView> {
    config
        .integrations
        .routes
        .get(name)
        .cloned()
        .map(|config| IntegrationRouteView {
            name: name.to_string(),
            config,
        })
}

/// What `integration status` reports for one route, from the CLI and the
/// daemon alike: its policy, run history, bindings, and pull conflicts.
#[derive(Debug, Clone, Serialize)]
pub struct RouteStatusReport {
    pub route: String,
    pub enabled: bool,
    pub direction: IntegrationRouteDirectionConfig,
    pub authority: IntegrationRouteAuthorityConfig,
    pub schedule: Option<String>,
    pub runtime: Option<RouteRuntimeState>,
    pub binding_count: usize,
    pub conflicts: Option<crate::pull::outline::OutlinePullConflictStatusReport>,
    /// A SilverBullet or Git wiki route's conflicts waiting for review.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_conflicts: Option<crate::silverbullet::SpaceConflictReport>,
}

/// The status of route `name`, which must be configured with an Outline
/// profile that names its collection.
pub fn route_status(
    paths: &VaultPaths,
    config: &VaultConfig,
    name: &str,
) -> Result<RouteStatusReport, AppError> {
    let route = config
        .integrations
        .routes
        .get(name)
        .ok_or_else(|| AppError::operation(format!("unknown integration route `{name}`")))?;
    let folder_count = match space_kind(route.connector) {
        Some(kind) => Some(crate::silverbullet::pulled_file_count(paths, kind, name)?),
        None if route.connector == IntegrationConnectorConfig::HedgeDoc => {
            Some(crate::hedgedoc::bound_note_count(paths, name)?)
        }
        None if route.connector == IntegrationConnectorConfig::RpgEngine => {
            Some(crate::rpgengine::mapped_page_count(paths, name)?)
        }
        None => None,
    };
    if let Some(binding_count) = folder_count {
        let pending_conflicts = space_kind(route.connector)
            .map(|kind| {
                crate::silverbullet::space_conflicts(
                    paths,
                    kind,
                    name,
                    crate::silverbullet::SpaceConflictOperation::Status,
                    false,
                    &|_| Ok(()),
                )
            })
            .transpose()?;
        return Ok(RouteStatusReport {
            route: name.to_string(),
            enabled: route.enabled,
            direction: route.direction,
            authority: route.authority,
            schedule: route.schedule.clone(),
            runtime: load_route_runtime_state(paths, name)?,
            binding_count,
            conflicts: None,
            pending_conflicts,
        });
    }
    let collection_id = config
        .publish
        .outline
        .profiles
        .get(&route.profile)
        .ok_or_else(|| AppError::operation(format!("unknown Outline profile `{}`", route.profile)))?
        .collection_id
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| AppError::operation("Outline route profile requires `collection_id`"))?;
    let runtime = load_route_runtime_state(paths, name)?;
    let binding_count =
        crate::pull::outline::load_outline_pulled_bindings(paths, name, collection_id)?.len();
    let conflicts = route
        .local_root
        .as_deref()
        .and_then(Path::to_str)
        .map(|destination| {
            crate::pull::outline::outline_pull_conflict_status(
                paths,
                name,
                collection_id,
                destination,
            )
        })
        .transpose()?;
    Ok(RouteStatusReport {
        route: name.to_string(),
        enabled: route.enabled,
        direction: route.direction,
        authority: route.authority,
        schedule: route.schedule.clone(),
        runtime,
        binding_count,
        conflicts,
        pending_conflicts: None,
    })
}

/// What `integration status` reports for a read-only reference source
/// (`webcal`, `caldav`, `carddav`): its policy, run history, and replica.
#[derive(Debug, Clone, Serialize)]
pub struct ReferenceRouteStatusReport {
    pub route: String,
    pub connector: IntegrationConnectorConfig,
    pub enabled: bool,
    pub direction: IntegrationRouteDirectionConfig,
    pub authority: IntegrationRouteAuthorityConfig,
    pub schedule: Option<String>,
    pub runtime: Option<RouteRuntimeState>,
    /// The replica, unless the caller's permissions hide the source.
    pub source: Option<crate::pim::SourceStatus>,
}

/// The status of any configured route, as `vulcan integration status
/// --output json` prints it and the daemon's REST API answers it.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum RouteStatusView {
    Route(RouteStatusReport),
    ReferenceSource(ReferenceRouteStatusReport),
}

/// The status of route `name`, of any connector, read as `guard` may.
pub fn route_status_view(
    paths: &VaultPaths,
    config: &VaultConfig,
    name: &str,
    guard: &impl vulcan_core::PermissionGuard,
) -> Result<RouteStatusView, AppError> {
    let route = config
        .integrations
        .routes
        .get(name)
        .ok_or_else(|| AppError::operation(format!("unknown integration route `{name}`")))?;
    if !route.connector.is_reference_source() {
        return route_status(paths, config, name).map(RouteStatusView::Route);
    }
    let source = crate::pim::list_sources(paths, config, guard)?
        .into_iter()
        .find(|source| source.name == name);
    Ok(RouteStatusView::ReferenceSource(
        ReferenceRouteStatusReport {
            route: name.to_string(),
            connector: route.connector,
            enabled: route.enabled,
            direction: route.direction,
            authority: route.authority,
            schedule: route.schedule.clone(),
            runtime: load_route_runtime_state(paths, name)?,
            source,
        },
    ))
}

/// The plan of a reference source's run: a refresh of its device-local
/// replica, which changes nothing in the vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReferenceRoutePlan {
    pub route: String,
    pub connector: IntegrationConnectorConfig,
    pub dry_run: bool,
    pub action: &'static str,
}

/// The plan `vulcan integration plan` prints for reference source `name`.
///
/// # Errors
///
/// When the route is unknown, not a reference source, or disabled.
pub fn reference_route_plan(
    config: &VaultConfig,
    name: &str,
) -> Result<ReferenceRoutePlan, AppError> {
    let route = config
        .integrations
        .routes
        .get(name)
        .filter(|route| route.connector.is_reference_source())
        .ok_or_else(|| AppError::operation(format!("`{name}` is not a reference source route")))?;
    if !route.enabled {
        return Err(AppError::operation(format!(
            "integration route `{name}` is disabled"
        )));
    }
    Ok(ReferenceRoutePlan {
        route: name.to_string(),
        connector: route.connector,
        dry_run: true,
        action: "refresh",
    })
}

/// What `integration conflicts` found or did for one route.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum RouteConflictReport {
    /// A SilverBullet or Git wiki route's pending conflicts.
    Folder(crate::silverbullet::SpaceConflictReport),
    /// An Outline route's marker files.
    Outline(crate::pull::outline::OutlinePullConflictStatusReport),
}

impl RouteConflictReport {
    /// The vault paths a live abort rewrote, for auto-commit.
    #[must_use]
    pub fn changed_paths(&self) -> Vec<String> {
        match self {
            Self::Folder(report) => report.changed_paths(),
            Self::Outline(report) if report.applied => report
                .files
                .iter()
                .map(|file| file.local_path.clone())
                .collect(),
            Self::Outline(_) => Vec::new(),
        }
    }
}

/// Shows, continues, or aborts the conflicts a pull or mirror route marked
/// for review, without contacting the remote. `authorize_write` sees every
/// vault path an abort rewrites first. An Outline route keeps no pending
/// state, so its `continue` only checks that no markers remain: its next run
/// adopts the resolutions.
///
/// # Errors
///
/// For unknown routes, routes of other connectors, malformed state or
/// markers, a `continue` while markers remain, or a refused write.
pub fn route_conflicts(
    paths: &VaultPaths,
    config: &VaultConfig,
    name: &str,
    operation: crate::silverbullet::SpaceConflictOperation,
    dry_run: bool,
    authorize_write: &dyn Fn(&str) -> Result<(), AppError>,
) -> Result<RouteConflictReport, AppError> {
    use crate::silverbullet::SpaceConflictOperation as Operation;
    let route = config
        .integrations
        .routes
        .get(name)
        .ok_or_else(|| AppError::operation(format!("unknown integration route `{name}`")))?;
    if let Some(kind) = space_kind(route.connector) {
        return crate::silverbullet::space_conflicts(
            paths,
            kind,
            name,
            operation,
            dry_run,
            authorize_write,
        )
        .map(RouteConflictReport::Folder);
    }
    if route.connector != IntegrationConnectorConfig::Outline {
        return Err(AppError::operation_with_code(
            "unsupported_operation",
            format!(
                "route `{name}` uses the `{}` connector, which keeps no conflict markers; conflicts work on Outline, SilverBullet, and Git wiki routes",
                route.connector.as_str()
            ),
        ));
    }
    let collection_id = config
        .publish
        .outline
        .profiles
        .get(&route.profile)
        .ok_or_else(|| AppError::operation(format!("unknown Outline profile `{}`", route.profile)))?
        .collection_id
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| AppError::operation("Outline route profile requires `collection_id`"))?;
    let destination = route
        .local_root
        .as_deref()
        .and_then(Path::to_str)
        .ok_or_else(|| AppError::operation("an Outline pull route requires `local_root`"))?;
    let report = match operation {
        Operation::Status | Operation::Continue => {
            crate::pull::outline::outline_pull_conflict_status(
                paths,
                name,
                collection_id,
                destination,
            )?
        }
        Operation::Abort => crate::pull::outline::abort_outline_pull_conflicts(
            paths,
            name,
            collection_id,
            destination,
            dry_run,
            authorize_write,
        )?,
    };
    if operation == Operation::Continue && report.found_conflict_files > 0 {
        return Err(AppError::operation_with_code(
            "conflicts_unresolved",
            format!(
                "cannot continue while {} file(s) still hold conflict markers",
                report.found_conflict_files
            ),
        ));
    }
    Ok(RouteConflictReport::Outline(report))
}

/// Integration routes refuse to run on configuration that failed to parse,
/// or whose diagnostics concern the sections routes read (`integrations`,
/// `publish`, `permissions`, `folder_notes`), since a dropped section could
/// silently change what a route touches. Diagnostics about other sections,
/// such as untrusted embedding settings, do not block them. The refusal
/// names the diagnostics.
#[must_use]
pub fn config_refusal(diagnostics: &[vulcan_core::ConfigDiagnostic]) -> Option<String> {
    const SECTIONS: [&str; 4] = ["integrations", "publish", "permissions", "folder_notes"];
    let blocking = diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic.kind == vulcan_core::ConfigDiagnosticKind::ParseFailure
                || SECTIONS.iter().any(|section| {
                    // An ignored key blocks only when it is in one of these
                    // sections, not when its name merely mentions one.
                    if diagnostic.message.starts_with("ignored unknown ") {
                        diagnostic.message.contains(&format!(" key `{section}."))
                    } else {
                        diagnostic.message.contains(section)
                    }
                })
        })
        .collect::<Vec<_>>();
    if blocking.is_empty() {
        return None;
    }
    let mut message =
        "cannot manage integration routes while configuration has diagnostics:".to_string();
    for diagnostic in blocking {
        message.push_str("\n  ");
        message.push_str(&diagnostic.path.display().to_string());
        message.push_str(": ");
        message.push_str(&diagnostic.message);
    }
    Some(message)
}

#[must_use]
pub fn validate_routes(config: &VaultConfig) -> RouteValidationReport {
    let mut diagnostics = Vec::new();
    for (name, route) in &config.integrations.routes {
        validate_route(config, name, route, &mut diagnostics);
    }
    validate_route_ownership(&config.integrations.routes, &mut diagnostics);
    validate_route_owner_devices(config, &mut diagnostics);
    validate_route_dependencies(&config.integrations.routes, &mut diagnostics);
    let valid = diagnostics
        .iter()
        .all(|diagnostic| diagnostic.severity != RouteDiagnosticSeverity::Error);
    RouteValidationReport {
        valid,
        route_count: config.integrations.routes.len(),
        diagnostics,
    }
}

#[allow(clippy::too_many_lines)]
fn validate_route(
    config: &VaultConfig,
    name: &str,
    route: &IntegrationRouteConfig,
    diagnostics: &mut Vec<RouteDiagnostic>,
) {
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        error(
            diagnostics,
            name,
            "name",
            "route names may contain only ASCII letters, digits, `_`, and `-`",
        );
    }
    let descriptor = connectors::descriptor(route.connector);
    validate_route_mode(descriptor, name, route, diagnostics);
    validate_route_fields(descriptor, name, route, diagnostics);
    if route.connector.is_reference_source() {
        validate_reference_route(config, name, route, diagnostics);
        return;
    }
    let noun = descriptor.label;
    if route.profile.trim().is_empty() {
        error(
            diagnostics,
            name,
            "profile",
            format!("a {noun} profile is required"),
        );
        return;
    }
    if !route
        .profile
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        error(
            diagnostics,
            name,
            "profile",
            format!("{noun} profile names used by routes may contain only ASCII letters, digits, `_`, and `-`"),
        );
    }
    match route.connector {
        IntegrationConnectorConfig::Outline => {
            let Some(profile) = config.publish.outline.profiles.get(&route.profile) else {
                error(
                    diagnostics,
                    name,
                    "profile",
                    format!("Outline profile `{}` does not exist", route.profile),
                );
                return;
            };
            validate_profile(name, route.direction, profile, diagnostics);
        }
        IntegrationConnectorConfig::SilverBullet => {
            if !validate_silverbullet_route(config, name, route, diagnostics) {
                return;
            }
        }
        IntegrationConnectorConfig::Webcal
        | IntegrationConnectorConfig::Caldav
        | IntegrationConnectorConfig::Carddav => return,
        IntegrationConnectorConfig::GitWiki => {
            if !validate_gitwiki_route(config, name, route, diagnostics) {
                return;
            }
        }
        IntegrationConnectorConfig::HedgeDoc => {
            if !validate_hedgedoc_route(config, name, route, diagnostics) {
                return;
            }
        }
        IntegrationConnectorConfig::RpgEngine => {
            if !validate_rpgengine_route(config, name, route, diagnostics) {
                return;
            }
        }
    }

    // HedgeDoc routes work on bound notes wherever they are; `local_root`
    // only narrows them.
    if route.direction.pulls() && route.connector != IntegrationConnectorConfig::HedgeDoc {
        match route.local_root.as_deref() {
            Some(path) if valid_local_root(path) => {}
            Some(_) => error(
                diagnostics,
                name,
                "local_root",
                "pulling requires a non-internal relative vault directory",
            ),
            None => error(
                diagnostics,
                name,
                "local_root",
                "pulling requires `local_root`",
            ),
        }
    }
    if route.max_depth.is_some()
        && route.remote_roots.is_empty()
        && space_kind(route.connector).is_none()
    {
        error(
            diagnostics,
            name,
            "max_depth",
            "`max_depth` requires at least one `remote_roots` entry",
        );
    }
    validate_remote_ids(name, "remote_roots", &route.remote_roots, diagnostics);
    validate_environment_name(
        name,
        "webhook_secret_env",
        route.webhook_secret_env.as_deref(),
        "OUTLINE_WEBHOOK_SECRET",
        diagnostics,
    );
    validate_remote_ids(
        name,
        "excluded_documents",
        &route.excluded_documents,
        diagnostics,
    );
    validate_document_bindings(name, route, diagnostics);
    let roots = route.remote_roots.iter().collect::<BTreeSet<_>>();
    for excluded in &route.excluded_documents {
        if roots.contains(excluded) {
            error(
                diagnostics,
                name,
                "excluded_documents",
                format!("remote document `{excluded}` is both included and excluded"),
            );
        }
    }
    if let Some(schedule) = route.schedule.as_deref() {
        if !valid_schedule(schedule) {
            error(
                diagnostics,
                name,
                "schedule",
                "use `@hourly`, `@daily`, `@weekly`, or `every <N>[m|h|d]`",
            );
        }
    }
    validate_archive_policy(
        name,
        "missing",
        route.missing_policy,
        route.missing_archive.as_deref(),
        diagnostics,
    );
    validate_archive_policy(
        name,
        "stale_attachment",
        route.stale_attachment_policy,
        route.stale_attachment_archive.as_deref(),
        diagnostics,
    );
    for (field, limit) in [
        ("max_documents", route.max_documents),
        ("max_content_bytes", route.max_content_bytes),
        ("max_attachments", route.max_attachments),
        ("max_attachment_bytes", route.max_attachment_bytes),
        (
            "max_total_attachment_bytes",
            route.max_total_attachment_bytes,
        ),
        ("max_changes", route.max_changes),
        (
            "max_runtime_seconds",
            route
                .max_runtime_seconds
                .map(|seconds| usize::try_from(seconds).unwrap_or(usize::MAX)),
        ),
    ] {
        if limit == Some(0) {
            error(
                diagnostics,
                name,
                field,
                "work limits must be greater than zero",
            );
        }
    }
}

/// Checks the route's direction and authority against what its connector
/// supports.
fn validate_route_mode(
    descriptor: &connectors::ConnectorDescriptor,
    name: &str,
    route: &IntegrationRouteConfig,
    diagnostics: &mut Vec<RouteDiagnostic>,
) {
    let label = descriptor.label;
    let direction = connectors::direction_name(route.direction);
    let authorities = descriptor.authorities(route.direction);
    if authorities.is_empty() {
        let message = if descriptor.family == connectors::ConnectorFamily::ReferenceSource {
            format!(
                "`{}` routes are read-only reference sources: use `direction = \"pull\"`",
                descriptor.connector.as_str()
            )
        } else if descriptor.connector == IntegrationConnectorConfig::RpgEngine {
            format!(
                "rpg-engine {direction} routes are not built yet; use a `pull` route and a `push` route over different folders"
            )
        } else {
            let supported = descriptor
                .modes
                .iter()
                .map(|mode| format!("`{}`", connectors::direction_name(mode.direction)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{label} routes do not {direction}; use one of {supported}")
        };
        error(diagnostics, name, "direction", message);
    }
    let allowed = if authorities.is_empty() {
        descriptor
            .modes
            .iter()
            .any(|mode| mode.authorities.contains(&route.authority))
    } else {
        authorities.contains(&route.authority)
    };
    if allowed {
        return;
    }
    let message = if descriptor.family == connectors::ConnectorFamily::ReferenceSource {
        format!(
            "`{}` routes read a remote-authority collection: use `authority = \"remote\"`",
            descriptor.connector.as_str()
        )
    } else {
        let allowed = authorities
            .iter()
            .map(|authority| format!("`\"{}\"`", connectors::authority_name(*authority)))
            .collect::<Vec<_>>()
            .join(" or ");
        let note = match route.direction {
            IntegrationRouteDirectionConfig::Mirror => {
                ": overlapping edits stop for review instead of either side winning"
            }
            IntegrationRouteDirectionConfig::Push => "; it never overwrites pages edited remotely",
            IntegrationRouteDirectionConfig::Pull => "",
        };
        format!("a {label} {direction} route takes `authority` {allowed}{note}")
    };
    error(diagnostics, name, "authority", message);
}

/// Refuses optional route fields the route's connector does not take, so a
/// setting is never accepted and then silently ignored.
fn validate_route_fields(
    descriptor: &connectors::ConnectorDescriptor,
    name: &str,
    route: &IntegrationRouteConfig,
    diagnostics: &mut Vec<RouteDiagnostic>,
) {
    use connectors::{ConnectorFamily, RouteField};
    for field in connectors::RouteField::ALL {
        if descriptor.accepts(*field) || !field.is_set(route) {
            continue;
        }
        let field_name = field.as_str();
        let message = match (descriptor.family, field) {
            (ConnectorFamily::ReferenceSource, _) => format!(
                "`{field_name}` does not apply to `{}` reference sources, which are never written into the vault",
                descriptor.connector.as_str()
            ),
            (
                ConnectorFamily::Folder,
                RouteField::RemoteRoots | RouteField::MaxDepth | RouteField::DocumentBindings,
            ) => format!(
                "{} routes select their folder with the profile's `remote_root` and `excluded_documents`",
                descriptor.label
            ),
            _ => format!(
                "`{field_name}` does not apply to {} routes (see `vulcan integration connectors`)",
                descriptor.label
            ),
        };
        error(diagnostics, name, field_name, message);
    }
}

/// Validates a read-only reference-source route (webcal, `CalDAV`, `CardDAV`): it pulls into a
/// device-local replica, never into the vault, so only the profile, limits and schedule
/// apply.
fn validate_reference_route(
    config: &VaultConfig,
    name: &str,
    route: &IntegrationRouteConfig,
    diagnostics: &mut Vec<RouteDiagnostic>,
) {
    for (field, limit) in [
        ("max_documents", route.max_documents),
        ("max_content_bytes", route.max_content_bytes),
    ] {
        if limit == Some(0) {
            error(
                diagnostics,
                name,
                field,
                "work limits must be greater than zero",
            );
        }
    }
    for (field, seconds) in [
        ("poll_min_seconds", route.poll_min_seconds),
        ("poll_max_seconds", route.poll_max_seconds),
    ] {
        if seconds == Some(0) {
            error(
                diagnostics,
                name,
                field,
                "polling intervals must be greater than zero",
            );
        }
    }
    if route.connector == IntegrationConnectorConfig::Webcal
        && route
            .push
            .is_some_and(|push| push != vulcan_core::config::IntegrationRoutePushConfig::Off)
    {
        error(
            diagnostics,
            name,
            "push",
            "`webcal` feeds have no push channel; leave `push` unset or `\"off\"`",
        );
    }
    if let Some(reminders) = &route.reminders {
        validate_source_reminders(name, route.connector, reminders, diagnostics);
    }
    if let Some(inbox) = &route.task_inbox {
        validate_task_inbox(name, route, inbox, diagnostics);
    }
    let (poll_min, poll_max) = crate::pim::sources::route_poll_bounds_seconds(route);
    if route.poll_min_seconds.is_some() && route.poll_max_seconds.is_some() && poll_min > poll_max {
        error(
            diagnostics,
            name,
            "poll_min_seconds",
            "`poll_min_seconds` must not exceed `poll_max_seconds`",
        );
    }
    if let Some(schedule) = route.schedule.as_deref() {
        if !valid_schedule(schedule) {
            error(
                diagnostics,
                name,
                "schedule",
                "use `@hourly`, `@daily`, `@weekly`, or `every <N>[m|h|d]`",
            );
        }
    }
    if !valid_name(&route.profile) {
        error(
            diagnostics,
            name,
            "profile",
            "a profile name of ASCII letters, digits, `_`, and `-` is required",
        );
        return;
    }
    let Some(profile) = config.integrations.profiles.get(&route.profile) else {
        error(
            diagnostics,
            name,
            "profile",
            format!(
                "integration profile `{}` does not exist in `[integrations.profiles]`",
                route.profile
            ),
        );
        return;
    };
    validate_connector_profile(name, route.connector, profile, diagnostics);
}

/// Checks a `CalDAV` source's `task_inbox`: it writes notes and server
/// tasks, so it needs the one device that may (`owner_device`), and its
/// folder must be a vault-relative path.
fn validate_task_inbox(
    name: &str,
    route: &IntegrationRouteConfig,
    inbox: &vulcan_core::config::TaskInboxConfig,
    diagnostics: &mut Vec<RouteDiagnostic>,
) {
    if route.owner_device.is_none() {
        error(
            diagnostics,
            name,
            "task_inbox",
            "the task inbox creates notes and changes server tasks, so it needs `owner_device` (`vulcan device show`)",
        );
    }
    if let Some(folder) = inbox.folder.as_deref() {
        let trimmed = folder.trim().trim_matches('/');
        let unsafe_part = trimmed
            .split(['/', '\\'])
            .any(|part| part.is_empty() || part == ".." || part.starts_with('.'));
        if trimmed.is_empty() || unsafe_part || folder.starts_with('/') {
            error(
                diagnostics,
                name,
                "task_inbox.folder",
                "use a vault-relative folder without `..` or hidden parts, such as `Inbox/Tasks`",
            );
        }
    }
}

/// Checks a source's `reminders` table: rules only with `mode = "rules"`,
/// each with exactly one of `before` and `at`, and kinds the source has.
fn validate_source_reminders(
    name: &str,
    connector: IntegrationConnectorConfig,
    reminders: &vulcan_core::config::SourceRemindersConfig,
    diagnostics: &mut Vec<RouteDiagnostic>,
) {
    use vulcan_core::config::{SourceReminderKind, SourceReminderMode};
    let contacts = connector == IntegrationConnectorConfig::Carddav;
    match reminders.mode {
        SourceReminderMode::Rules if reminders.rules.is_empty() => error(
            diagnostics,
            name,
            "reminders.rules",
            "`mode = \"rules\"` needs at least one rule",
        ),
        SourceReminderMode::None | SourceReminderMode::Alarms if !reminders.rules.is_empty() => {
            error(
                diagnostics,
                name,
                "reminders.rules",
                "rules apply only with `mode = \"rules\"`",
            );
        }
        SourceReminderMode::Alarms if contacts => error(
            diagnostics,
            name,
            "reminders.mode",
            "contacts have no alarms; use `mode = \"rules\"` with `kinds = [\"birthday\"]`",
        ),
        _ => {}
    }
    for (index, rule) in reminders.rules.iter().enumerate() {
        let field = format!("reminders.rules[{index}]");
        match (rule.before.as_deref(), rule.at.as_deref()) {
            (Some(_), Some(_)) | (None, None) => error(
                diagnostics,
                name,
                &field,
                "set exactly one of `before` and `at`",
            ),
            (Some(before), None) => {
                if vulcan_core::expression::functions::parse_duration_string(before.trim())
                    .is_none_or(|duration| duration < 0)
                {
                    error(
                        diagnostics,
                        name,
                        &field,
                        format!("`before = \"{before}\"` is not a duration such as `15m` or `1h`"),
                    );
                }
            }
            (None, Some(at)) => {
                if jiff::civil::Time::strptime("%H:%M", at.trim()).is_err() {
                    error(
                        diagnostics,
                        name,
                        &field,
                        format!("`at = \"{at}\"` is not a local time `HH:MM`"),
                    );
                }
            }
        }
        let foreign = rule.kinds.iter().find(|kind| {
            (**kind == SourceReminderKind::Birthday) != contacts
                || (**kind == SourceReminderKind::Task
                    && connector != IntegrationConnectorConfig::Caldav)
        });
        if let Some(kind) = foreign {
            let noun = if contacts {
                "a contact source has only `birthday` items"
            } else {
                "`birthday` applies to contact sources and `task` to CalDAV sources"
            };
            error(
                diagnostics,
                name,
                &field,
                format!("kind `{}` does not apply here: {noun}", kind_name(*kind)),
            );
        }
    }
    if reminders
        .recipients
        .iter()
        .any(|recipient| recipient.trim().is_empty())
    {
        error(
            diagnostics,
            name,
            "reminders.recipients",
            "recipients are bot users' `hub_human` names or platform ids, not empty",
        );
    }
}

fn kind_name(kind: vulcan_core::config::SourceReminderKind) -> &'static str {
    use vulcan_core::config::SourceReminderKind;
    match kind {
        SourceReminderKind::Timed => "timed",
        SourceReminderKind::AllDay => "all_day",
        SourceReminderKind::Birthday => "birthday",
        SourceReminderKind::Task => "task",
    }
}

fn validate_connector_profile(
    route_name: &str,
    connector: IntegrationConnectorConfig,
    profile: &IntegrationProfileConfig,
    diagnostics: &mut Vec<RouteDiagnostic>,
) {
    match profile.connector {
        Some(declared) if declared == connector => {}
        Some(declared) => error(
            diagnostics,
            route_name,
            "profile.connector",
            format!(
                "the profile is for `{}`, but the route uses `{}`",
                declared.as_str(),
                connector.as_str()
            ),
        ),
        None => error(
            diagnostics,
            route_name,
            "profile.connector",
            format!(
                "the profile must declare `connector = \"{}\"`",
                connector.as_str()
            ),
        ),
    }
    match (profile.url.as_deref(), profile.url_env.as_deref()) {
        (Some(_), Some(_)) => error(
            diagnostics,
            route_name,
            "profile.url",
            "set either `url` or `url_env`, not both",
        ),
        (None, None) => error(
            diagnostics,
            route_name,
            "profile.url",
            "the profile needs `url`, or `url_env` naming a variable that holds it",
        ),
        (Some(url), None) => {
            if let Err(message) = check_endpoint_url(connector, url) {
                error(diagnostics, route_name, "profile.url", message);
            }
        }
        (None, Some(_)) => {}
    }
    for (field, value) in [
        ("url_env", profile.url_env.as_deref()),
        ("password_env", profile.password_env.as_deref()),
        ("token_env", profile.token_env.as_deref()),
    ] {
        if value.is_some_and(|value| !valid_env_name(value)) {
            error(
                diagnostics,
                route_name,
                format!("profile.{field}"),
                "environment variable names may contain only ASCII letters, digits, and `_`, and must not start with a digit",
            );
        }
    }
    if profile.password_env.is_some() && profile.token_env.is_some() {
        error(
            diagnostics,
            route_name,
            "profile.token_env",
            "use either Basic authentication (`password_env`) or a bearer token (`token_env`)",
        );
    }
    if profile.password_env.is_some() && profile.username.as_deref().is_none_or(str::is_empty) {
        error(
            diagnostics,
            route_name,
            "profile.username",
            "`password_env` needs `username`",
        );
    }
    if profile.timeout_seconds == Some(0) {
        error(
            diagnostics,
            route_name,
            "profile.timeout_seconds",
            "the timeout must be greater than zero",
        );
    }
}

/// Checks an endpoint URL's scheme and shape for `connector`. Messages never repeat the
/// URL, which may embed a secret.
pub fn check_endpoint_url(connector: IntegrationConnectorConfig, url: &str) -> Result<(), String> {
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err("the URL must be absolute, such as `https://host/path`".to_string());
    };
    let scheme = scheme.to_ascii_lowercase();
    let allowed: &[&str] = match connector {
        IntegrationConnectorConfig::Webcal => &["https", "http", "webcal", "webcals"],
        _ => &["https", "http"],
    };
    if !allowed.contains(&scheme.as_str()) {
        return Err(format!(
            "`{}` URLs must use one of: {}",
            connector.as_str(),
            allowed.join(", ")
        ));
    }
    let host = rest.split(['/', '?', '#']).next().map_or("", |authority| {
        authority.rsplit('@').next().unwrap_or(authority)
    });
    if host.is_empty() {
        return Err("the URL has no host".to_string());
    }
    Ok(())
}

fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn valid_env_name(value: &str) -> bool {
    !value.is_empty()
        && !value.as_bytes()[0].is_ascii_digit()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn validate_environment_name(
    route: &str,
    field: &str,
    variable: Option<&str>,
    example: &str,
    diagnostics: &mut Vec<RouteDiagnostic>,
) {
    let Some(variable) = variable else {
        return;
    };
    let valid = !variable.is_empty()
        && !variable.starts_with(|character: char| character.is_ascii_digit())
        && variable
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_');
    if !valid {
        error(
            diagnostics,
            route,
            field,
            format!("name an environment variable such as `{example}`, not the secret itself"),
        );
    }
}

/// The checks only a SilverBullet route needs; `false` when its profile is
/// missing and nothing else can be checked.
#[allow(clippy::too_many_lines)]
fn validate_silverbullet_route(
    config: &VaultConfig,
    name: &str,
    route: &IntegrationRouteConfig,
    diagnostics: &mut Vec<RouteDiagnostic>,
) -> bool {
    let Some(profile) = config
        .integrations
        .silverbullet
        .profiles
        .get(&route.profile)
    else {
        error(
            diagnostics,
            name,
            "profile",
            format!("SilverBullet profile `{}` does not exist", route.profile),
        );
        return false;
    };
    match profile.space_url.as_deref() {
        None | Some("") => error(
            diagnostics,
            name,
            "profile.space_url",
            "SilverBullet route profile requires `space_url`",
        ),
        Some(url) => {
            if let Err(problem) = crate::silverbullet::normalize_space_url(url) {
                error(diagnostics, name, "profile.space_url", problem.to_string());
            }
        }
    }
    if profile.token_env.as_deref().is_none_or(str::is_empty) {
        error(
            diagnostics,
            name,
            "profile.token_env",
            "SilverBullet route profile requires `token_env`",
        );
    }
    validate_environment_name(
        name,
        "profile.token_env",
        profile.token_env.as_deref(),
        "SILVERBULLET_TOKEN",
        diagnostics,
    );
    validate_space_route(
        SpaceKind::SilverBullet,
        name,
        route,
        &SpaceRouteFields {
            remote_root: profile.remote_root.as_deref(),
            query: profile.query.as_deref(),
            remote_archive: profile.remote_archive.as_deref(),
        },
        diagnostics,
    );
    true
}

/// A Git wiki route: a valid profile, then the rules every folder route
/// shares.
fn validate_gitwiki_route(
    config: &VaultConfig,
    name: &str,
    route: &IntegrationRouteConfig,
    diagnostics: &mut Vec<RouteDiagnostic>,
) -> bool {
    let Some(profile) = config.integrations.gitwiki.profiles.get(&route.profile) else {
        error(
            diagnostics,
            name,
            "profile",
            format!("Git wiki profile `{}` does not exist", route.profile),
        );
        return false;
    };
    match profile.repository.as_deref() {
        None | Some("") => error(
            diagnostics,
            name,
            "profile.repository",
            "Git wiki route profile requires `repository`",
        ),
        Some(repository) => {
            if let Err(problem) = crate::gitwiki::validate_repository(repository) {
                error(diagnostics, name, "profile.repository", problem);
            }
        }
    }
    if let Some(branch) = profile.branch.as_deref() {
        if !crate::gitwiki::valid_branch(branch) {
            error(
                diagnostics,
                name,
                "profile.branch",
                format!("`{branch}` is not a branch name Vulcan will use"),
            );
        }
    }
    validate_space_route(
        SpaceKind::GitWiki,
        name,
        route,
        &SpaceRouteFields {
            remote_root: profile.remote_root.as_deref(),
            query: profile.query.as_deref(),
            remote_archive: profile.remote_archive.as_deref(),
        },
        diagnostics,
    );
    true
}

/// An rpg-engine route: a profile with a base URL, a wiki id, and the
/// environment variable holding the integration token.
#[allow(clippy::too_many_lines)]
fn validate_rpgengine_route(
    config: &VaultConfig,
    name: &str,
    route: &IntegrationRouteConfig,
    diagnostics: &mut Vec<RouteDiagnostic>,
) -> bool {
    let Some(profile) = config.integrations.rpgengine.profiles.get(&route.profile) else {
        error(
            diagnostics,
            name,
            "profile",
            format!("rpg-engine profile `{}` does not exist", route.profile),
        );
        return false;
    };
    match profile.base_url.as_deref() {
        None | Some("") => error(
            diagnostics,
            name,
            "profile.base_url",
            "rpg-engine route profile requires `base_url`",
        ),
        Some(url) => {
            if let Err(problem) = crate::rpgengine::normalize_base_url(url) {
                error(diagnostics, name, "profile.base_url", problem);
            }
        }
    }
    match profile.wiki.as_deref() {
        None | Some("") => error(
            diagnostics,
            name,
            "profile.wiki",
            "rpg-engine route profile requires `wiki`",
        ),
        Some(wiki) if !crate::rpgengine::is_valid_id(wiki) => error(
            diagnostics,
            name,
            "profile.wiki",
            "`wiki` must be an rpg-engine id (letters, digits, `_`, `-`)",
        ),
        Some(_) => {}
    }
    if profile.token_env.as_deref().is_none_or(str::is_empty) {
        error(
            diagnostics,
            name,
            "profile.token_env",
            "rpg-engine route profile requires `token_env`",
        );
    }
    validate_environment_name(
        name,
        "profile.token_env",
        profile.token_env.as_deref(),
        "RPG_ENGINE_TOKEN",
        diagnostics,
    );
    if let Some(version) = profile.api_version.filter(|version| {
        *version != crate::rpgengine::API_VERSION && *version != crate::rpgengine::API_VERSION_2
    }) {
        error(
            diagnostics,
            name,
            "profile.api_version",
            format!("`api_version` must be 1 or 2, not {version}"),
        );
    }
    for excluded in &route.excluded_documents {
        if !crate::rpgengine::is_valid_id(excluded) {
            error(
                diagnostics,
                name,
                "excluded_documents",
                format!("`{excluded}` is not an rpg-engine page id"),
            );
        }
    }
    if route.direction == IntegrationRouteDirectionConfig::Push {
        match route.local_root.as_deref() {
            Some(path) if valid_local_root(path) => {}
            Some(_) => error(
                diagnostics,
                name,
                "local_root",
                "an rpg-engine push route needs a non-internal relative vault directory",
            ),
            None => error(
                diagnostics,
                name,
                "local_root",
                "an rpg-engine push route requires `local_root`: its notes are pushed and its folder notes become parent pages",
            ),
        }
        if route.remote_roots.len() > 1 {
            error(
                diagnostics,
                name,
                "remote_roots",
                "an rpg-engine push route takes one shelf in `remote_roots`",
            );
        }
        if route.remote_roots.is_empty() && profile.shelf.as_deref().is_none_or(str::is_empty) {
            error(
                diagnostics,
                name,
                "remote_roots",
                "an rpg-engine push route needs a shelf: `remote_roots = [\"<role or id>\"]` or the profile's `shelf`",
            );
        }
        if !route.excluded_documents.is_empty() {
            error(
                diagnostics,
                name,
                "excluded_documents",
                "`excluded_documents` names pages a pull route leaves out; a push route selects notes with `local_root` or the profile's `query`",
            );
        }
        if route.missing_archive.is_some() {
            error(
                diagnostics,
                name,
                "missing_archive",
                "a push route's `missing_policy = \"archive\"` moves pages to rpg-engine's trash; `missing_archive` applies to pulls",
            );
        }
        if let (Some(route_permissions), Some(bound)) =
            (route.permissions.as_deref(), profile.permissions.as_deref())
        {
            if route_permissions.trim() != bound.trim() {
                error(
                    diagnostics,
                    name,
                    "permissions",
                    format!(
                        "route permissions `{route_permissions}` disagree with rpg-engine profile `{}` permissions `{bound}`",
                        route.profile
                    ),
                );
            }
        }
    } else if !route.remote_roots.is_empty() {
        error(
            diagnostics,
            name,
            "remote_roots",
            "`remote_roots` names a push route's shelf; a pull route reads every page its token reads",
        );
    }
    true
}

fn validate_hedgedoc_route(
    config: &VaultConfig,
    name: &str,
    route: &IntegrationRouteConfig,
    diagnostics: &mut Vec<RouteDiagnostic>,
) -> bool {
    let Some(profile) = config.integrations.hedgedoc.profiles.get(&route.profile) else {
        error(
            diagnostics,
            name,
            "profile",
            format!("HedgeDoc profile `{}` does not exist", route.profile),
        );
        return false;
    };
    match profile.server_url.as_deref() {
        None | Some("") => error(
            diagnostics,
            name,
            "profile.server_url",
            "HedgeDoc route profile requires `server_url`",
        ),
        Some(server) => {
            if let Err(problem) = crate::hedgedoc::profile_server_url(server) {
                error(
                    diagnostics,
                    name,
                    "profile.server_url",
                    format!("invalid HedgeDoc server URL: {problem}"),
                );
            }
        }
    }
    validate_environment_name(
        name,
        "profile.cookie_env",
        profile.cookie_env.as_deref(),
        "HEDGEDOC_COOKIE",
        diagnostics,
    );
    if profile
        .property
        .as_deref()
        .is_some_and(|property| property.trim().is_empty())
    {
        error(
            diagnostics,
            name,
            "profile.property",
            "`property` must name a frontmatter property",
        );
    }
    if let Some(query) = profile.query.as_deref() {
        if let Err(message) = QueryAst::from_dsl(query) {
            error(
                diagnostics,
                name,
                "profile.query",
                format!("invalid note query: {message}"),
            );
        }
    }
    if route
        .local_root
        .as_deref()
        .is_some_and(|root| !valid_local_root(root))
    {
        error(
            diagnostics,
            name,
            "local_root",
            "`local_root` must be a non-internal relative vault directory",
        );
    }
    validate_hedgedoc_counterparts(profile, name, route, diagnostics);
    if profile.import_tags.iter().any(|tag| tag.trim().is_empty()) {
        error(
            diagnostics,
            name,
            "profile.import_tags",
            "`import_tags` must not contain blank tags",
        );
    }
    true
}

/// The rules for routes that bring in or create notes: imports need a
/// pulling route with a folder, creations a pushing route with a narrower
/// selection than the whole vault, and a HedgeDoc permission.
fn validate_hedgedoc_counterparts(
    profile: &vulcan_core::config::HedgeDocProfileConfig,
    name: &str,
    route: &IntegrationRouteConfig,
    diagnostics: &mut Vec<RouteDiagnostic>,
) {
    if profile.import_history == Some(true) {
        if !route.direction.pulls() {
            error(
                diagnostics,
                name,
                "profile.import_history",
                "`import_history` brings HedgeDoc notes into the vault, so it needs a pull or mirror route",
            );
        } else if route.local_root.is_none() {
            error(
                diagnostics,
                name,
                "local_root",
                "`import_history` needs a `local_root` to create imported notes in",
            );
        }
    }
    let attachments = profile.attachments;
    if matches!(
        attachments,
        Some(
            vulcan_core::config::HedgeDocAttachmentsConfig::Pull
                | vulcan_core::config::HedgeDocAttachmentsConfig::Both
        )
    ) && profile.links != Some(vulcan_core::config::HedgeDocLinksConfig::Translate)
    {
        error(
            diagnostics,
            name,
            "profile.attachments",
            "`attachments` turns embeds into uploads and back as links are translated, so it needs `links = \"translate\"`",
        );
    }
    if profile.create_unbound == Some(true) {
        if !route.direction.pushes() {
            error(
                diagnostics,
                name,
                "profile.create_unbound",
                "`create_unbound` creates HedgeDoc notes from vault notes, so it needs a push or mirror route",
            );
        } else if route.local_root.is_none() && profile.query.is_none() {
            error(
                diagnostics,
                name,
                "profile.create_unbound",
                "`create_unbound` publishes every note the route selects, so it needs a `local_root` or a `query` to select them",
            );
        }
    }
    if profile
        .create_permission
        .as_deref()
        .is_some_and(|permission| !hedgesync_core::session::PERMISSIONS.contains(&permission))
    {
        error(
            diagnostics,
            name,
            "profile.create_permission",
            format!(
                "`create_permission` must be a HedgeDoc permission: {}",
                hedgesync_core::session::PERMISSIONS.join(", ")
            ),
        );
    }
}

/// What a folder route's profile chooses, whichever connector it is for.
struct SpaceRouteFields<'a> {
    remote_root: Option<&'a str>,
    query: Option<&'a str>,
    remote_archive: Option<&'a str>,
}

/// The rules every folder route (SilverBullet or Git wiki) follows: safe
/// remote folders, an authority that fits the direction, a `local_root` to
/// push from, a valid query, and folder-level selection only.
#[allow(clippy::too_many_lines)]
fn validate_space_route(
    kind: SpaceKind,
    name: &str,
    route: &IntegrationRouteConfig,
    fields: &SpaceRouteFields<'_>,
    diagnostics: &mut Vec<RouteDiagnostic>,
) {
    let label = kind.label();
    let unsafe_folder = |folder: &str| {
        let folder = folder.trim_matches('/');
        !folder.is_empty()
            && (!crate::silverbullet::is_safe_space_path(folder) || kind.is_control_path(folder))
    };
    let folder_rule = match kind {
        SpaceKind::SilverBullet => "a relative space folder outside `Library/` and hidden folders",
        SpaceKind::GitWiki => "a relative repository folder outside hidden folders",
    };
    if fields.remote_root.is_some_and(unsafe_folder) {
        error(
            diagnostics,
            name,
            "profile.remote_root",
            format!("`remote_root` must be {folder_rule}"),
        );
    }
    if route.direction == IntegrationRouteDirectionConfig::Mirror
        && route.authority == IntegrationRouteAuthorityConfig::Review
        && route.missing_policy != IntegrationMissingPolicyConfig::Archive
    {
        error(
            diagnostics,
            name,
            "missing_policy",
            format!("a {label} mirror route needs `missing_policy = \"archive\"`, or a page deleted remotely would be published again from the retained note"),
        );
    }
    if route.direction.pushes() {
        if route
            .local_root
            .as_deref()
            .is_none_or(|root| !valid_local_root(root))
        {
            error(
                diagnostics,
                name,
                "local_root",
                format!("a {label} push route requires a non-internal relative `local_root`; its layout becomes the remote folder's"),
            );
        }
        if let Some(query) = fields.query {
            if let Err(message) = QueryAst::from_dsl(query) {
                error(
                    diagnostics,
                    name,
                    "profile.query",
                    format!("invalid note query: {message}"),
                );
            }
        }
    }
    if fields.remote_archive.is_some_and(unsafe_folder) {
        error(
            diagnostics,
            name,
            "profile.remote_archive",
            format!("`remote_archive` must be {folder_rule}"),
        );
    }
    for excluded in &route.excluded_documents {
        if !crate::silverbullet::is_safe_space_path(excluded.trim_matches('/')) {
            error(
                diagnostics,
                name,
                "excluded_documents",
                format!("`{excluded}` is not a relative remote path"),
            );
        }
    }
}

/// The folder engine behind a connector; `None` for Outline and HedgeDoc,
/// whose routes bind documents rather than files, and for read-only
/// reference sources.
#[must_use]
pub fn space_kind(connector: IntegrationConnectorConfig) -> Option<SpaceKind> {
    match connector {
        IntegrationConnectorConfig::Outline
        | IntegrationConnectorConfig::HedgeDoc
        | IntegrationConnectorConfig::RpgEngine
        | IntegrationConnectorConfig::Webcal
        | IntegrationConnectorConfig::Caldav
        | IntegrationConnectorConfig::Carddav => None,
        IntegrationConnectorConfig::SilverBullet => Some(SpaceKind::SilverBullet),
        IntegrationConnectorConfig::GitWiki => Some(SpaceKind::GitWiki),
    }
}

fn validate_archive_policy(
    route: &str,
    field: &str,
    policy: IntegrationMissingPolicyConfig,
    directory: Option<&Path>,
    diagnostics: &mut Vec<RouteDiagnostic>,
) {
    match (policy, directory) {
        (IntegrationMissingPolicyConfig::Archive, Some(path)) if valid_local_root(path) => {}
        (IntegrationMissingPolicyConfig::Archive, _) => error(
            diagnostics,
            route,
            format!("{field}_archive"),
            "archive policy requires a safe relative archive directory",
        ),
        (IntegrationMissingPolicyConfig::Retain, Some(_)) => error(
            diagnostics,
            route,
            format!("{field}_archive"),
            "an archive directory is only valid with archive policy",
        ),
        (IntegrationMissingPolicyConfig::Retain, None) => {}
    }
}

fn validate_document_bindings(
    route_name: &str,
    route: &IntegrationRouteConfig,
    diagnostics: &mut Vec<RouteDiagnostic>,
) {
    let mut local_paths = BTreeSet::new();
    for (remote_id, local_path) in &route.document_bindings {
        if remote_id.trim().is_empty() {
            error(
                diagnostics,
                route_name,
                "document_bindings",
                "bound remote document ids cannot be empty",
            );
        }
        let valid = route.local_root.as_deref().is_some_and(|root| {
            valid_local_root(local_path)
                && vulcan_core::paths::has_markdown_extension(local_path)
                && local_path.starts_with(root)
        });
        if !valid {
            error(
                diagnostics,
                route_name,
                "document_bindings",
                format!("binding `{remote_id}` must target a Markdown file beneath `local_root`"),
            );
        }
        let key = local_path
            .to_string_lossy()
            .nfkc()
            .flat_map(char::to_lowercase)
            .collect::<String>();
        if !local_paths.insert(key) {
            error(
                diagnostics,
                route_name,
                "document_bindings",
                "multiple remote documents target the same portable local path",
            );
        }
    }
}

fn validate_profile(
    route_name: &str,
    direction: IntegrationRouteDirectionConfig,
    profile: &OutlinePublishProfileConfig,
    diagnostics: &mut Vec<RouteDiagnostic>,
) {
    for (field, value) in [
        ("base_url", profile.base_url.as_deref()),
        ("collection_id", profile.collection_id.as_deref()),
        ("token_env", profile.token_env.as_deref()),
    ] {
        if value.is_none_or(str::is_empty) {
            error(
                diagnostics,
                route_name,
                format!("profile.{field}"),
                format!("Outline route profile requires `{field}`"),
            );
        }
    }
    if direction.pushes() {
        let selectors = usize::from(profile.query.is_some())
            + usize::from(profile.query_json.is_some())
            + usize::from(profile.selection.is_some());
        if selectors != 1 {
            error(
                diagnostics,
                route_name,
                "profile.selection",
                "push routes require exactly one of `query`, `query_json`, or `selection`",
            );
        } else if let Some(query) = profile.query.as_deref() {
            if let Err(message) = QueryAst::from_dsl(query) {
                error(
                    diagnostics,
                    route_name,
                    "profile.query",
                    format!("invalid note query: {message}"),
                );
            }
        } else if let Some(query_json) = profile.query_json.as_deref() {
            if let Err(message) = QueryAst::from_json(query_json) {
                error(
                    diagnostics,
                    route_name,
                    "profile.query_json",
                    format!("invalid note query JSON: {message}"),
                );
            }
        } else if let Some(selection) = profile.selection.as_ref() {
            if let Err(message) = validate_selection_plan(selection) {
                error(
                    diagnostics,
                    route_name,
                    "profile.selection",
                    format!("invalid selection plan: {message}"),
                );
            }
        }
    }
}

fn validate_remote_ids(
    route: &str,
    field: &str,
    values: &[String],
    diagnostics: &mut Vec<RouteDiagnostic>,
) {
    let mut seen = BTreeSet::new();
    for value in values {
        if value.trim().is_empty() {
            error(
                diagnostics,
                route,
                field,
                "remote document ids cannot be empty",
            );
        } else if !seen.insert(value) {
            error(
                diagnostics,
                route,
                field,
                format!("remote document id `{value}` is duplicated"),
            );
        }
    }
}

/// Warns about enabled routes without `owner_device` where more than one
/// device evidently runs this vault: another route or publish profile names
/// an owner, or the route has a `schedule`, which every device's timer
/// would run live. Without an owner, each device keeps its own mapping
/// state, and a second one would publish duplicates or pull twice.
fn validate_route_owner_devices(config: &VaultConfig, diagnostics: &mut Vec<RouteDiagnostic>) {
    let names_owners = config
        .integrations
        .routes
        .values()
        .any(|route| route.owner_device.is_some())
        || config
            .publish
            .outline
            .profiles
            .values()
            .any(|profile| profile.owner_device.is_some());
    for (name, route) in &config.integrations.routes {
        // Reference sources refresh a per-device replica and publish nothing,
        // so every device running them is intended.
        if !route.enabled || route.owner_device.is_some() || route.connector.is_reference_source() {
            continue;
        }
        let reason = if route.schedule.is_some() {
            "the route has a `schedule`, which every device's timer runs live"
        } else if names_owners {
            "other routes or profiles name an owner device, so this vault runs on several devices"
        } else {
            continue;
        };
        diagnostics.push(RouteDiagnostic {
            severity: RouteDiagnosticSeverity::Warning,
            route: name.clone(),
            field: "owner_device".to_string(),
            message: format!(
                "is not set, and {reason}; every device can run this route live with its own mapping state, which duplicates publications. Set `owner_device` to the device that should run it (`vulcan device show`)"
            ),
        });
    }
}

/// Every `depends_on` entry names another configured route, and the
/// dependencies form no cycle.
fn validate_route_dependencies(
    routes: &BTreeMap<String, IntegrationRouteConfig>,
    diagnostics: &mut Vec<RouteDiagnostic>,
) {
    for (name, route) in routes {
        for dependency in &route.depends_on {
            if dependency == name {
                error(
                    diagnostics,
                    name,
                    "depends_on",
                    "a route cannot depend on itself",
                );
            } else if !routes.contains_key(dependency) {
                error(
                    diagnostics,
                    name,
                    "depends_on",
                    format!("names unknown route `{dependency}`"),
                );
            }
        }
    }
    if let Err(cycle) = order_routes(routes, routes.keys().cloned()) {
        let first = cycle.first().cloned().unwrap_or_default();
        error(
            diagnostics,
            first,
            "depends_on",
            format!("dependencies form a cycle: {}", cycle.join(" -> ")),
        );
    }
}

/// Orders `names` so each route comes after the routes it depends on that
/// are also in `names`; ties keep name order. A cycle is returned as the
/// routes along it, ending where it started.
pub fn order_routes(
    routes: &BTreeMap<String, IntegrationRouteConfig>,
    names: impl IntoIterator<Item = String>,
) -> Result<Vec<String>, Vec<String>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        Visiting,
        Done,
    }
    fn visit(
        name: &str,
        routes: &BTreeMap<String, IntegrationRouteConfig>,
        selected: &BTreeSet<String>,
        marks: &mut BTreeMap<String, Mark>,
        path: &mut Vec<String>,
        ordered: &mut Vec<String>,
    ) -> Result<(), Vec<String>> {
        match marks.get(name) {
            Some(Mark::Done) => return Ok(()),
            Some(Mark::Visiting) => {
                let start = path.iter().position(|step| step == name).unwrap_or(0);
                let mut cycle = path[start..].to_vec();
                cycle.push(name.to_string());
                return Err(cycle);
            }
            None => {}
        }
        marks.insert(name.to_string(), Mark::Visiting);
        path.push(name.to_string());
        if let Some(route) = routes.get(name) {
            let mut dependencies = route.depends_on.iter().collect::<Vec<_>>();
            dependencies.sort();
            for dependency in dependencies {
                if dependency != name && routes.contains_key(dependency) {
                    visit(dependency, routes, selected, marks, path, ordered)?;
                }
            }
        }
        path.pop();
        marks.insert(name.to_string(), Mark::Done);
        if selected.contains(name) {
            ordered.push(name.to_string());
        }
        Ok(())
    }
    let selected = names.into_iter().collect::<BTreeSet<_>>();
    let mut marks = BTreeMap::new();
    let mut ordered = Vec::with_capacity(selected.len());
    for name in &selected {
        visit(
            name,
            routes,
            &selected,
            &mut marks,
            &mut Vec::new(),
            &mut ordered,
        )?;
    }
    Ok(ordered)
}

/// Why `route` may not run now: a predecessor it blocks on did not complete
/// its last live run (it failed, was interrupted, or is still running).
/// Predecessors that never ran do not block.
pub fn route_blocked_by_dependencies(
    paths: &VaultPaths,
    route: &IntegrationRouteConfig,
) -> Result<Option<String>, AppError> {
    if !route.on_dependency_failure.is_block() {
        return Ok(None);
    }
    for dependency in &route.depends_on {
        let Some(last) =
            load_route_runtime_state(paths, dependency)?.and_then(|state| state.last_run)
        else {
            continue;
        };
        if last.outcome != "completed" {
            return Ok(Some(format!(
                "route `{dependency}`, which this route depends on, did not complete its last run ({}); run it successfully first, or set `on_dependency_failure = \"continue\"`",
                last.outcome
            )));
        }
    }
    Ok(None)
}

fn validate_route_ownership(
    routes: &BTreeMap<String, IntegrationRouteConfig>,
    diagnostics: &mut Vec<RouteDiagnostic>,
) {
    // Reference sources pull into their own replica and own no local subtree or remote
    // selection, so ownership applies only to Outline routes.
    let enabled = routes
        .iter()
        .filter(|(_, route)| route.enabled && !route.connector.is_reference_source())
        .collect::<Vec<_>>();
    for (index, (left_name, left)) in enabled.iter().enumerate() {
        for (right_name, right) in enabled.iter().skip(index + 1) {
            if left.direction.pulls()
                && right.direction.pulls()
                && local_roots_overlap(left.local_root.as_deref(), right.local_root.as_deref())
            {
                error(
                    diagnostics,
                    *left_name,
                    "local_root",
                    format!("overlaps enabled route `{right_name}`; a local subtree must have one pull owner"),
                );
                error(
                    diagnostics,
                    *right_name,
                    "local_root",
                    format!("overlaps enabled route `{left_name}`; a local subtree must have one pull owner"),
                );
            }
            if left.connector == right.connector
                && left.profile == right.profile
                && left.direction.pushes()
                && right.direction.pushes()
            {
                error(
                    diagnostics,
                    *left_name,
                    "profile",
                    format!("shares push profile state with enabled route `{right_name}`"),
                );
                error(
                    diagnostics,
                    *right_name,
                    "profile",
                    format!("shares push profile state with enabled route `{left_name}`"),
                );
            }
            if left.connector == right.connector
                && left.profile == right.profile
                && left.direction.pulls()
                && right.direction.pulls()
                && remote_selections_overlap(left, right)
            {
                error(
                    diagnostics,
                    *left_name,
                    "remote_roots",
                    format!("overlaps the remote selection owned by enabled route `{right_name}`"),
                );
                error(
                    diagnostics,
                    *right_name,
                    "remote_roots",
                    format!("overlaps the remote selection owned by enabled route `{left_name}`"),
                );
            }
        }
    }
}

fn valid_local_root(path: &Path) -> bool {
    let rendered = path.to_string_lossy().replace('\\', "/");
    !rendered.is_empty()
        && !path.is_absolute()
        && path
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
        && ![".vulcan", ".obsidian", ".git"]
            .iter()
            .any(|internal| rendered == *internal || rendered.starts_with(&format!("{internal}/")))
}

fn local_roots_overlap(left: Option<&Path>, right: Option<&Path>) -> bool {
    left.zip(right)
        .is_some_and(|(left, right)| left.starts_with(right) || right.starts_with(left))
}

fn remote_selections_overlap(
    left: &IntegrationRouteConfig,
    right: &IntegrationRouteConfig,
) -> bool {
    left.remote_roots.is_empty()
        || right.remote_roots.is_empty()
        || left
            .remote_roots
            .iter()
            .any(|root| right.remote_roots.contains(root))
}

fn valid_schedule(value: &str) -> bool {
    route_schedule_interval_seconds(value).is_some()
}

#[must_use]
pub fn route_schedule_interval_seconds(value: &str) -> Option<u64> {
    let value = value.trim();
    if value == "@hourly" {
        return Some(60 * 60);
    }
    if value == "@daily" {
        return Some(24 * 60 * 60);
    }
    if value == "@weekly" {
        return Some(7 * 24 * 60 * 60);
    }
    if let Some(interval) = value.strip_prefix("every ") {
        let (digits, unit) = interval.split_at_checked(interval.len().saturating_sub(1))?;
        let number = digits.parse::<u64>().ok().filter(|number| *number > 0)?;
        let multiplier = match unit {
            "m" => 60,
            "h" => 60 * 60,
            "d" => 24 * 60 * 60,
            _ => return None,
        };
        return number.checked_mul(multiplier);
    }
    None
}

#[must_use]
pub fn route_is_due(schedule: &str, last_successful_unix_seconds: Option<u64>, now: u64) -> bool {
    let Some(interval) = route_schedule_interval_seconds(schedule) else {
        return false;
    };
    last_successful_unix_seconds.is_none_or(|last| now.saturating_sub(last) >= interval)
}

fn error(
    diagnostics: &mut Vec<RouteDiagnostic>,
    route: impl Into<String>,
    field: impl Into<String>,
    message: impl Into<String>,
) {
    diagnostics.push(RouteDiagnostic {
        severity: RouteDiagnosticSeverity::Error,
        route: route.into(),
        field: field.into(),
        message: message.into(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tempfile::tempdir;
    use vulcan_core::config::{IntegrationRouteAuthorityConfig, IntegrationRouteDirectionConfig};
    use vulcan_core::{initialize_vulcan_dir, VaultPaths};

    fn profile() -> OutlinePublishProfileConfig {
        OutlinePublishProfileConfig {
            base_url: Some("https://outline.example".into()),
            collection_id: Some("collection".into()),
            token_env: Some("OUTLINE_TOKEN".into()),
            query: Some("from notes where file.path starts_with \"Players/\"".into()),
            ..OutlinePublishProfileConfig::default()
        }
    }

    fn route(local_root: &str) -> IntegrationRouteConfig {
        IntegrationRouteConfig {
            profile: "players".into(),
            local_root: Some(PathBuf::from(local_root)),
            authority: IntegrationRouteAuthorityConfig::Review,
            ..IntegrationRouteConfig::default()
        }
    }

    #[test]
    fn routes_without_an_owner_warn_where_several_devices_run_the_vault() {
        let mut config = VaultConfig::default();
        config
            .publish
            .outline
            .profiles
            .insert("players".into(), profile());
        config
            .integrations
            .routes
            .insert("campaign".into(), route("Players/Campaign"));
        let owner_warnings = |config: &VaultConfig| {
            validate_routes(config)
                .diagnostics
                .into_iter()
                .filter(|diagnostic| diagnostic.field == "owner_device")
                .map(|diagnostic| (diagnostic.route, diagnostic.severity))
                .collect::<Vec<_>>()
        };
        // One device and no schedule: nothing to warn about.
        assert!(owner_warnings(&config).is_empty());

        // A schedule runs on every device's timer.
        config
            .integrations
            .routes
            .get_mut("campaign")
            .unwrap()
            .schedule = Some("every 15m".into());
        assert_eq!(
            owner_warnings(&config),
            vec![("campaign".to_string(), RouteDiagnosticSeverity::Warning)]
        );
        assert!(validate_routes(&config).valid, "a warning is not an error");

        // Another owner elsewhere marks the vault as multi-device.
        config
            .integrations
            .routes
            .get_mut("campaign")
            .unwrap()
            .schedule = None;
        config
            .publish
            .outline
            .profiles
            .get_mut("players")
            .unwrap()
            .owner_device = Some("vdev1_laptop".into());
        assert_eq!(owner_warnings(&config).len(), 1);

        config
            .integrations
            .routes
            .get_mut("campaign")
            .unwrap()
            .owner_device = Some("vdev1_laptop".into());
        assert!(owner_warnings(&config).is_empty());
    }

    #[test]
    fn a_scheduled_route_runs_only_on_its_owner() {
        let mut owned = route("Players");
        assert!(ensure_scheduled_route_runner("campaign", &owned, "vdev1_any").is_ok());
        owned.owner_device = Some("vdev1_server".into());
        assert!(ensure_scheduled_route_runner("campaign", &owned, "vdev1_server").is_ok());
        let message = ensure_scheduled_route_runner("campaign", &owned, "vdev1_laptop")
            .unwrap_err()
            .to_string();
        assert!(
            message.contains("`owner_device` is `vdev1_server`"),
            "{message}"
        );
    }

    #[test]
    fn webhook_secrets_are_named_by_environment_variable() {
        let mut config = VaultConfig::default();
        config
            .publish
            .outline
            .profiles
            .insert("players".into(), profile());
        let mut webhook = route("Players");
        webhook.webhook_secret_env = Some("OUTLINE_WEBHOOK_SECRET".to_string());
        config
            .integrations
            .routes
            .insert("good".into(), webhook.clone());
        webhook.webhook_secret_env = Some("whsec-abc/123".to_string());
        config.integrations.routes.insert("bad".into(), webhook);
        let flagged = validate_routes(&config)
            .diagnostics
            .into_iter()
            .filter(|diagnostic| diagnostic.field == "webhook_secret_env")
            .map(|diagnostic| diagnostic.route)
            .collect::<Vec<_>>();
        assert_eq!(flagged, ["bad"]);
    }

    #[test]
    fn route_dependencies_order_batches_and_reject_cycles() {
        let mut routes = BTreeMap::new();
        let with = |depends_on: &[&str]| IntegrationRouteConfig {
            depends_on: depends_on.iter().map(|name| (*name).to_string()).collect(),
            ..route("Players")
        };
        routes.insert("publish".to_string(), with(&["pull-logs", "pull-wiki"]));
        routes.insert("pull-logs".to_string(), with(&[]));
        routes.insert("pull-wiki".to_string(), with(&["pull-logs"]));
        routes.insert("other".to_string(), with(&[]));
        let all = routes.keys().cloned().collect::<Vec<_>>();
        assert_eq!(
            order_routes(&routes, all.clone()).unwrap(),
            vec!["other", "pull-logs", "pull-wiki", "publish"]
        );
        // A batch orders only what it selected, but still through
        // predecessors it left out.
        assert_eq!(
            order_routes(&routes, ["publish".to_string(), "pull-logs".to_string()]).unwrap(),
            vec!["pull-logs", "publish"]
        );

        routes.get_mut("pull-logs").unwrap().depends_on = vec!["publish".to_string()];
        let cycle = order_routes(&routes, all).unwrap_err();
        assert_eq!(cycle.first(), cycle.last(), "{cycle:?}");
        assert!(cycle.len() >= 3, "{cycle:?}");

        let mut config = VaultConfig::default();
        config
            .publish
            .outline
            .profiles
            .insert("players".into(), profile());
        config.integrations.routes = routes;
        config
            .integrations
            .routes
            .get_mut("other")
            .unwrap()
            .depends_on = vec!["other".to_string(), "missing".to_string()];
        let messages = validate_routes(&config)
            .diagnostics
            .into_iter()
            .filter(|diagnostic| diagnostic.field == "depends_on")
            .map(|diagnostic| diagnostic.message)
            .collect::<Vec<_>>();
        assert!(
            messages.iter().any(|message| message.contains("cycle")),
            "{messages:?}"
        );
        assert!(
            messages.iter().any(|message| message.contains("itself")),
            "{messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|message| message.contains("unknown route `missing`")),
            "{messages:?}"
        );
    }

    #[test]
    fn a_failed_predecessor_blocks_dependents_unless_they_continue() {
        let temp_dir = tempdir().unwrap();
        let paths = VaultPaths::new(temp_dir.path());
        initialize_vulcan_dir(&paths).unwrap();
        let mut dependent = IntegrationRouteConfig {
            depends_on: vec!["pull-logs".to_string()],
            ..route("Players")
        };
        // A predecessor that never ran does not block.
        assert_eq!(
            route_blocked_by_dependencies(&paths, &dependent).unwrap(),
            None
        );

        begin_route_run(&paths, "pull-logs", false)
            .unwrap()
            .finish("failed", Some("Outline refused".to_string()))
            .unwrap();
        let reason = route_blocked_by_dependencies(&paths, &dependent)
            .unwrap()
            .expect("blocked");
        assert!(reason.contains("route `pull-logs`"), "{reason}");
        assert!(reason.contains("(failed)"), "{reason}");

        dependent.on_dependency_failure =
            vulcan_core::config::IntegrationDependencyPolicyConfig::Continue;
        assert_eq!(
            route_blocked_by_dependencies(&paths, &dependent).unwrap(),
            None
        );

        dependent.on_dependency_failure =
            vulcan_core::config::IntegrationDependencyPolicyConfig::Block;
        begin_route_run(&paths, "pull-logs", false)
            .unwrap()
            .finish("completed", None)
            .unwrap();
        assert_eq!(
            route_blocked_by_dependencies(&paths, &dependent).unwrap(),
            None
        );
    }

    fn silverbullet_config() -> VaultConfig {
        let mut config = VaultConfig::default();
        config.integrations.silverbullet.profiles.insert(
            "garden".into(),
            vulcan_core::config::SilverBulletProfileConfig {
                space_url: Some("https://sb.example/notes".into()),
                token_env: Some("SB_TOKEN".into()),
                remote_root: Some("Garden".into()),
                ..Default::default()
            },
        );
        let mut route = route("Imported/Garden");
        route.connector = IntegrationConnectorConfig::SilverBullet;
        route.profile = "garden".into();
        route.direction = IntegrationRouteDirectionConfig::Pull;
        route.authority = IntegrationRouteAuthorityConfig::Remote;
        route.remote_roots.clear();
        config.integrations.routes.insert("garden".into(), route);
        config
    }

    #[test]
    fn gitwiki_routes_validate_their_repository_and_shape() {
        let mut config = VaultConfig::default();
        config.integrations.gitwiki.profiles.insert(
            "team".into(),
            vulcan_core::config::GitWikiProfileConfig {
                repository: Some("https://forge.example/team/wiki.git".into()),
                remote_root: Some("docs".into()),
                ..Default::default()
            },
        );
        let mut route = route("Wiki");
        route.connector = IntegrationConnectorConfig::GitWiki;
        route.profile = "team".into();
        route.direction = IntegrationRouteDirectionConfig::Push;
        route.authority = IntegrationRouteAuthorityConfig::Local;
        route.remote_roots.clear();
        config.integrations.routes.insert("team".into(), route);
        assert!(
            validate_routes(&config).valid,
            "{:?}",
            validate_routes(&config)
        );
        let dir = tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        initialize_vulcan_dir(&paths).unwrap();
        assert_eq!(
            super::route_status(&paths, &config, "team")
                .map(|status| status.binding_count)
                .ok(),
            Some(0)
        );

        let profile = config
            .integrations
            .gitwiki
            .profiles
            .get_mut("team")
            .unwrap();
        profile.repository = Some("https://user:secret@forge.example/wiki.git".into());
        profile.branch = Some("../main".into());
        profile.remote_root = Some(".git".into());
        let route = config.integrations.routes.get_mut("team").unwrap();
        route.authority = IntegrationRouteAuthorityConfig::Remote;
        route.max_depth = Some(2);
        assert_eq!(
            fields(&validate_routes(&config)),
            [
                "authority",
                "max_depth",
                "profile.repository",
                "profile.branch",
                "profile.remote_root",
            ]
        );
        config.integrations.gitwiki.profiles.clear();
        assert_eq!(
            fields(&validate_routes(&config)),
            ["authority", "max_depth", "profile"]
        );
    }

    #[test]
    fn rpgengine_profiles_speak_api_version_1_or_2() {
        for (version, valid) in [
            (None, true),
            (Some(1), true),
            (Some(2), true),
            (Some(3), false),
        ] {
            let mut config = VaultConfig::default();
            config.integrations.rpgengine.profiles.insert(
                "campaign".into(),
                vulcan_core::config::RpgEngineProfileConfig {
                    base_url: Some("https://rpg.example/".into()),
                    wiki: Some("w1".into()),
                    token_env: Some("RPG_ENGINE_TOKEN".into()),
                    api_version: version,
                    ..Default::default()
                },
            );
            let mut route = route("Review/Campaign");
            route.connector = IntegrationConnectorConfig::RpgEngine;
            route.profile = "campaign".into();
            route.direction = IntegrationRouteDirectionConfig::Pull;
            route.authority = IntegrationRouteAuthorityConfig::Review;
            route.remote_roots.clear();
            config.integrations.routes.insert("campaign".into(), route);
            let report = validate_routes(&config);
            assert_eq!(report.valid, valid, "api_version {version:?}: {report:?}");
        }
    }

    #[test]
    fn rpgengine_routes_pull_into_a_folder_and_push_under_a_shelf() {
        let mut config = VaultConfig::default();
        config.integrations.rpgengine.profiles.insert(
            "campaign".into(),
            vulcan_core::config::RpgEngineProfileConfig {
                base_url: Some("https://rpg.example/".into()),
                wiki: Some("w1".into()),
                token_env: Some("RPG_ENGINE_TOKEN".into()),
                ..Default::default()
            },
        );
        let mut route = route("Review/Campaign");
        route.connector = IntegrationConnectorConfig::RpgEngine;
        route.profile = "campaign".into();
        route.direction = IntegrationRouteDirectionConfig::Pull;
        route.authority = IntegrationRouteAuthorityConfig::Review;
        route.remote_roots.clear();
        config.integrations.routes.insert("campaign".into(), route);
        let report = validate_routes(&config);
        assert!(report.valid, "{report:?}");
        let dir = tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        initialize_vulcan_dir(&paths).unwrap();
        assert_eq!(
            super::route_status(&paths, &config, "campaign")
                .map(|status| status.binding_count)
                .ok(),
            Some(0)
        );

        // Push routes take `review` only, need a shelf, and refuse mirror.
        let route = config.integrations.routes.get_mut("campaign").unwrap();
        route.direction = IntegrationRouteDirectionConfig::Push;
        route.authority = IntegrationRouteAuthorityConfig::Local;
        assert_eq!(
            fields(&validate_routes(&config)),
            ["authority", "remote_roots"]
        );
        let route = config.integrations.routes.get_mut("campaign").unwrap();
        route.authority = IntegrationRouteAuthorityConfig::Review;
        route.remote_roots = vec!["people".into()];
        let report = validate_routes(&config);
        assert!(report.valid, "{report:?}");
        let route = config.integrations.routes.get_mut("campaign").unwrap();
        route.remote_roots = vec!["people".into(), "gm".into()];
        route.local_root = None;
        assert_eq!(
            fields(&validate_routes(&config)),
            ["local_root", "remote_roots"]
        );
        let route = config.integrations.routes.get_mut("campaign").unwrap();
        route.remote_roots.clear();
        route.local_root = Some("Lore".into());
        config
            .integrations
            .rpgengine
            .profiles
            .get_mut("campaign")
            .unwrap()
            .shelf = Some("people".into());
        let report = validate_routes(&config);
        assert!(report.valid, "a profile's shelf stands in: {report:?}");
        let route = config.integrations.routes.get_mut("campaign").unwrap();
        route.direction = IntegrationRouteDirectionConfig::Mirror;
        let report = validate_routes(&config);
        assert!(
            report
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("not built yet")),
            "{report:?}"
        );
        let route = config.integrations.routes.get_mut("campaign").unwrap();
        route.local_root = Some("Review/Campaign".into());
        route.remote_roots.clear();

        let route = config.integrations.routes.get_mut("campaign").unwrap();
        route.direction = IntegrationRouteDirectionConfig::Pull;
        route.authority = IntegrationRouteAuthorityConfig::Remote;
        route.local_root = None;
        route.excluded_documents = vec!["../x".into()];
        let profile = config
            .integrations
            .rpgengine
            .profiles
            .get_mut("campaign")
            .unwrap();
        profile.base_url = Some("https://user@rpg.example".into());
        profile.wiki = Some("w/1".into());
        profile.token_env = None;
        assert_eq!(
            fields(&validate_routes(&config)),
            [
                "profile.base_url",
                "profile.wiki",
                "profile.token_env",
                "excluded_documents",
                "local_root",
            ]
        );

        config.integrations.rpgengine.profiles.clear();
        assert_eq!(fields(&validate_routes(&config)), ["profile"]);
    }

    #[test]
    fn hedgedoc_routes_validate_their_server_and_need_no_local_root() {
        let mut config = VaultConfig::default();
        config.integrations.hedgedoc.profiles.insert(
            "pad".into(),
            vulcan_core::config::HedgeDocProfileConfig {
                server_url: Some("https://md.example/".into()),
                cookie_env: Some("HEDGEDOC_COOKIE".into()),
                ..Default::default()
            },
        );
        let mut route = route("Wiki");
        route.connector = IntegrationConnectorConfig::HedgeDoc;
        route.profile = "pad".into();
        route.direction = IntegrationRouteDirectionConfig::Pull;
        route.authority = IntegrationRouteAuthorityConfig::Review;
        route.remote_roots.clear();
        route.local_root = None;
        config.integrations.routes.insert("pad".into(), route);
        assert!(
            validate_routes(&config).valid,
            "{:?}",
            validate_routes(&config)
        );
        let dir = tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        initialize_vulcan_dir(&paths).unwrap();
        assert_eq!(
            super::route_status(&paths, &config, "pad")
                .map(|status| status.binding_count)
                .ok(),
            Some(0)
        );

        let profile = config
            .integrations
            .hedgedoc
            .profiles
            .get_mut("pad")
            .unwrap();
        profile.server_url = Some("ftp://md.example".into());
        profile.cookie_env = Some("not a variable".into());
        profile.property = Some(" ".into());
        profile.query = Some("from nowhere".into());
        let route = config.integrations.routes.get_mut("pad").unwrap();
        route.direction = IntegrationRouteDirectionConfig::Mirror;
        route.authority = IntegrationRouteAuthorityConfig::Local;
        route.local_root = Some(PathBuf::from(".vulcan"));
        route.max_removals = Some(3);
        assert_eq!(
            fields(&validate_routes(&config)),
            [
                "authority",
                "max_removals",
                "profile.server_url",
                "profile.cookie_env",
                "profile.property",
                "profile.query",
                "local_root",
            ]
        );

        // Imports need a pulling route with a folder to create notes in.
        let profile = config
            .integrations
            .hedgedoc
            .profiles
            .get_mut("pad")
            .unwrap();
        *profile = vulcan_core::config::HedgeDocProfileConfig {
            server_url: Some("https://md.example".into()),
            import_history: Some(true),
            import_tags: vec!["share".into(), " ".into()],
            ..Default::default()
        };
        let route = config.integrations.routes.get_mut("pad").unwrap();
        route.max_removals = None;
        route.authority = IntegrationRouteAuthorityConfig::Review;
        route.local_root = None;
        assert_eq!(
            fields(&validate_routes(&config)),
            ["local_root", "profile.import_tags"]
        );
        let route = config.integrations.routes.get_mut("pad").unwrap();
        route.direction = IntegrationRouteDirectionConfig::Push;
        route.local_root = Some(PathBuf::from("Shared"));
        assert_eq!(
            fields(&validate_routes(&config)),
            ["profile.import_history", "profile.import_tags"]
        );
        let profile = config
            .integrations
            .hedgedoc
            .profiles
            .get_mut("pad")
            .unwrap();
        profile.import_tags.pop();
        let route = config.integrations.routes.get_mut("pad").unwrap();
        route.direction = IntegrationRouteDirectionConfig::Mirror;
        assert!(validate_routes(&config).valid);
    }

    #[test]
    fn hedgedoc_creations_need_a_pushing_route_a_selection_and_a_permission() {
        let mut config = VaultConfig::default();
        config.integrations.hedgedoc.profiles.insert(
            "pad".into(),
            vulcan_core::config::HedgeDocProfileConfig {
                server_url: Some("https://md.example/".into()),
                create_unbound: Some(true),
                create_permission: Some("secret".into()),
                ..Default::default()
            },
        );
        let mut route = route("Wiki");
        route.connector = IntegrationConnectorConfig::HedgeDoc;
        route.profile = "pad".into();
        route.direction = IntegrationRouteDirectionConfig::Mirror;
        route.authority = IntegrationRouteAuthorityConfig::Review;
        route.remote_roots.clear();
        route.local_root = None;
        config.integrations.routes.insert("pad".into(), route);
        assert_eq!(
            fields(&validate_routes(&config)),
            ["profile.create_unbound", "profile.create_permission"]
        );
        let route = config.integrations.routes.get_mut("pad").unwrap();
        route.direction = IntegrationRouteDirectionConfig::Pull;
        route.local_root = Some(PathBuf::from("Shared"));
        let profile = config
            .integrations
            .hedgedoc
            .profiles
            .get_mut("pad")
            .unwrap();
        profile.create_permission = Some("limited".into());
        assert_eq!(
            fields(&validate_routes(&config)),
            ["profile.create_unbound"]
        );
        let route = config.integrations.routes.get_mut("pad").unwrap();
        route.direction = IntegrationRouteDirectionConfig::Push;
        route.authority = IntegrationRouteAuthorityConfig::Local;
        assert!(
            validate_routes(&config).valid,
            "{:?}",
            validate_routes(&config)
        );
        // Attachments travel with translated links only.
        let profile = config
            .integrations
            .hedgedoc
            .profiles
            .get_mut("pad")
            .unwrap();
        profile.attachments = Some(vulcan_core::config::HedgeDocAttachmentsConfig::Both);
        assert_eq!(fields(&validate_routes(&config)), ["profile.attachments"]);
        let profile = config
            .integrations
            .hedgedoc
            .profiles
            .get_mut("pad")
            .unwrap();
        profile.links = Some(vulcan_core::config::HedgeDocLinksConfig::Translate);
        assert!(validate_routes(&config).valid);
    }

    #[test]
    fn folder_routes_refuse_fields_their_connector_would_ignore() {
        let mut config = silverbullet_config();
        let route = config.integrations.routes.get_mut("garden").unwrap();
        route.max_attachments = Some(10);
        route.stale_attachment_policy = IntegrationMissingPolicyConfig::Archive;
        route.stale_attachment_archive = Some(PathBuf::from("Old"));
        route.shared_bindings = true;
        route
            .pull_properties
            .insert("kind".into(), serde_json::json!("page"));
        let report = validate_routes(&config);
        assert_eq!(
            fields(&report),
            [
                "stale_attachment_policy",
                "stale_attachment_archive",
                "max_attachments",
                "pull_properties",
                "shared_bindings",
            ]
        );
        assert!(report.diagnostics[0]
            .message
            .contains("does not apply to SilverBullet routes"));
    }

    #[test]
    fn outline_routes_take_every_direction_and_authority() {
        for direction in [
            IntegrationRouteDirectionConfig::Pull,
            IntegrationRouteDirectionConfig::Push,
            IntegrationRouteDirectionConfig::Mirror,
        ] {
            for authority in [
                IntegrationRouteAuthorityConfig::Local,
                IntegrationRouteAuthorityConfig::Remote,
                IntegrationRouteAuthorityConfig::Review,
            ] {
                let descriptor = connectors::descriptor(IntegrationConnectorConfig::Outline);
                let mut route = route("Worlds/Logs");
                route.direction = direction;
                route.authority = authority;
                let mut diagnostics = Vec::new();
                validate_route_mode(descriptor, "logs", &route, &mut diagnostics);
                assert!(diagnostics.is_empty(), "{direction:?} {authority:?}");
            }
        }
    }

    fn fields(report: &RouteValidationReport) -> Vec<&str> {
        report
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == RouteDiagnosticSeverity::Error)
            .map(|diagnostic| diagnostic.field.as_str())
            .collect()
    }

    #[test]
    fn silverbullet_pull_routes_validate_against_their_own_profiles() {
        let config = silverbullet_config();
        let report = validate_routes(&config);
        assert!(report.valid, "{report:?}");

        // An Outline profile of the same name is not a SilverBullet profile,
        // and an Outline route of the same profile name does not overlap.
        let mut missing = silverbullet_config();
        missing.integrations.silverbullet.profiles.clear();
        missing
            .publish
            .outline
            .profiles
            .insert("garden".into(), profile());
        assert_eq!(fields(&validate_routes(&missing)), ["profile"]);

        let mut wrong = silverbullet_config();
        let profile = wrong
            .integrations
            .silverbullet
            .profiles
            .get_mut("garden")
            .unwrap();
        profile.space_url = Some("https://user:secret@sb.example/".into());
        profile.token_env = Some("sb-token-value!".into());
        profile.remote_root = Some("Library/Std".into());
        let route = wrong.integrations.routes.get_mut("garden").unwrap();
        route.direction = IntegrationRouteDirectionConfig::Mirror;
        route.authority = IntegrationRouteAuthorityConfig::Local;
        route.remote_roots = vec!["Other".into()];
        route.excluded_documents = vec!["../escape".into()];
        assert_eq!(
            fields(&validate_routes(&wrong)),
            [
                "authority",
                "remote_roots",
                "profile.space_url",
                "profile.token_env",
                "profile.remote_root",
                "excluded_documents",
            ]
        );

        // Push routes never take remote authority and need a valid query
        // and archive folder.
        let mut push = silverbullet_config();
        let profile = push
            .integrations
            .silverbullet
            .profiles
            .get_mut("garden")
            .unwrap();
        profile.query = Some("from notes where (".into());
        profile.remote_archive = Some(".trash".into());
        let route = push.integrations.routes.get_mut("garden").unwrap();
        route.direction = IntegrationRouteDirectionConfig::Push;
        assert_eq!(
            fields(&validate_routes(&push)),
            ["authority", "profile.query", "profile.remote_archive"]
        );
        let profile = push
            .integrations
            .silverbullet
            .profiles
            .get_mut("garden")
            .unwrap();
        profile.query = None;
        profile.remote_archive = Some(String::new());
        push.integrations
            .routes
            .get_mut("garden")
            .unwrap()
            .authority = IntegrationRouteAuthorityConfig::Local;
        assert!(validate_routes(&push).valid);

        // Mirror routes review conflicts and archive what the space deletes.
        let route = push.integrations.routes.get_mut("garden").unwrap();
        route.direction = IntegrationRouteDirectionConfig::Mirror;
        route.authority = IntegrationRouteAuthorityConfig::Review;
        assert_eq!(fields(&validate_routes(&push)), ["missing_policy"]);
        let route = push.integrations.routes.get_mut("garden").unwrap();
        route.missing_policy = IntegrationMissingPolicyConfig::Archive;
        route.missing_archive = Some("Archive/Garden".into());
        assert!(validate_routes(&push).valid, "{:?}", validate_routes(&push));
    }

    #[test]
    fn validates_a_complete_outline_route() {
        let mut config = VaultConfig::default();
        config
            .publish
            .outline
            .profiles
            .insert("players".into(), profile());
        config
            .integrations
            .routes
            .insert("campaign".into(), route("Players/Campaign"));

        assert_eq!(
            validate_routes(&config),
            RouteValidationReport {
                valid: true,
                route_count: 1,
                diagnostics: Vec::new(),
            }
        );
    }

    #[test]
    fn document_bindings_accept_markdown_in_any_letter_case() {
        let mut config = VaultConfig::default();
        config
            .publish
            .outline
            .profiles
            .insert("players".into(), profile());
        let mut bound = route("Players/Campaign");
        bound
            .document_bindings
            .insert("upper".into(), PathBuf::from("Players/Campaign/Upper.MD"));
        config.integrations.routes.insert("campaign".into(), bound);
        assert!(validate_routes(&config).valid);

        let mut text = route("Players/Campaign");
        text.document_bindings
            .insert("text".into(), PathBuf::from("Players/Campaign/notes.txt"));
        config.integrations.routes.insert("campaign".into(), text);
        assert!(!validate_routes(&config).valid);
    }

    #[test]
    fn rejects_overlapping_local_remote_and_push_ownership() {
        let mut config = VaultConfig::default();
        config
            .publish
            .outline
            .profiles
            .insert("players".into(), profile());
        let mut first = route("Players");
        first.remote_roots = vec!["root".into()];
        let mut second = route("Players/Campaign");
        second.remote_roots = vec!["root".into()];
        config.integrations.routes.insert("one".into(), first);
        config.integrations.routes.insert("two".into(), second);

        let report = validate_routes(&config);
        assert!(!report.valid);
        assert_eq!(report.diagnostics.len(), 6);
    }

    /// A local subtree has one pull owner whatever the connectors: a second
    /// SilverBullet route or a Git wiki route pulling into it is refused,
    /// while an Outline route publishing the pulled subtree is a chain.
    #[test]
    fn pull_ownership_spans_connectors() {
        let pull_owners = |config: &VaultConfig| {
            validate_routes(config)
                .diagnostics
                .into_iter()
                .filter(|diagnostic| diagnostic.field == "local_root")
                .map(|diagnostic| diagnostic.route)
                .collect::<BTreeSet<_>>()
        };
        let mut config = silverbullet_config();
        let mut nested = config.integrations.routes["garden"].clone();
        nested.local_root = Some(PathBuf::from("Imported/Garden/Roses"));
        config.integrations.routes.insert("roses".into(), nested);
        assert_eq!(
            pull_owners(&config),
            BTreeSet::from(["garden".to_string(), "roses".to_string()])
        );

        let mut config = silverbullet_config();
        config.integrations.gitwiki.profiles.insert(
            "team".into(),
            vulcan_core::config::GitWikiProfileConfig {
                repository: Some("https://forge.example/team/wiki.git".into()),
                ..Default::default()
            },
        );
        let mut wiki = config.integrations.routes["garden"].clone();
        wiki.connector = IntegrationConnectorConfig::GitWiki;
        wiki.profile = "team".into();
        wiki.local_root = Some(PathBuf::from("Imported"));
        config.integrations.routes.insert("wiki".into(), wiki);
        assert_eq!(
            pull_owners(&config),
            BTreeSet::from(["garden".to_string(), "wiki".to_string()])
        );

        let mut config = silverbullet_config();
        config
            .publish
            .outline
            .profiles
            .insert("players".into(), profile());
        let mut publish = route("Imported/Garden");
        publish.direction = IntegrationRouteDirectionConfig::Push;
        publish.depends_on = vec!["garden".into()];
        config.integrations.routes.insert("publish".into(), publish);
        assert!(
            pull_owners(&config).is_empty(),
            "{:?}",
            validate_routes(&config)
        );
    }

    #[test]
    fn pull_only_route_does_not_require_a_publish_selector() {
        let mut config = VaultConfig::default();
        let mut profile = profile();
        profile.query = None;
        config
            .publish
            .outline
            .profiles
            .insert("players".into(), profile);
        let mut route = route("Players");
        route.direction = IntegrationRouteDirectionConfig::Pull;
        config.integrations.routes.insert("pull".into(), route);

        assert!(validate_routes(&config).valid);
    }

    #[test]
    fn rejects_invalid_publish_selectors_before_route_execution() {
        let mut config = VaultConfig::default();
        let mut invalid_query = profile();
        invalid_query.query = Some("from \"Players\"".into());
        config
            .publish
            .outline
            .profiles
            .insert("players".into(), invalid_query);
        config
            .integrations
            .routes
            .insert("campaign".into(), route("Players/Campaign"));

        let report = validate_routes(&config);
        assert!(!report.valid);
        assert!(report.diagnostics.iter().any(|diagnostic| {
            diagnostic.field == "profile.query" && diagnostic.message.contains("unknown source")
        }));

        let profile = config.publish.outline.profiles.get_mut("players").unwrap();
        profile.query = None;
        profile.query_json = Some(r#"{"source":"not-notes"}"#.into());

        let report = validate_routes(&config);
        assert!(!report.valid);
        assert!(report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.field == "profile.query_json"));
    }

    #[test]
    fn schedule_validation_accepts_supported_forms() {
        for value in ["@hourly", "@daily", "@weekly", "every 15m"] {
            assert!(valid_schedule(value), "{value}");
        }
        for value in [
            "hourly",
            "every 0m",
            "every ten minutes",
            "* * *",
            "0 3 * * *",
        ] {
            assert!(!valid_schedule(value), "{value}");
        }
        assert!(route_is_due("every 15m", None, 1_000));
        assert!(!route_is_due("every 15m", Some(500), 1_000));
        assert!(route_is_due("every 15m", Some(100), 1_000));
    }

    #[test]
    fn route_owner_gate_allows_only_the_owning_device() {
        let device = |id: &str| Some((id.to_string(), false));
        assert!(check_owner("route `players`", "abc", device("ABC")).is_ok());
        let other = check_owner("route `players`", "abc", device("def")).unwrap_err();
        assert!(other
            .to_string()
            .contains("owned by abc; this device is def"));
        assert!(check_owner("route `players`", "abc", None).is_err());
        let runner = |name: &str| Some((name.to_string(), true));
        assert!(check_owner("Outline profile `players`", "ci", runner("ci")).is_ok());
        let wrong_runner = check_owner("Outline profile `players`", "ci", runner("laptop"))
            .unwrap_err()
            .to_string();
        assert!(
            wrong_runner.contains("runner laptop (`VULCAN_RUNNER`)"),
            "{wrong_runner}"
        );
        let device_without_runner = check_owner("Outline profile `players`", "ci", device("def"))
            .unwrap_err()
            .to_string();
        assert!(
            device_without_runner.contains("set `VULCAN_RUNNER`"),
            "{device_without_runner}"
        );
        assert!(ensure_route_owner("players", &IntegrationRouteConfig::default()).is_ok());
        assert!(route_applies_on_this_device(
            &IntegrationRouteConfig::default()
        ));
        assert!(!route_applies_on_this_device(&IntegrationRouteConfig {
            owner_device: Some("not-a-real-device-id".to_string()),
            ..IntegrationRouteConfig::default()
        }));
    }

    #[test]
    fn route_runtime_state_checkpoints_completion_and_prevents_concurrent_runs() {
        let temp = tempdir().unwrap();
        let paths = VaultPaths::new(temp.path());
        initialize_vulcan_dir(&paths).unwrap();

        let run = begin_route_run(&paths, "players", false).unwrap();
        let running = load_route_runtime_state(&paths, "players")
            .unwrap()
            .unwrap();
        assert_eq!(running.last_run.as_ref().unwrap().outcome, "running");
        assert!(begin_route_run(&paths, "players", false).is_err());
        run.finish("completed", None).unwrap();

        let completed = load_route_runtime_state(&paths, "players")
            .unwrap()
            .unwrap();
        assert_eq!(completed.last_run.as_ref().unwrap().outcome, "completed");
        assert!(completed.last_successful_unix_seconds.is_some());
        assert_eq!(completed.history.len(), 1);
    }

    fn webcal_profile() -> IntegrationProfileConfig {
        IntegrationProfileConfig {
            connector: Some(IntegrationConnectorConfig::Webcal),
            url: Some("webcal://feeds.example.invalid/team.ics".into()),
            ..IntegrationProfileConfig::default()
        }
    }

    fn reference_route(connector: IntegrationConnectorConfig) -> IntegrationRouteConfig {
        IntegrationRouteConfig {
            connector,
            profile: "team".into(),
            direction: IntegrationRouteDirectionConfig::Pull,
            authority: IntegrationRouteAuthorityConfig::Remote,
            schedule: Some("every 1h".into()),
            ..IntegrationRouteConfig::default()
        }
    }

    fn all_fields(report: &RouteValidationReport) -> Vec<&str> {
        report
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.field.as_str())
            .collect()
    }

    #[test]
    fn validates_a_reference_source_route() {
        let mut config = VaultConfig::default();
        config
            .integrations
            .profiles
            .insert("team".into(), webcal_profile());
        config.integrations.routes.insert(
            "team".into(),
            reference_route(IntegrationConnectorConfig::Webcal),
        );
        let report = validate_routes(&config);
        assert!(report.valid, "{:?}", report.diagnostics);
        assert!(report.diagnostics.is_empty());
    }

    #[test]
    fn polling_and_push_settings_of_a_source_are_checked() {
        use vulcan_core::config::IntegrationRoutePushConfig;
        let mut config = VaultConfig::default();
        config
            .integrations
            .profiles
            .insert("team".into(), webcal_profile());
        let mut route = reference_route(IntegrationConnectorConfig::Webcal);
        route.poll_min_seconds = Some(0);
        route.poll_max_seconds = Some(0);
        route.push = Some(IntegrationRoutePushConfig::Auto);
        config.integrations.routes.insert("team".into(), route);
        let report = validate_routes(&config);
        assert!(!report.valid);
        assert_eq!(
            all_fields(&report),
            ["poll_min_seconds", "poll_max_seconds", "push"]
        );

        let mut route = reference_route(IntegrationConnectorConfig::Webcal);
        route.poll_min_seconds = Some(600);
        route.poll_max_seconds = Some(60);
        route.max_age_seconds = Some(0);
        route.push = Some(IntegrationRoutePushConfig::Off);
        config.integrations.routes.insert("team".into(), route);
        let report = validate_routes(&config);
        assert_eq!(all_fields(&report), ["poll_min_seconds"]);
    }

    #[test]
    fn reminder_settings_of_a_source_are_checked() {
        use vulcan_core::config::{
            SourceReminderKind, SourceReminderMode, SourceReminderRuleConfig, SourceRemindersConfig,
        };
        let mut config = VaultConfig::default();
        config
            .integrations
            .profiles
            .insert("team".into(), webcal_profile());
        let rule = |before: Option<&str>, at: Option<&str>, kinds: Vec<SourceReminderKind>| {
            SourceReminderRuleConfig {
                before: before.map(str::to_string),
                at: at.map(str::to_string),
                kinds,
            }
        };
        let mut route = reference_route(IntegrationConnectorConfig::Webcal);
        route.reminders = Some(SourceRemindersConfig {
            mode: SourceReminderMode::Rules,
            rules: vec![
                rule(Some("15m"), None, vec![SourceReminderKind::Timed]),
                rule(Some("15m"), Some("08:00"), Vec::new()),
                rule(Some("soon"), None, Vec::new()),
                rule(None, Some("8 am"), Vec::new()),
                rule(None, Some("08:00"), vec![SourceReminderKind::Birthday]),
                rule(None, Some("08:00"), vec![SourceReminderKind::Task]),
            ],
            recipients: vec![" ".into()],
        });
        config.integrations.routes.insert("team".into(), route);
        let report = validate_routes(&config);
        assert!(!report.valid);
        assert_eq!(
            all_fields(&report),
            [
                "reminders.rules[1]",
                "reminders.rules[2]",
                "reminders.rules[3]",
                "reminders.rules[4]",
                "reminders.rules[5]",
                "reminders.recipients"
            ]
        );

        let mut route = reference_route(IntegrationConnectorConfig::Webcal);
        route.reminders = Some(SourceRemindersConfig {
            mode: SourceReminderMode::Rules,
            ..SourceRemindersConfig::default()
        });
        config.integrations.routes.insert("team".into(), route);
        assert_eq!(all_fields(&validate_routes(&config)), ["reminders.rules"]);

        let mut route = reference_route(IntegrationConnectorConfig::Webcal);
        route.reminders = Some(SourceRemindersConfig {
            mode: SourceReminderMode::Alarms,
            recipients: vec!["eric".into()],
            ..SourceRemindersConfig::default()
        });
        config.integrations.routes.insert("team".into(), route);
        let report = validate_routes(&config);
        assert!(report.valid, "{:?}", report.diagnostics);
    }

    #[test]
    fn reference_routes_are_read_only_and_never_materialize() {
        let mut config = VaultConfig::default();
        config
            .integrations
            .profiles
            .insert("team".into(), webcal_profile());
        let mut route = reference_route(IntegrationConnectorConfig::Webcal);
        route.direction = IntegrationRouteDirectionConfig::Mirror;
        route.authority = IntegrationRouteAuthorityConfig::Review;
        route.local_root = Some(PathBuf::from("Calendar"));
        route.max_attachments = Some(3);
        config.integrations.routes.insert("team".into(), route);
        let report = validate_routes(&config);
        assert!(!report.valid);
        assert_eq!(
            all_fields(&report),
            ["direction", "authority", "local_root", "max_attachments"]
        );
    }

    #[test]
    fn task_inboxes_need_an_owner_a_safe_folder_and_caldav() {
        use vulcan_core::config::{TaskInboxAfterConfig, TaskInboxConfig};
        let mut config = VaultConfig::default();
        config.integrations.profiles.insert(
            "team".into(),
            IntegrationProfileConfig {
                connector: Some(IntegrationConnectorConfig::Caldav),
                url: Some("https://dav.example.invalid/tasks/".into()),
                ..IntegrationProfileConfig::default()
            },
        );
        let inbox = |folder: Option<&str>| TaskInboxConfig {
            folder: folder.map(str::to_string),
            after: TaskInboxAfterConfig::Delete,
        };
        let mut route = reference_route(IntegrationConnectorConfig::Caldav);
        route.task_inbox = Some(inbox(Some("../Outside")));
        config.integrations.routes.insert("shopping".into(), route);
        assert_eq!(
            all_fields(&validate_routes(&config)),
            ["task_inbox", "task_inbox.folder"]
        );

        let mut route = reference_route(IntegrationConnectorConfig::Caldav);
        route.owner_device = Some("vdev1_hub".into());
        route.task_inbox = Some(inbox(Some("Inbox/Tasks")));
        config.integrations.routes.insert("shopping".into(), route);
        let report = validate_routes(&config);
        assert!(report.valid, "{:?}", report.diagnostics);

        // Only CalDAV task lists have tasks to take in.
        config
            .integrations
            .profiles
            .insert("team".into(), webcal_profile());
        let mut route = reference_route(IntegrationConnectorConfig::Webcal);
        route.owner_device = Some("vdev1_hub".into());
        route.task_inbox = Some(inbox(None));
        config.integrations.routes.insert("shopping".into(), route);
        assert_eq!(all_fields(&validate_routes(&config)), ["task_inbox"]);
    }

    #[test]
    fn reference_profiles_must_match_and_name_credentials_only() {
        let mut config = VaultConfig::default();
        config.integrations.profiles.insert(
            "team".into(),
            IntegrationProfileConfig {
                connector: Some(IntegrationConnectorConfig::Carddav),
                url: Some("ftp://dav.example.invalid/".into()),
                url_env: Some("9BAD".into()),
                password_env: Some("DAV_PASSWORD".into()),
                token_env: Some("DAV_TOKEN".into()),
                ..IntegrationProfileConfig::default()
            },
        );
        config.integrations.routes.insert(
            "team".into(),
            reference_route(IntegrationConnectorConfig::Caldav),
        );
        let report = validate_routes(&config);
        assert_eq!(
            all_fields(&report),
            [
                "profile.connector",
                "profile.url",
                "profile.url_env",
                "profile.token_env",
                "profile.username",
            ]
        );

        config.integrations.profiles.clear();
        let report = validate_routes(&config);
        assert_eq!(all_fields(&report), ["profile"]);
    }

    #[test]
    fn endpoint_urls_are_checked_without_echoing_them() {
        let secret = "https://feeds.example.invalid/private-token-123.ics";
        assert!(check_endpoint_url(IntegrationConnectorConfig::Webcal, secret).is_ok());
        assert!(check_endpoint_url(
            IntegrationConnectorConfig::Webcal,
            "webcals://feeds.example.invalid/a.ics"
        )
        .is_ok());
        let error = check_endpoint_url(
            IntegrationConnectorConfig::Caldav,
            "webcal://host/private-token-123",
        )
        .unwrap_err();
        assert!(!error.contains("private-token-123"));
        assert!(check_endpoint_url(IntegrationConnectorConfig::Caldav, "https:///x").is_err());
        assert!(check_endpoint_url(IntegrationConnectorConfig::Caldav, "relative/path").is_err());
    }

    #[test]
    fn reference_routes_do_not_claim_outline_ownership() {
        let mut config = VaultConfig::default();
        config
            .publish
            .outline
            .profiles
            .insert("team".into(), profile());
        config
            .integrations
            .profiles
            .insert("team".into(), webcal_profile());
        config
            .integrations
            .routes
            .insert("wiki".into(), route("Players/Campaign"));
        config.integrations.routes.get_mut("wiki").unwrap().profile = "team".into();
        config.integrations.routes.insert(
            "feed".into(),
            reference_route(IntegrationConnectorConfig::Webcal),
        );
        let report = validate_routes(&config);
        assert!(report.valid, "{:?}", report.diagnostics);
    }
}
