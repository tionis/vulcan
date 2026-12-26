//! Registry-aware finite synchronization orchestration.

use crate::registry::{RegistryError, WikiId, WikiRegistration, WikiRegistry};
use crate::supervisor::{
    ClaimedSyncJob, IdempotentEnqueueAggregateSyncReport, SupervisedSyncJob, SupervisorError,
    SyncSupervisor,
};
use serde::Serialize;
use std::error::Error;
use std::fmt::{Display, Formatter};
use vulcan_app::background_policy::{BackgroundConditions, BackgroundPolicy, DeferReason};
use vulcan_app::sync::{
    sync_git_vault_with_profile_and_observer_and_engine_policy, GitPlatformProfile,
    GitSyncObserverError, GitSyncOptions, GitSyncOutcome, GitSyncPhase, GitSyncProgress,
    SyncContentProfile, VaultSyncReport,
};
use vulcan_app::sync_conflicts::list_sync_conflicts;
use vulcan_app::sync_state::{same_work_tree, SyncStateStore};
use vulcan_core::{
    resolve_device_permission_profile, resolve_permission_profile, PermissionGuard,
    ProfilePermissionGuard, VaultPaths,
};
use vulcan_sync::{
    GitBranchSync, GitBranchSyncAction, GitCliEngine, GitSyncObserver, SyncError,
    SyncErrorCategory, SyncJobState, SyncState, SyncStatus,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DaemonSyncExecution {
    pub job: SupervisedSyncJob,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<VaultSyncReport>,
}

/// Renders one completed daemon sync execution as a single verbose log line.
/// Contains only wiki identity, triggers, and outcome — never repository
/// credentials or notification endpoint URLs.
#[must_use]
pub fn format_sync_execution(execution: &DaemonSyncExecution) -> String {
    let wiki = execution
        .job
        .job
        .wiki_id
        .as_deref()
        .unwrap_or("<unregistered>");
    let triggers = execution
        .job
        .triggers
        .iter()
        .map(|trigger| format!("{trigger:?}"))
        .collect::<Vec<_>>()
        .join(",");
    match execution.report.as_ref() {
        Some(report) => format!(
            "sync job: wiki `{wiki}` [{triggers}] -> {:?} ({:?}){}{}",
            execution.job.job.state,
            report.sync.outcome,
            format_watch_summary(&execution.job),
            format_branch_summary(report.sync.branch.as_ref()),
        ),
        None => format!(
            "sync job: wiki `{wiki}` [{triggers}] -> {:?}{}",
            execution.job.job.state,
            format_watch_summary(&execution.job),
        ),
    }
}

/// Renders a secret-minimal failed-job diagnostic for quiet daemon logs.
/// Branch-lane failures already have their own more specific diagnostic.
#[must_use]
pub fn format_sync_failure_diagnostic(execution: &DaemonSyncExecution) -> Option<String> {
    if execution.job.job.state != SyncJobState::Failed
        || execution
            .report
            .as_ref()
            .and_then(|report| report.sync.branch.as_ref())
            .and_then(|branch| {
                format_branch_diagnostic(execution.job.job.wiki_id.as_deref(), branch)
            })
            .is_some()
    {
        return None;
    }
    let wiki = execution
        .job
        .job
        .wiki_id
        .as_deref()
        .unwrap_or("<unregistered>");
    let error = execution.job.job.error.as_ref();
    let category = error.map_or_else(
        || "unknown".to_string(),
        |error| format!("{:?}", error.category).to_ascii_lowercase(),
    );
    let retryable = error.is_some_and(|error| error.retryable);
    Some(format!(
        "sync job (wiki `{wiki}`) failed: category={category} retryable={retryable}; inspect retained synchronization status for details"
    ))
}

/// Renders the branch lane of a completed execution, if the report carries
/// one. Empty when the branch lane did not run.
fn format_branch_summary(branch: Option<&GitBranchSync>) -> String {
    let Some(lane) = branch else {
        return String::new();
    };
    let name = lane
        .branch
        .as_str()
        .strip_prefix("refs/heads/")
        .unwrap_or(lane.branch.as_str());
    if lane.pushed {
        format!(" branch `{name}`: {:?}, pushed", lane.action)
    } else {
        format!(" branch `{name}`: {:?}", lane.action)
    }
}

/// Renders a branch lane failure for unconditional logging: a failed pull
/// strategy or a failed push. Returns None when the lane needs no attention.
/// Same redaction posture as other daemon diagnostics: endpoint identity only
/// (the branch lane never handles subscribe URLs), remote names included.
#[must_use]
pub fn format_branch_diagnostic(wiki_id: Option<&str>, branch: &GitBranchSync) -> Option<String> {
    let wiki = wiki_id.unwrap_or("<unregistered>");
    let name = branch
        .branch
        .as_str()
        .strip_prefix("refs/heads/")
        .unwrap_or(branch.branch.as_str());
    if branch.action == GitBranchSyncAction::Failed {
        return Some(format!(
            "branch `{name}` (wiki `{wiki}`) failed: {}",
            branch.detail.as_deref().unwrap_or("unknown reason"),
        ));
    }
    let mut problems: Vec<String> = branch
        .push_detail
        .as_deref()
        .map(|detail| format!("branch `{name}` (wiki `{wiki}`) push failed: {detail}"))
        .into_iter()
        .collect();
    problems.extend(
        branch
            .mirrors
            .iter()
            .filter(|mirror| !mirror.outcome.is_current())
            .map(|mirror| {
                format!(
                    "branch `{name}` (wiki `{wiki}`) mirror `{}` {:?}: {}",
                    mirror.remote,
                    mirror.outcome,
                    mirror.detail.as_deref().unwrap_or("no detail")
                )
            }),
    );
    (!problems.is_empty()).then(|| problems.join("; "))
}

/// Renders the watcher trigger metadata of a supervised job, so a repeating
/// trigger explains itself: churning paths versus rescan/error conditions.
fn format_watch_summary(job: &SupervisedSyncJob) -> String {
    let Some(watch) = job.watch.as_ref() else {
        return String::new();
    };
    let mut summary = format!(
        " watch events={} untagged={} paths={} rescan={} errors={}",
        watch.event_count,
        watch.untagged_events,
        watch.paths.len(),
        watch.safety_rescan,
        watch.watcher_errors.len(),
    );
    if let Some(first) = watch.watcher_errors.first() {
        use std::fmt::Write;
        let truncated: String = first.chars().take(200).collect();
        write!(summary, " first_error={truncated:?}").expect("write to a String");
    }
    summary
}

/// Claims and executes one queued daemon job through the same cancellable
/// application transaction used by direct CLI synchronization.
pub fn execute_next_sync_job(
    supervisor: &SyncSupervisor,
    registry: &WikiRegistry,
    options: &GitSyncOptions,
) -> Result<Option<DaemonSyncExecution>, SupervisorError> {
    let state_store = SyncStateStore::user_default()
        .map_err(|error| SupervisorError::InvalidState(error.to_string()))?;
    execute_next_sync_job_with_state_store(supervisor, registry, options, &state_store)
}

pub fn execute_next_sync_job_with_state_store(
    supervisor: &SyncSupervisor,
    registry: &WikiRegistry,
    options: &GitSyncOptions,
    state_store: &SyncStateStore,
) -> Result<Option<DaemonSyncExecution>, SupervisorError> {
    execute_next_sync_job_with_state_store_and_engine(
        supervisor,
        registry,
        options,
        state_store,
        &GitCliEngine::default(),
    )
}

pub fn execute_next_sync_job_with_state_store_and_engine(
    supervisor: &SyncSupervisor,
    registry: &WikiRegistry,
    options: &GitSyncOptions,
    state_store: &SyncStateStore,
    engine: &GitCliEngine,
) -> Result<Option<DaemonSyncExecution>, SupervisorError> {
    execute_next_sync_job_with_probe(
        supervisor,
        registry,
        options,
        state_store,
        engine,
        vulcan_app::background_policy::probe_conditions,
    )
}

fn execute_next_sync_job_with_probe(
    supervisor: &SyncSupervisor,
    registry: &WikiRegistry,
    options: &GitSyncOptions,
    state_store: &SyncStateStore,
    engine: &GitCliEngine,
    probe: fn() -> BackgroundConditions,
) -> Result<Option<DaemonSyncExecution>, SupervisorError> {
    let Some(claimed) = supervisor.claim_next()? else {
        return Ok(None);
    };
    Ok(Some(execute_claimed_job(
        supervisor,
        registry,
        options,
        state_store,
        engine,
        &claimed,
        probe,
    )?))
}

/// Why an automatic job does not run now, if it does not: the registration
/// is paused, or this device's background policy defers it. A held-back job
/// completes as paused; the next poll or change tries again, and nothing is
/// lost, since a later cycle captures the whole working tree.
/// Starts the status detail of every job held back by a pause or the
/// background policy; such a job needs nobody, so it raises no alert.
pub(crate) const HELD_BACK_DETAIL: &str = "automatic sync";

fn held_back(
    registry: &WikiRegistry,
    registration: &WikiRegistration,
    triggers: &[vulcan_sync::SyncJobTrigger],
    probe: fn() -> BackgroundConditions,
) -> Option<String> {
    if registration.sync_paused && !triggers.contains(&vulcan_sync::SyncJobTrigger::Manual) {
        return Some(format!("{HELD_BACK_DETAIL} is paused"));
    }
    let policy = registry
        .load()
        .map_or_default(|config| config.automatic_sync);
    automatic_sync_deferral(&policy, triggers, probe).map(|reason| {
        format!(
            "{HELD_BACK_DETAIL} deferred by this device's background policy: {}",
            reason.describe()
        )
    })
}

/// Why the device's background policy holds back this job, if it does.
/// Only the daemon's own triggers are held back: a job that any manual,
/// recovery, or shutdown request joined runs regardless. Conditions are
/// probed only when the policy can defer.
fn automatic_sync_deferral(
    policy: &BackgroundPolicy,
    triggers: &[vulcan_sync::SyncJobTrigger],
    probe: impl FnOnce() -> BackgroundConditions,
) -> Option<DeferReason> {
    use vulcan_sync::SyncJobTrigger as Trigger;
    let requested = triggers.iter().any(|trigger| {
        matches!(
            trigger,
            Trigger::Manual | Trigger::Recovery | Trigger::Shutdown
        )
    });
    if policy.is_unconstrained() || requested {
        return None;
    }
    vulcan_app::background_policy::evaluate(policy, &probe())
}

fn execute_claimed_job(
    supervisor: &SyncSupervisor,
    registry: &WikiRegistry,
    options: &GitSyncOptions,
    state_store: &SyncStateStore,
    engine: &GitCliEngine,
    claimed: &ClaimedSyncJob,
    probe: fn() -> BackgroundConditions,
) -> Result<DaemonSyncExecution, SupervisorError> {
    let id = claimed.job.job.id.clone();
    let registration = match resolve_claimed_registration(registry, claimed) {
        Ok(registration) => registration,
        Err(error) => return complete_execution_error(supervisor, &id, error),
    };
    if let Some(detail) = held_back(registry, &registration, &claimed.job.triggers, probe) {
        let status = SyncStatus {
            pause: None,
            state: SyncState::Paused,
            backend: claimed.job.job.backend.clone(),
            vault: claimed.job.job.vault.clone(),
            local_revision: None,
            remote_revision: None,
            accepted_revision: None,
            unresolved_conflicts: 0,
            detail: Some(detail),
        };
        let job = supervisor.complete(&id, SyncJobState::Paused, Some(status), None)?;
        return Ok(DaemonSyncExecution { job, report: None });
    }
    let paths = VaultPaths::new(&registration.path);
    if let Err(error) = check_registration_permission(&paths, &registration) {
        return complete_execution_error(supervisor, &id, error);
    }
    let options = match options_for_registration(options, &registration) {
        Ok(options) => options,
        Err(error) => return complete_execution_error(supervisor, &id, error),
    };
    let engine = vulcan_app::sync_transport::apply_transport_with_state(
        engine
            .clone()
            .with_command_timeout(options.command_timeout)
            .with_cancellation(claimed.cancellation.clone())
            .with_fresh_metrics(),
        &paths,
        state_store,
    );
    let mut observer = SupervisorProgressObserver {
        supervisor,
        job_id: &id,
        vault: &registration.path,
    };
    let unattended = !claimed
        .job
        .triggers
        .contains(&vulcan_sync::SyncJobTrigger::Manual);
    match sync_git_vault_with_profile_and_observer_and_engine_policy(
        &engine,
        &paths,
        &options,
        state_store,
        &claimed.cancellation,
        &mut observer,
        app_profile(registration.profile),
        unattended,
    ) {
        Ok(report) => {
            let error = if report.sync.outcome == GitSyncOutcome::Paused {
                None
            } else {
                report.sync.branch.as_ref().and_then(branch_lane_error)
            };
            let status = job_status_from_report(&report, error.as_ref());
            let state = match report.sync.outcome {
                GitSyncOutcome::Paused => SyncJobState::Paused,
                _ if error.is_some() => SyncJobState::Failed,
                _ => SyncJobState::Succeeded,
            };
            let job = supervisor.complete(&id, state, Some(status), error)?;
            Ok(DaemonSyncExecution {
                job,
                report: Some(report),
            })
        }
        Err(error) => complete_execution_error(
            supervisor,
            &id,
            daemon_sync_error(&error, claimed.cancellation.is_cancelled()),
        ),
    }
}

fn daemon_sync_error(error: &vulcan_app::AppError, cancelled: bool) -> SyncError {
    if cancelled {
        SyncError::new(SyncErrorCategory::Cancelled, error.to_string(), false)
    } else {
        error
            .sync_error()
            .cloned()
            .unwrap_or_else(|| SyncError::new(SyncErrorCategory::Unknown, error.to_string(), true))
    }
}

fn resolve_claimed_registration(
    registry: &WikiRegistry,
    claimed: &ClaimedSyncJob,
) -> Result<WikiRegistration, SyncError> {
    let wiki_id = claimed.job.job.wiki_id.as_deref().unwrap_or_default();
    let registration = registry
        .load()
        .map_err(|error| SyncError::new(SyncErrorCategory::Configuration, error.to_string(), true))?
        .vaults
        .into_iter()
        .find(|wiki| wiki.id.as_str() == wiki_id)
        .ok_or_else(|| {
            SyncError::new(
                SyncErrorCategory::Configuration,
                format!("registered wiki `{wiki_id}` is no longer available"),
                false,
            )
        })?;
    if !same_work_tree(&claimed.job.job.vault, &registration.path) {
        return Err(SyncError::new(
            SyncErrorCategory::Configuration,
            "registered wiki path changed after the job was queued",
            false,
        ));
    }
    if registration
        .sync_backend
        .as_deref()
        .is_some_and(|backend| backend != "git")
    {
        return Err(SyncError::new(
            SyncErrorCategory::Unsupported,
            format!(
                "wiki `{wiki_id}` uses unsupported sync backend `{}`",
                registration.sync_backend.as_deref().unwrap_or_default()
            ),
            false,
        ));
    }
    Ok(registration)
}

fn check_registration_permission(
    paths: &VaultPaths,
    registration: &WikiRegistration,
) -> Result<(), SyncError> {
    resolve_device_permission_profile(paths, registration.permissions_profile.as_deref())
        .map_err(|error| SyncError::new(SyncErrorCategory::Configuration, error.to_string(), false))
        .and_then(|selection| {
            ProfilePermissionGuard::new(paths, selection)
                .check_git()
                .map_err(|error| {
                    SyncError::new(SyncErrorCategory::Configuration, error.to_string(), false)
                })
        })
}

fn options_for_registration(
    options: &GitSyncOptions,
    registration: &WikiRegistration,
) -> Result<GitSyncOptions, SyncError> {
    let platform = registration
        .platform_profile
        .as_deref()
        .map(GitPlatformProfile::parse)
        .transpose()
        .map_err(|error| {
            SyncError::new(
                SyncErrorCategory::Configuration,
                format!("wiki `{}`: {error}", registration.id),
                false,
            )
        })?
        .unwrap_or_else(GitPlatformProfile::native);
    let mut effective = options.clone();
    effective.platform = platform;
    Ok(effective)
}

fn app_profile(profile: crate::registry::ManagedDirectoryProfile) -> SyncContentProfile {
    match profile {
        crate::registry::ManagedDirectoryProfile::Knowledge => SyncContentProfile::Knowledge,
        crate::registry::ManagedDirectoryProfile::FilesOnly => SyncContentProfile::FilesOnly,
    }
}

fn complete_execution_error(
    supervisor: &SyncSupervisor,
    id: &str,
    error: SyncError,
) -> Result<DaemonSyncExecution, SupervisorError> {
    let state = if error.category == SyncErrorCategory::Cancelled {
        SyncJobState::Cancelled
    } else {
        SyncJobState::Failed
    };
    let job = supervisor.complete(id, state, None, Some(error))?;
    Ok(DaemonSyncExecution { job, report: None })
}

struct SupervisorProgressObserver<'a> {
    supervisor: &'a SyncSupervisor,
    job_id: &'a str,
    vault: &'a std::path::Path,
}

impl GitSyncObserver for SupervisorProgressObserver<'_> {
    fn progress(&mut self, progress: &GitSyncProgress) -> Result<(), GitSyncObserverError> {
        // The application has already retained its recovery journal. The
        // supervisor durably publishes changed projections and skips identical
        // ones (e.g. Applying -> Verifying with the same revisions).
        let state = match progress.phase {
            GitSyncPhase::Preparing => SyncState::CapturePending,
            GitSyncPhase::Capturing => SyncState::Capturing,
            GitSyncPhase::Captured => SyncState::CapturedUnpushed,
            GitSyncPhase::BackingUp | GitSyncPhase::Pushing => SyncState::Pushing,
            GitSyncPhase::Fetching => SyncState::Fetching,
            GitSyncPhase::Fetched => SyncState::Fetched,
            GitSyncPhase::Merging => SyncState::Merging,
            GitSyncPhase::Applying | GitSyncPhase::Verifying => SyncState::Applying,
            GitSyncPhase::Paused => SyncState::Paused,
            GitSyncPhase::Conflicted => SyncState::Conflicted,
            GitSyncPhase::Completed => SyncState::Clean,
        };
        self.supervisor
            .update_running_status(
                self.job_id,
                SyncStatus {
                    pause: None,
                    state,
                    backend: "git".to_string(),
                    vault: self.vault.to_path_buf(),
                    local_revision: progress.local_snapshot.as_ref().map(ToString::to_string),
                    remote_revision: None,
                    accepted_revision: None,
                    unresolved_conflicts: usize::from(progress.phase == GitSyncPhase::Conflicted),
                    detail: None,
                },
            )
            .map(|_| ())
            .map_err(|error| GitSyncObserverError::new(error.to_string()))
    }
}

fn branch_lane_error(branch: &GitBranchSync) -> Option<SyncError> {
    let name = branch
        .branch
        .as_str()
        .strip_prefix("refs/heads/")
        .unwrap_or(branch.branch.as_str());
    let detail = if branch.action == GitBranchSyncAction::Failed {
        format!(
            "branch `{name}` failed: {}",
            branch.detail.as_deref().unwrap_or("unknown reason")
        )
    } else {
        let detail = branch.push_detail.as_deref()?;
        format!("branch `{name}` push failed: {detail}")
    };
    Some(SyncError::new(SyncErrorCategory::Repository, detail, true))
}

fn job_status_from_report(report: &VaultSyncReport, error: Option<&SyncError>) -> SyncStatus {
    let state = match report.sync.outcome {
        GitSyncOutcome::Paused => SyncState::Paused,
        _ if error.is_some() => SyncState::Error,
        _ => SyncState::Clean,
    };
    let pause = report.sync.pause.as_ref();
    SyncStatus {
        state,
        backend: "git".to_string(),
        vault: report
            .sync
            .repository
            .work_tree
            .clone()
            .unwrap_or_else(|| report.sync.repository.git_dir.clone()),
        local_revision: report.sync.local_snapshot.as_ref().map(ToString::to_string),
        remote_revision: None,
        accepted_revision: None,
        unresolved_conflicts: 0,
        detail: error
            .map(|error| error.message.clone())
            .or_else(|| pause.map(vulcan_sync::describe_sync_pause)),
        pause: pause.map(|pause| vulcan_sync::SyncStatusPause {
            reason: pause.reason,
            branch_pause: report.sync.branch.as_ref().and_then(|lane| lane.pause),
            detail: pause.detail.clone(),
        }),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisteredSyncSelection {
    Wiki(WikiId),
    Group(String),
    All,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegisteredSyncItemReport {
    pub wiki_id: WikiId,
    pub path: std::path::PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<VaultSyncReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_category: Option<SyncErrorCategory>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub error_retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retained_conflicts: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retained_conflicts_error: Option<String>,
    /// Set for a wiki registered with `--no-sync`: something other than
    /// Vulcan replicates it, so there is nothing to sync or inspect.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegisteredSyncReport {
    pub selection: String,
    pub dry_run: bool,
    pub total: usize,
    pub succeeded: usize,
    pub conflicted: usize,
    pub incomplete: usize,
    pub failed: usize,
    /// Wikis registered with `--no-sync`, neither succeeded nor failed.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub external: usize,
    pub items: Vec<RegisteredSyncItemReport>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(value: &usize) -> bool {
    *value == 0
}

#[derive(Debug)]
pub enum RegisteredSyncError {
    Registry(RegistryError),
    Supervisor(SupervisorError),
    EmptyGroup(String),
}

impl Display for RegisteredSyncError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Registry(error) => Display::fmt(error, formatter),
            Self::Supervisor(error) => Display::fmt(error, formatter),
            Self::EmptyGroup(group) => {
                write!(formatter, "no registered wikis belong to group `{group}`")
            }
        }
    }
}

impl Error for RegisteredSyncError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Registry(error) => Some(error),
            Self::Supervisor(error) => Some(error),
            Self::EmptyGroup(_) => None,
        }
    }
}

impl From<RegistryError> for RegisteredSyncError {
    fn from(error: RegistryError) -> Self {
        Self::Registry(error)
    }
}

impl From<SupervisorError> for RegisteredSyncError {
    fn from(error: SupervisorError) -> Self {
        Self::Supervisor(error)
    }
}

pub fn enqueue_registered_wikis(
    registry: &WikiRegistry,
    supervisor: &SyncSupervisor,
    selection: &RegisteredSyncSelection,
    credential_scope: &str,
    idempotency_key: &str,
) -> Result<IdempotentEnqueueAggregateSyncReport, RegisteredSyncError> {
    let wikis = select_wikis(registry, selection)?;
    supervisor
        .enqueue_aggregate_idempotent(
            credential_scope,
            idempotency_key,
            selection_label(selection),
            wikis
                .into_iter()
                .map(|wiki| (wiki.id.to_string(), wiki.path))
                .collect(),
            vulcan_sync::SyncJobTrigger::Manual,
        )
        .map_err(Into::into)
}

pub fn sync_registered_wikis(
    registry: &WikiRegistry,
    selection: &RegisteredSyncSelection,
    options: &GitSyncOptions,
    permission_profile: Option<&str>,
) -> Result<RegisteredSyncReport, RegisteredSyncError> {
    let wikis = select_wikis(registry, selection)?;
    let mut items = Vec::with_capacity(wikis.len());
    for wiki in wikis {
        items.push(sync_registration(&wiki, options, permission_profile));
    }
    Ok(registered_sync_report(selection, options, items))
}

fn registered_sync_report(
    selection: &RegisteredSyncSelection,
    options: &GitSyncOptions,
    items: Vec<RegisteredSyncItemReport>,
) -> RegisteredSyncReport {
    let conflicted = items
        .iter()
        .filter(|item| item.retained_conflicts.is_some_and(|count| count > 0))
        .count();
    let incomplete = items
        .iter()
        .filter(|item| item.retained_conflicts_error.is_some())
        .count();
    let failed = items.iter().filter(|item| item.error.is_some()).count();
    let external = items.iter().filter(|item| item.external.is_some()).count();
    let total = items.len();
    let succeeded = items
        .iter()
        .filter(|item| {
            item.external.is_none()
                && item.error.is_none()
                && item.retained_conflicts_error.is_none()
                && item.retained_conflicts.is_none_or(|count| count == 0)
        })
        .count();
    RegisteredSyncReport {
        selection: selection_label(selection),
        dry_run: options.dry_run,
        total,
        succeeded,
        conflicted,
        incomplete,
        failed,
        external,
        items,
    }
}

fn opted_into_sync(wiki: &WikiRegistration) -> bool {
    wiki.sync_backend.as_deref() != Some("none")
}

fn select_wikis(
    registry: &WikiRegistry,
    selection: &RegisteredSyncSelection,
) -> Result<Vec<WikiRegistration>, RegisteredSyncError> {
    let config = registry.load()?;
    match selection {
        RegisteredSyncSelection::Wiki(id) => config
            .vaults
            .into_iter()
            .find(|wiki| &wiki.id == id)
            .map(|wiki| vec![wiki])
            .ok_or_else(|| RegistryError::UnknownWiki(id.clone()).into()),
        RegisteredSyncSelection::Group(group) => {
            let members = config
                .vaults
                .into_iter()
                .filter(|wiki| wiki.groups.iter().any(|item| item == group))
                .collect::<Vec<_>>();
            if members.is_empty() {
                return Err(RegisteredSyncError::EmptyGroup(group.clone()));
            }
            Ok(members.into_iter().filter(opted_into_sync).collect())
        }
        // Wikis registered with `--no-sync` are left out of `--all` and
        // `--group`; naming one directly still reports why it cannot sync.
        RegisteredSyncSelection::All => {
            Ok(config.vaults.into_iter().filter(opted_into_sync).collect())
        }
    }
}

fn sync_registration(
    wiki: &WikiRegistration,
    options: &GitSyncOptions,
    permission_profile: Option<&str>,
) -> RegisteredSyncItemReport {
    sync_registration_observed(
        wiki,
        options,
        permission_profile,
        &mut vulcan_sync::IgnoreGitSyncProgress,
        &vulcan_sync::SyncCancellationToken::default(),
    )
}

/// One registered wiki's synchronization, reporting its phases to
/// `observer` and stopping at the engine's next safe point once
/// `cancellation` is cancelled.
pub fn sync_registered_wiki_observed(
    registry: &WikiRegistry,
    id: &crate::registry::WikiId,
    options: &GitSyncOptions,
    observer: &mut dyn vulcan_sync::GitSyncObserver,
    cancellation: &vulcan_sync::SyncCancellationToken,
) -> Result<RegisteredSyncReport, RegisteredSyncError> {
    let selection = RegisteredSyncSelection::Wiki(id.clone());
    let items = select_wikis(registry, &selection)?
        .iter()
        .map(|wiki| sync_registration_observed(wiki, options, None, observer, cancellation))
        .collect();
    Ok(registered_sync_report(&selection, options, items))
}

fn sync_registration_observed(
    wiki: &WikiRegistration,
    options: &GitSyncOptions,
    permission_profile: Option<&str>,
    observer: &mut dyn vulcan_sync::GitSyncObserver,
    cancellation: &vulcan_sync::SyncCancellationToken,
) -> RegisteredSyncItemReport {
    if !opted_into_sync(wiki) {
        return RegisteredSyncItemReport {
            wiki_id: wiki.id.clone(),
            path: wiki.path.clone(),
            report: None,
            error: None,
            error_category: None,
            error_retryable: false,
            retained_conflicts: None,
            retained_conflicts_error: None,
            external: Some(vulcan_app::sync::EXTERNAL_SYNC_DETAIL.to_string()),
        };
    }
    let paths = VaultPaths::new(&wiki.path);
    let result = resolve_permission_profile(&paths, permission_profile)
        .map_err(vulcan_app::AppError::operation)
        .and_then(|selection| {
            ProfilePermissionGuard::new(&paths, selection)
                .check_git()
                .map_err(vulcan_app::AppError::operation)
        })
        .and_then(|()| {
            if wiki
                .sync_backend
                .as_deref()
                .is_none_or(|backend| backend == "git")
            {
                let effective = options_for_registration(options, wiki)
                    .map_err(vulcan_app::AppError::operation)?;
                vulcan_app::sync::sync_git_vault_observed(
                    &paths,
                    &effective,
                    observer,
                    app_profile(wiki.profile),
                    cancellation,
                )
            } else {
                Err(vulcan_app::AppError::sync(SyncError::new(
                    SyncErrorCategory::Configuration,
                    format!(
                        "wiki `{}` uses unsupported sync backend `{}`",
                        wiki.id,
                        wiki.sync_backend.as_deref().unwrap_or_default()
                    ),
                    false,
                )))
            }
        });
    match result {
        Ok(report) => {
            let (retained_conflicts, retained_conflicts_error) = match list_sync_conflicts(&paths) {
                Ok(conflicts) => (Some(conflicts.count), None),
                Err(error) => (None, Some(error.to_string())),
            };
            RegisteredSyncItemReport {
                wiki_id: wiki.id.clone(),
                path: wiki.path.clone(),
                report: Some(report),
                error: None,
                error_category: None,
                error_retryable: false,
                retained_conflicts,
                retained_conflicts_error,
                external: None,
            }
        }
        Err(error) => failed_registered_sync_item(wiki, &error),
    }
}

fn failed_registered_sync_item(
    wiki: &WikiRegistration,
    error: &vulcan_app::AppError,
) -> RegisteredSyncItemReport {
    RegisteredSyncItemReport {
        wiki_id: wiki.id.clone(),
        path: wiki.path.clone(),
        report: None,
        error_category: error.sync_error().map(|sync| sync.category),
        error_retryable: error.sync_error().is_some_and(|sync| sync.retryable),
        error: Some(error.to_string()),
        retained_conflicts: None,
        retained_conflicts_error: None,
        external: None,
    }
}

fn selection_label(selection: &RegisteredSyncSelection) -> String {
    match selection {
        RegisteredSyncSelection::Wiki(id) => format!("wiki:{id}"),
        RegisteredSyncSelection::Group(group) => format!("group:{group}"),
        RegisteredSyncSelection::All => "all".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{AddWikiRequest, UpdateWikiRequest};
    use crate::supervisor::SyncSupervisor;
    use std::fs;
    use std::path::Path;
    use std::process::Command;
    use tempfile::tempdir;
    use vulcan_app::sync_state::SyncStateStore;
    use vulcan_sync::{
        GitBranchSync, GitBranchSyncAction, GitRefName, SyncJob, SyncJobState, SyncJobTrigger,
    };

    fn git(path: &Path, arguments: &[&str]) {
        let status = Command::new("git")
            .current_dir(path)
            .args(arguments)
            .status()
            .expect("Git should launch");
        assert!(status.success(), "Git failed: {arguments:?}");
    }

    #[test]
    fn observer_coalesces_equivalent_phases_without_rewriting_the_ledger() {
        let temporary = tempdir().unwrap();
        let ledger = temporary.path().join("jobs.json");
        let supervisor = SyncSupervisor::at(&ledger).unwrap();
        supervisor
            .enqueue("alpha", temporary.path(), SyncJobTrigger::Manual)
            .unwrap();
        let claimed = supervisor.claim_next().unwrap().unwrap();
        let mut observer = SupervisorProgressObserver {
            supervisor: &supervisor,
            job_id: &claimed.job.job.id,
            vault: temporary.path(),
        };
        let mut progress = GitSyncProgress {
            phase: GitSyncPhase::BackingUp,
            attempt: 1,
            repository: vulcan_sync::GitRepository {
                git_dir: temporary.path().join(".git"),
                common_dir: temporary.path().join(".git"),
                work_tree: Some(temporary.path().to_path_buf()),
                layout: vulcan_sync::GitRepositoryLayout::Colocated,
                object_format: vulcan_sync::GitObjectFormat::Sha1,
            },
            local_snapshot: None,
            local_tree: None,
        };
        observer.progress(&progress).unwrap();
        let mut changes = supervisor.subscribe_changes();
        progress.phase = GitSyncPhase::Pushing;
        observer.progress(&progress).unwrap();
        assert!(!changes.has_changed().unwrap());
        progress.phase = GitSyncPhase::Applying;
        observer.progress(&progress).unwrap();
        assert!(changes.has_changed().unwrap());
        changes.borrow_and_update();
        progress.phase = GitSyncPhase::Verifying;
        observer.progress(&progress).unwrap();
        assert!(!changes.has_changed().unwrap());
        // Progress is published in memory only; the ledger keeps the claim.
        let persisted = || SyncSupervisor::inspect_at(&ledger).unwrap().list().unwrap();
        let ledger_after_claim = persisted();
        progress.phase = GitSyncPhase::Completed;
        observer.progress(&progress).unwrap();
        assert!(changes.has_changed().unwrap());
        assert_eq!(persisted(), ledger_after_claim);
        assert_ne!(supervisor.list().unwrap(), ledger_after_claim);
    }

    #[test]
    fn verbose_execution_line_reports_wiki_triggers_and_state() {
        let job = |wiki_id: Option<&str>, state: SyncJobState| SupervisedSyncJob {
            job: SyncJob {
                version: vulcan_sync::SYNC_CONTRACT_VERSION,
                id: "job-1".to_string(),
                wiki_id: wiki_id.map(str::to_string),
                backend: "git".to_string(),
                vault: Path::new("/vault").to_path_buf(),
                trigger: SyncJobTrigger::Watch,
                state,
                status: None,
                error: None,
            },
            triggers: vec![SyncJobTrigger::Watch],
            watch: None,
        };
        let line = format_sync_execution(&DaemonSyncExecution {
            job: job(Some("alpha"), SyncJobState::Succeeded),
            report: None,
        });
        assert!(line.contains("alpha"), "line should name the wiki: {line}");
        assert!(
            line.contains("Watch"),
            "line should name the trigger: {line}"
        );
        assert!(
            line.contains("Succeeded"),
            "line should name the state: {line}"
        );
        let anonymous = format_sync_execution(&DaemonSyncExecution {
            job: job(None, SyncJobState::Failed),
            report: None,
        });
        assert!(
            anonymous.contains("<unregistered>"),
            "line should mark missing wiki identity: {anonymous}"
        );

        let mut watched = job(Some("alpha"), SyncJobState::Succeeded);
        watched.watch = Some(crate::supervisor::SyncWatchMetadata {
            event_count: 3,
            untagged_events: 1,
            paths: vec!["Notes/todo.md".to_string()],
            self_generated_transactions: Vec::new(),
            safety_rescan: true,
            watcher_errors: vec!["polling watcher: access denied".to_string()],
        });
        let with_watch = format_sync_execution(&DaemonSyncExecution {
            job: watched,
            report: None,
        });
        for fragment in [
            "watch events=3",
            "untagged=1",
            "paths=1",
            "rescan=true",
            "errors=1",
            "access denied",
        ] {
            assert!(
                with_watch.contains(fragment),
                "line should explain the watch trigger ({fragment}): {with_watch}"
            );
        }
    }

    #[test]
    fn quiet_failure_diagnostic_is_bounded_and_omits_error_detail() {
        let execution = DaemonSyncExecution {
            job: SupervisedSyncJob {
                job: SyncJob {
                    version: vulcan_sync::SYNC_CONTRACT_VERSION,
                    id: "job-1".to_string(),
                    wiki_id: Some("alpha".to_string()),
                    backend: "git".to_string(),
                    vault: Path::new("/vault").to_path_buf(),
                    trigger: SyncJobTrigger::Poll,
                    state: SyncJobState::Failed,
                    status: None,
                    error: Some(SyncError::new(
                        SyncErrorCategory::Authentication,
                        "secret-bearing provider detail",
                        false,
                    )),
                },
                triggers: vec![SyncJobTrigger::Poll],
                watch: None,
            },
            report: None,
        };
        let line = format_sync_failure_diagnostic(&execution).expect("diagnostic");
        assert!(line.contains("wiki `alpha`"));
        assert!(line.contains("category=authentication"));
        assert!(line.contains("retryable=false"));
        assert!(!line.contains("secret-bearing"));
    }

    fn branch_lane_for_test(
        action: GitBranchSyncAction,
        detail: Option<&str>,
        pushed: bool,
        push_detail: Option<&str>,
    ) -> GitBranchSync {
        GitBranchSync {
            branch: GitRefName::parse("refs/heads/main").expect("branch"),
            remote: None,
            upstream: None,
            tracking: None,
            before: None,
            after: None,
            action,
            pause: None,
            detail: detail.map(str::to_string),
            pushed,
            push_detail: push_detail.map(str::to_string),
            push_outcome: None,
            mirror_config: Vec::new(),
            mirrors: Vec::new(),
        }
    }

    #[test]
    fn verbose_branch_summary_names_action_and_publication() {
        assert_eq!(format_branch_summary(None), "");
        let pushed = branch_lane_for_test(GitBranchSyncAction::FastForwarded, None, true, None);
        assert_eq!(
            format_branch_summary(Some(&pushed)),
            " branch `main`: FastForwarded, pushed"
        );
        let quiet = branch_lane_for_test(GitBranchSyncAction::UpToDate, None, false, None);
        assert_eq!(
            format_branch_summary(Some(&quiet)),
            " branch `main`: UpToDate"
        );
    }

    #[test]
    fn branch_diagnostic_surfaces_failures_only() {
        assert_eq!(
            format_branch_diagnostic(
                Some("alpha"),
                &branch_lane_for_test(
                    GitBranchSyncAction::Failed,
                    Some("unsupported pull.ff value `bogus`"),
                    false,
                    None,
                ),
            ),
            Some(
                "branch `main` (wiki `alpha`) failed: unsupported pull.ff value `bogus`"
                    .to_string()
            )
        );
        assert_eq!(
            format_branch_diagnostic(
                None,
                &branch_lane_for_test(
                    GitBranchSyncAction::Merged,
                    None,
                    false,
                    Some("remote advanced first"),
                ),
            ),
            Some(
                "branch `main` (wiki `<unregistered>`) push failed: remote advanced first"
                    .to_string()
            )
        );
        assert_eq!(
            format_branch_diagnostic(
                Some("alpha"),
                &branch_lane_for_test(GitBranchSyncAction::Merged, None, true, None),
            ),
            None
        );
        assert_eq!(
            format_branch_diagnostic(
                Some("alpha"),
                &branch_lane_for_test(GitBranchSyncAction::UpToDate, None, false, None),
            ),
            None
        );
    }

    #[test]
    fn branch_lane_failures_become_retryable_terminal_job_errors() {
        let pull = branch_lane_error(&branch_lane_for_test(
            GitBranchSyncAction::Failed,
            Some("unsupported pull.ff value `bogus`"),
            false,
            None,
        ))
        .expect("pull error");
        assert_eq!(pull.category, SyncErrorCategory::Repository);
        assert!(pull.retryable);
        assert_eq!(
            pull.message,
            "branch `main` failed: unsupported pull.ff value `bogus`"
        );

        let push = branch_lane_error(&branch_lane_for_test(
            GitBranchSyncAction::Merged,
            None,
            false,
            Some("remote advanced first"),
        ))
        .expect("push error");
        assert_eq!(
            push.message,
            "branch `main` push failed: remote advanced first"
        );
        let commits_only = branch_lane_error(&branch_lane_for_test(
            GitBranchSyncAction::Failed,
            Some("could not read from remote"),
            false,
            None,
        ))
        .expect("commits-only error");
        assert_eq!(
            commits_only.message,
            "branch `main` failed: could not read from remote"
        );
        assert!(branch_lane_error(&branch_lane_for_test(
            GitBranchSyncAction::UpToDate,
            None,
            false,
            None,
        ),)
        .is_none());
    }

    #[test]
    fn daemon_preserves_typed_app_sync_errors_and_cancellation() {
        let typed = vulcan_app::AppError::sync(SyncError::new(
            SyncErrorCategory::Network,
            "remote unavailable",
            true,
        ));
        let propagated = daemon_sync_error(&typed, false);
        assert_eq!(propagated.category, SyncErrorCategory::Network);
        assert!(propagated.retryable);

        let cancelled = daemon_sync_error(&typed, true);
        assert_eq!(cancelled.category, SyncErrorCategory::Cancelled);
        assert!(!cancelled.retryable);
    }

    #[test]
    fn registered_failure_json_keeps_typed_network_category() {
        let temporary = tempdir().expect("temporary directory");
        let path = temporary.path().join("wiki");
        fs::create_dir(&path).expect("wiki directory");
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        let wiki = registry
            .add(
                &AddWikiRequest {
                    source: None,
                    id: WikiId::parse("mobile").expect("wiki ID"),
                    path,
                    groups: Vec::new(),
                    git_dir: None,
                    permissions_profile: None,
                    sync_backend: Some("git".to_string()),
                    platform_profile: Some("android_shared".to_string()),
                    profile: None,
                },
                false,
            )
            .expect("registration");
        let error = vulcan_app::AppError::sync(SyncError::new(
            SyncErrorCategory::Network,
            "remote unavailable",
            true,
        ));
        let item = failed_registered_sync_item(&wiki, &error);
        let json = serde_json::to_value(&item).expect("item JSON");
        assert_eq!(json["error_category"], "network");
        assert_eq!(json["error"], "remote unavailable");
    }

    #[test]
    fn registered_platform_profile_overrides_the_callers_native_default() {
        let temporary = tempdir().expect("temporary directory");
        let path = temporary.path().join("wiki");
        fs::create_dir(&path).expect("wiki directory");
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        let wiki = registry
            .add(
                &AddWikiRequest {
                    source: None,
                    id: WikiId::parse("mobile").expect("wiki ID"),
                    path,
                    groups: Vec::new(),
                    git_dir: None,
                    permissions_profile: None,
                    sync_backend: Some("git".to_string()),
                    platform_profile: Some("android_shared".to_string()),
                    profile: None,
                },
                false,
            )
            .expect("registration");

        let effective = options_for_registration(&GitSyncOptions::default(), &wiki)
            .expect("registered options");

        assert_eq!(effective.platform, GitPlatformProfile::AndroidShared);
    }

    #[test]
    fn selection_is_sorted_and_empty_groups_are_explicit() {
        let temporary = tempdir().expect("temporary directory");
        let first = temporary.path().join("first");
        let second = temporary.path().join("second");
        fs::create_dir(&first).expect("first wiki");
        fs::create_dir(&second).expect("second wiki");
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        let unsynced = temporary.path().join("unsynced");
        fs::create_dir(&unsynced).expect("unsynced wiki");
        for (id, path, groups, backend) in [
            ("work", second, vec!["team".to_string()], "git"),
            ("personal", first, vec!["daily".to_string()], "git"),
            ("local", unsynced, vec!["daily".to_string()], "none"),
        ] {
            registry
                .add(
                    &AddWikiRequest {
                        source: None,
                        id: WikiId::parse(id).expect("valid ID"),
                        path,
                        groups,
                        git_dir: None,
                        permissions_profile: None,
                        sync_backend: Some(backend.to_string()),
                        platform_profile: None,
                        profile: None,
                    },
                    false,
                )
                .expect("register wiki");
        }

        let all = select_wikis(&registry, &RegisteredSyncSelection::All).expect("select all");
        assert_eq!(all.len(), 2, "a --no-sync wiki is left out");
        assert_eq!(all[0].id.as_str(), "personal");
        assert_eq!(all[1].id.as_str(), "work");
        let daily = select_wikis(
            &registry,
            &RegisteredSyncSelection::Group("daily".to_string()),
        )
        .expect("select group");
        assert_eq!(daily.len(), 1);
        assert!(matches!(
            select_wikis(
                &registry,
                &RegisteredSyncSelection::Group("missing".to_string())
            ),
            Err(RegisteredSyncError::EmptyGroup(_))
        ));
    }

    #[test]
    fn registered_selection_enqueues_one_durable_aggregate_with_independent_children() {
        let temporary = tempdir().expect("temporary directory");
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        for id in ["beta", "alpha"] {
            let path = temporary.path().join(id);
            fs::create_dir(&path).expect("wiki directory");
            registry
                .add(
                    &AddWikiRequest {
                        source: None,
                        id: WikiId::parse(id).expect("wiki ID"),
                        path,
                        groups: vec!["team".to_string()],
                        git_dir: None,
                        permissions_profile: None,
                        sync_backend: Some("git".to_string()),
                        platform_profile: None,
                        profile: None,
                    },
                    false,
                )
                .expect("register wiki");
        }
        let jobs_path = temporary.path().join("jobs.json");
        let supervisor = SyncSupervisor::at(&jobs_path).expect("supervisor");
        let first = enqueue_registered_wikis(
            &registry,
            &supervisor,
            &RegisteredSyncSelection::Group("team".to_string()),
            "credential-a",
            "request-1",
        )
        .expect("enqueue selection");
        assert!(!first.replay);
        assert_eq!(first.aggregate.selection, "group:team");
        assert_eq!(first.aggregate.total, 2);
        assert_eq!(first.aggregate.children[0].wiki_id, "alpha");
        assert_eq!(supervisor.list().expect("child jobs").len(), 2);

        drop(supervisor);
        let restarted = SyncSupervisor::at(jobs_path).expect("restart");
        let replay = enqueue_registered_wikis(
            &registry,
            &restarted,
            &RegisteredSyncSelection::Group("team".to_string()),
            "credential-a",
            "request-1",
        )
        .expect("replay selection");
        assert!(replay.replay);
        assert_eq!(replay.aggregate.id, first.aggregate.id);
    }

    #[test]
    fn supervisor_executes_the_shared_finite_transaction_and_retains_status() {
        let temporary = tempdir().expect("temporary directory");
        let remote = temporary.path().join("remote.git");
        git(
            temporary.path(),
            &[
                "init",
                "--quiet",
                "--bare",
                remote.to_str().expect("remote path"),
            ],
        );
        let vault = temporary.path().join("vault");
        fs::create_dir(&vault).expect("vault");
        git(
            &vault,
            &["-c", "init.defaultBranch=main", "init", "--quiet"],
        );
        git(&vault, &["config", "user.name", "Vulcan Test"]);
        git(&vault, &["config", "user.email", "vulcan@example.invalid"]);
        git(
            &vault,
            &[
                "remote",
                "add",
                "origin",
                remote.to_str().expect("remote path"),
            ],
        );
        fs::write(vault.join("Home.md"), "home\n").expect("note");
        git(&vault, &["add", "Home.md"]);
        git(&vault, &["commit", "--quiet", "-m", "initial"]);
        git(&vault, &["push", "--quiet", "-u", "origin", "HEAD"]);
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        registry
            .add(
                &AddWikiRequest {
                    source: None,
                    id: WikiId::parse("alpha").expect("ID"),
                    path: vault.clone(),
                    groups: Vec::new(),
                    git_dir: None,
                    permissions_profile: None,
                    sync_backend: Some("git".to_string()),
                    platform_profile: None,
                    profile: None,
                },
                false,
            )
            .expect("registration");
        let jobs_path = temporary.path().join("jobs.json");
        let supervisor = SyncSupervisor::at(&jobs_path).expect("supervisor");
        let enqueued = supervisor
            .enqueue("alpha", &vault, SyncJobTrigger::Manual)
            .expect("enqueue");
        let state_store = SyncStateStore::at(temporary.path().join("sync-state"));
        let engine = GitCliEngine::default();

        let execution = execute_next_sync_job_with_state_store_and_engine(
            &supervisor,
            &registry,
            &GitSyncOptions::default(),
            &state_store,
            &engine,
        )
        .expect("execute")
        .expect("job");

        assert_eq!(execution.job.job.id, enqueued.job.job.id);
        assert_eq!(execution.job.job.state, SyncJobState::Succeeded);
        assert_eq!(
            execution.report.as_ref().expect("report").sync.outcome,
            GitSyncOutcome::UpToDate
        );
        assert_eq!(
            execution.job.job.status.as_ref().expect("status").state,
            SyncState::Clean
        );
        drop(supervisor);
        assert_eq!(
            SyncSupervisor::at(jobs_path)
                .expect("reloaded supervisor")
                .get(&enqueued.job.job.id)
                .expect("get")
                .expect("persisted job")
                .job
                .state,
            SyncJobState::Succeeded
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)] // One end-to-end fixture: two clones and a registration.
    fn a_paused_branch_keeps_its_typed_pause_across_a_restart() {
        let temporary = tempdir().expect("temporary directory");
        let remote = temporary.path().join("remote.git");
        let remote_path = remote.to_str().expect("remote path");
        git(
            temporary.path(),
            &[
                "-c",
                "init.defaultBranch=main",
                "init",
                "--quiet",
                "--bare",
                remote_path,
            ],
        );
        let vault = temporary.path().join("vault");
        fs::create_dir(&vault).expect("vault");
        git(
            &vault,
            &["-c", "init.defaultBranch=main", "init", "--quiet"],
        );
        git(&vault, &["config", "user.name", "Vulcan Test"]);
        git(&vault, &["config", "user.email", "vulcan@example.invalid"]);
        git(&vault, &["remote", "add", "origin", remote_path]);
        fs::write(vault.join("Home.md"), "home\n").expect("note");
        git(&vault, &["add", "Home.md"]);
        git(&vault, &["commit", "--quiet", "-m", "initial"]);
        git(&vault, &["push", "--quiet", "-u", "origin", "HEAD"]);
        let other = temporary.path().join("other");
        git(
            temporary.path(),
            &[
                "clone",
                "--quiet",
                remote_path,
                other.to_str().expect("path"),
            ],
        );
        git(&other, &["config", "user.name", "Other"]);
        git(&other, &["config", "user.email", "other@example.invalid"]);
        fs::write(other.join("Other.md"), "other\n").expect("other note");
        git(&other, &["add", "Other.md"]);
        git(&other, &["commit", "--quiet", "-m", "other"]);
        git(&other, &["push", "--quiet"]);
        fs::create_dir(vault.join(".vulcan")).expect("Vulcan directory");
        fs::write(
            vault.join(".vulcan/config.local.toml"),
            "[sync]\nbranch_pull = \"ff-only\"\n",
        )
        .expect("fast-forward-only pulls");
        fs::write(vault.join("Local.md"), "local\n").expect("local note");
        git(&vault, &["add", "Local.md"]);
        git(&vault, &["commit", "--quiet", "-m", "local"]);

        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        registry
            .add(
                &AddWikiRequest {
                    source: None,
                    id: WikiId::parse("alpha").expect("ID"),
                    path: vault.clone(),
                    groups: Vec::new(),
                    git_dir: None,
                    permissions_profile: None,
                    sync_backend: Some("git".to_string()),
                    platform_profile: None,
                    profile: None,
                },
                false,
            )
            .expect("registration");
        let jobs_path = temporary.path().join("jobs.json");
        let supervisor = SyncSupervisor::at(&jobs_path).expect("supervisor");
        supervisor
            .enqueue("alpha", &vault, SyncJobTrigger::Poll)
            .expect("enqueue");
        let state_store = SyncStateStore::at(temporary.path().join("sync-state"));
        let execution = execute_next_sync_job_with_state_store_and_engine(
            &supervisor,
            &registry,
            &GitSyncOptions::default(),
            &state_store,
            &GitCliEngine::default(),
        )
        .expect("execute")
        .expect("job");

        assert_eq!(execution.job.job.state, SyncJobState::Paused);
        let status = execution.job.job.status.as_ref().expect("status");
        let pause = status.pause.as_ref().expect("typed pause");
        assert_eq!(pause.reason, vulcan_sync::GitSyncPauseReason::BranchPaused);
        assert_eq!(
            pause.branch_pause,
            Some(vulcan_sync::GitBranchPause::FastForwardOnly)
        );
        let detail = status.detail.as_deref().expect("detail");
        assert!(detail.starts_with("branch lane paused: "), "{detail}");
        let record = crate::alerts::failure_record(&execution.job.job);
        assert!(record.message.contains("ff-only"), "{}", record.message);
        assert_eq!(
            record.pause.as_ref().map(|pause| pause.reason),
            Some(vulcan_sync::GitSyncPauseReason::BranchPaused)
        );

        // The retained job survives a restart with its typed pause.
        drop(supervisor);
        let retained = SyncSupervisor::at(&jobs_path)
            .expect("reloaded supervisor")
            .list()
            .expect("retained jobs");
        assert_eq!(
            retained[0]
                .job
                .status
                .as_ref()
                .and_then(|status| status.pause.as_ref()),
            Some(pause)
        );
        assert!(crate::alerts::job_branch_paused(&retained[0].job));
    }

    #[test]
    fn automatic_sync_deferral_holds_back_only_daemon_triggers() {
        use vulcan_app::background_policy::{
            NetworkRequirement, PowerRequirement, UnknownBehavior,
        };
        let metered = || BackgroundConditions {
            metered: Some(true),
            battery_low: Some(false),
            charging: Some(true),
        };
        let unmetered = BackgroundPolicy {
            network: NetworkRequirement::Unmetered,
            ..BackgroundPolicy::default()
        };
        for trigger in [
            SyncJobTrigger::Poll,
            SyncJobTrigger::Watch,
            SyncJobTrigger::Resume,
        ] {
            assert_eq!(
                automatic_sync_deferral(&unmetered, &[trigger], metered),
                Some(DeferReason::MeteredNetwork),
                "{trigger:?}"
            );
        }
        for trigger in [
            SyncJobTrigger::Manual,
            SyncJobTrigger::Recovery,
            SyncJobTrigger::Shutdown,
        ] {
            assert_eq!(
                automatic_sync_deferral(&unmetered, &[SyncJobTrigger::Watch, trigger], metered),
                None,
                "{trigger:?}"
            );
        }
        // The default policy never probes.
        assert_eq!(
            automatic_sync_deferral(
                &BackgroundPolicy::default(),
                &[SyncJobTrigger::Poll],
                || { panic!("an unconstrained policy must not probe") }
            ),
            None
        );
        let unknown = || BackgroundConditions::default();
        let charging = BackgroundPolicy {
            power: PowerRequirement::Charging,
            ..BackgroundPolicy::default()
        };
        assert_eq!(
            automatic_sync_deferral(&charging, &[SyncJobTrigger::Poll], unknown),
            None
        );
        let strict = BackgroundPolicy {
            unknown: UnknownBehavior::Defer,
            ..charging
        };
        assert_eq!(
            automatic_sync_deferral(&strict, &[SyncJobTrigger::Poll], unknown),
            Some(DeferReason::UnknownPower)
        );
    }

    #[test]
    fn a_deferred_automatic_job_is_reported_before_git_discovery() {
        let temporary = tempdir().expect("temporary directory");
        let vault = temporary.path().join("vault");
        fs::create_dir(&vault).expect("vault");
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        registry
            .add(
                &AddWikiRequest {
                    source: None,
                    id: WikiId::parse("alpha").expect("ID"),
                    path: vault.clone(),
                    groups: Vec::new(),
                    git_dir: None,
                    permissions_profile: None,
                    sync_backend: Some("git".to_string()),
                    platform_profile: None,
                    profile: None,
                },
                false,
            )
            .expect("registration");
        registry
            .set_automatic_sync_policy(
                BackgroundPolicy {
                    network: vulcan_app::background_policy::NetworkRequirement::Unmetered,
                    ..BackgroundPolicy::default()
                },
                false,
            )
            .expect("policy");
        let saved = fs::read_to_string(registry.path()).expect("daemon.toml");
        assert!(saved.contains("[automatic_sync]"), "{saved}");
        let supervisor =
            SyncSupervisor::at(temporary.path().join("jobs.json")).expect("supervisor");
        let state_store = SyncStateStore::at(temporary.path().join("sync-state"));
        let metered = || BackgroundConditions {
            metered: Some(true),
            ..BackgroundConditions::default()
        };
        let run = || {
            execute_next_sync_job_with_probe(
                &supervisor,
                &registry,
                &GitSyncOptions::default(),
                &state_store,
                &GitCliEngine::default(),
                metered,
            )
            .expect("execute")
            .expect("job")
        };

        supervisor
            .enqueue("alpha", &vault, SyncJobTrigger::Poll)
            .expect("enqueue");
        let deferred = run();
        assert_eq!(deferred.job.job.state, SyncJobState::Paused);
        let detail = deferred
            .job
            .job
            .status
            .as_ref()
            .and_then(|status| status.detail.as_deref())
            .expect("detail");
        assert!(detail.contains("the network is metered"), "{detail}");
        assert!(deferred.report.is_none());

        // A manual request runs regardless; here it fails on the missing
        // repository rather than being deferred.
        supervisor
            .enqueue("alpha", &vault, SyncJobTrigger::Manual)
            .expect("enqueue");
        let manual = run();
        assert_ne!(manual.job.job.state, SyncJobState::Paused);
    }

    #[test]
    fn paused_registration_skips_automatic_jobs_before_git_discovery() {
        let temporary = tempdir().expect("temporary directory");
        let vault = temporary.path().join("vault");
        fs::create_dir(&vault).expect("vault");
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        let wiki = WikiId::parse("alpha").expect("ID");
        registry
            .add(
                &AddWikiRequest {
                    source: None,
                    id: wiki.clone(),
                    path: vault.clone(),
                    groups: Vec::new(),
                    git_dir: None,
                    permissions_profile: None,
                    sync_backend: Some("git".to_string()),
                    platform_profile: None,
                    profile: None,
                },
                false,
            )
            .expect("registration");
        registry
            .update(
                &wiki,
                &UpdateWikiRequest {
                    sync_backend: None,
                    groups_to_add: Vec::new(),
                    groups_to_remove: Vec::new(),
                    permissions_profile: None,
                    sync_paused: Some(true),
                    profile: None,
                    execution_trust: None,
                    mcp_remote: None,
                },
                false,
            )
            .expect("pause");
        let supervisor =
            SyncSupervisor::at(temporary.path().join("jobs.json")).expect("supervisor");
        supervisor
            .enqueue("alpha", &vault, SyncJobTrigger::Watch)
            .expect("enqueue");

        let execution = execute_next_sync_job_with_state_store(
            &supervisor,
            &registry,
            &GitSyncOptions::default(),
            &SyncStateStore::at(temporary.path().join("sync-state")),
        )
        .expect("execute")
        .expect("job");

        assert_eq!(execution.job.job.state, SyncJobState::Paused);
        assert!(execution.report.is_none());
        assert!(!vault.join(".git").exists());
    }
}
